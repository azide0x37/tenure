//! Everything that is not drawing: the watcher, the associator, the engine, and what they have
//! told us so far. The interface reads this and hands back [`Action`]s; nothing is changed while
//! a frame is being drawn.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tenure_core::identity::Arrival;
use tenure_core::instance::{InstanceEvent, InstanceId, InstanceView};
use tenure_core::report::RunReport;
use tenure_core::settings::ThemeChoice;
use tenure_core::{Associator, DumpKind, FileIdentity, JobId, Millis, Progress, RootMode, RunOptions, RunRequest, Settings, Stage};
use tenure_engine::{Answer, Engine, EngineConfig, EngineEvent, Query};
use tenure_watch::{WatchConfig, WatchEvent, Watcher};

use crate::paths::Paths;

/// Something the user asked for while a frame was being drawn.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Select(Option<InstanceId>),
    Run(InstanceId),
    Cancel(InstanceId),
    ChooseFolder,
    OpenFiles,
    StopWatching,
    SetAutostart(bool),
    SetTheme(ThemeChoice),
    SetRoots(RootMode),
    /// "These two are the same event."
    ConfirmSame { heap: PathBuf, companion: PathBuf },
    /// "These two are not the same event."
    SetApart { heap: PathBuf, companion: PathBuf },
    Ask(JobId, Query),
    CancelQuery(JobId, Query),
    /// Open the inspector on an object of a finished run.
    Inspect(JobId, u64),
    CloseInspector,
    Reveal(PathBuf),
    Copy(String),
    Toast(String),
    /// Re-run a finished event when another of its files arrives.
    SetRerun(bool),
    /// `None` follows the system's animation setting.
    SetReduceMotion(Option<bool>),
    /// Open or close the settings popover.
    ShowSettings(bool),
    /// Switch the instance page to another tab (a view sending the user somewhere).
    ShowTab(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub job: JobId,
    pub revision: u32,
    pub state: RunState,
    pub progress: Progress,
    /// The newest report: partial while running, complete when done. A re-run keeps showing the
    /// previous report until its own first partial arrives.
    pub report: Option<Arc<RunReport>>,
    /// The job `report` came from, for queries.
    pub report_job: Option<JobId>,
    pub error: Option<String>,
    pub started: Instant,
    /// Companions arrived after this run finished, and re-running is not automatic.
    pub stale: bool,
    /// The engine closed this result to make room for a newer one. Its summary stays on
    /// screen; anything that has to be looked up needs the analysis run again.
    pub released: bool,
}

impl Run {
    pub fn active(&self) -> bool {
        matches!(self.state, RunState::Queued | RunState::Running)
    }
}

pub enum Lookup<'a> {
    Ready(&'a Answer),
    Pending,
    /// Not asked yet: push [`Action::Ask`] and draw a placeholder.
    Unasked,
}

/// Answers from the engine, kept per question so a view can simply ask again every frame.
#[derive(Default)]
pub struct Answers {
    asked: HashMap<(JobId, Query), Option<Answer>>,
    tickets: HashMap<u64, (JobId, Query)>,
}

impl Answers {
    pub fn get(&self, job: JobId, query: &Query) -> Lookup<'_> {
        match self.asked.get(&(job, query.clone())) {
            Some(Some(answer)) => Lookup::Ready(answer),
            Some(None) => Lookup::Pending,
            None => Lookup::Unasked,
        }
    }
}

pub struct Toast {
    pub id: u64,
    pub text: String,
    pub at: Instant,
}

enum Msg {
    Watch(WatchEvent),
    Engine(EngineEvent),
}

pub struct Session {
    pub settings: Settings,
    pub paths: Paths,
    pub assoc: Associator,
    pub runs: HashMap<InstanceId, Run>,
    pub answers: Answers,
    /// Files still being written into the watched folder, with their size so far.
    pub copying: BTreeMap<PathBuf, u64>,
    pub problems: Vec<(Option<PathBuf>, String)>,
    pub toasts: Vec<Toast>,
    /// Instances that appeared since the last frame; the list acknowledges them.
    pub arrived: Vec<InstanceId>,
    pub demo: bool,
    /// Set once the watcher has taken its first look at the folder: how many files were
    /// already there. A file that appears after this is an arrival.
    pub looked: Option<usize>,
    watcher: Option<Watcher>,
    engine: Engine,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    started: Instant,
    next_toast: u64,
    dirty_settings: bool,
}

impl Session {
    pub fn new(ctx: &egui::Context, paths: Paths, mut settings: Settings, demo: bool, watch_override: Option<PathBuf>) -> Session {
        if let Some(dir) = watch_override {
            // A folder named on the command line is relative to where Tenure was started;
            // keep the full path, which is what the sidebar shows and the settings file stores.
            settings.watch_dir = Some(std::path::absolute(&dir).unwrap_or(dir));
        }
        Session::build(ctx, paths, settings, demo, None)
    }

    /// A session with no window, for `--self-test`. `physical_memory_bytes` overrides what the
    /// engine believes the machine has, which is how the test reaches the disk-backed index
    /// with a small dump.
    pub fn headless(paths: Paths, settings: Settings, physical_memory_bytes: Option<u64>) -> Session {
        Session::build(&egui::Context::default(), paths, settings, false, physical_memory_bytes)
    }

    fn build(ctx: &egui::Context, paths: Paths, settings: Settings, demo: bool, physical_memory_bytes: Option<u64>) -> Session {
        let (tx, rx) = channel();
        let engine = {
            let (tx, ctx) = (tx.clone(), ctx.clone());
            let config = EngineConfig { cache_dir: paths.cache.clone(), demo, physical_memory_bytes, cache_cap_bytes: u64::from(settings.cache_cap_gib) << 30 };
            Engine::start(config, move |event| {
                let _ = tx.send(Msg::Engine(event));
                ctx.request_repaint();
            })
        };
        let mut session = Session {
            assoc: Associator::new(settings.settle_ms, settings.autostart),
            settings,
            paths,
            runs: HashMap::new(),
            answers: Answers::default(),
            copying: BTreeMap::new(),
            problems: Vec::new(),
            toasts: Vec::new(),
            arrived: Vec::new(),
            demo,
            looked: None,
            watcher: None,
            engine,
            tx,
            rx,
            ctx: ctx.clone(),
            started: Instant::now(),
            next_toast: 0,
            dirty_settings: false,
        };
        if demo {
            session.seed_demo();
        } else {
            session.start_watching();
        }
        session
    }

    pub fn now(&self) -> Millis {
        self.started.elapsed().as_millis() as Millis
    }

    pub fn instance(&self, id: InstanceId) -> Option<&InstanceView> {
        self.assoc.instance(id)
    }

    pub fn file(&self, path: &Path) -> Option<&FileIdentity> {
        self.assoc.file(path)
    }

    /// Instances, newest event first; undated ones last.
    pub fn instances(&self) -> Vec<&InstanceView> {
        let mut list: Vec<_> = self.assoc.instances().collect();
        list.sort_by_key(|v| (std::cmp::Reverse(v.grouping.stamp.map(|s| s.epoch).unwrap_or(i64::MIN)), v.id));
        list
    }

    fn start_watching(&mut self) {
        self.watcher = None; // stops the previous watcher before the next one starts
        self.looked = None;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let config = WatchConfig { root: self.settings.watch_dir.clone(), depth: self.settings.watch_depth, ..WatchConfig::default() };
        self.watcher = Some(Watcher::start(config, move |event| {
            let _ = tx.send(Msg::Watch(event));
            ctx.request_repaint();
        }));
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.next_toast += 1;
        self.toasts.push(Toast { id: self.next_toast, text: text.into(), at: Instant::now() });
    }

    /// Take in everything the background threads have said since the last frame.
    pub fn pump(&mut self) {
        let now = self.now();
        let mut events = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Watch(WatchEvent::Watching { existing, .. }) => self.looked = Some(existing),
                Msg::Watch(WatchEvent::Copying { path, size }) => {
                    self.copying.insert(path, size);
                }
                Msg::Watch(WatchEvent::Stable(identity)) => {
                    self.copying.remove(&identity.path);
                    events.extend(self.assoc.upsert(identity, now));
                }
                Msg::Watch(WatchEvent::Removed(path)) => {
                    self.copying.remove(&path);
                    events.extend(self.assoc.remove(&path, now));
                }
                Msg::Watch(WatchEvent::Problem { path, message }) => {
                    if let Some(path) = &path {
                        self.copying.remove(path);
                    }
                    self.problems.push((path, message));
                    self.problems.truncate(50);
                }
                Msg::Engine(event) => self.on_engine(event),
            }
        }
        events.extend(self.assoc.tick(now));
        self.on_instances(events);
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_millis(4600));
        if let Some(deadline) = self.assoc.next_deadline() {
            self.ctx.request_repaint_after(Duration::from_millis(deadline.saturating_sub(now).max(16)));
        }
        if !self.toasts.is_empty() || !self.copying.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.dirty_settings {
            self.dirty_settings = false;
            if !self.demo {
                self.paths.save(&self.settings);
            }
        }
    }

    fn on_instances(&mut self, events: Vec<InstanceEvent>) {
        for event in events {
            match event {
                InstanceEvent::Added(id) => self.arrived.push(id),
                InstanceEvent::Changed(_) => {}
                InstanceEvent::Removed(id) => {
                    if let Some(run) = self.runs.remove(&id) {
                        self.engine.cancel(run.job);
                        self.engine.forget(run.job);
                    }
                }
                InstanceEvent::Settled { id, revision } => {
                    let done = self.runs.get(&id).is_some_and(|r| r.state == RunState::Done);
                    if done && !self.settings.rerun_on_new_evidence && self.runs[&id].revision != revision {
                        self.runs.get_mut(&id).unwrap().stale = true;
                    } else {
                        self.submit(id, revision);
                    }
                }
            }
        }
    }

    fn submit(&mut self, id: InstanceId, revision: u32) {
        let Some(inputs) = self.assoc.run_inputs(id) else { return };
        let previous = self.runs.remove(&id);
        let job = self.engine.submit(RunRequest { instance: id, revision, inputs, options: RunOptions { roots: self.settings.roots } });
        self.runs.insert(
            id,
            Run {
                job,
                revision,
                state: RunState::Queued,
                progress: Progress::new(Stage::Queued, None, "Queued"),
                report: previous.as_ref().and_then(|p| p.report.clone()),
                report_job: previous.as_ref().and_then(|p| p.report_job),
                error: None,
                started: Instant::now(),
                stale: false,
                released: false,
            },
        );
    }

    fn on_engine(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Progress { job, instance, progress } => {
                if let Some(run) = self.runs.get_mut(&instance).filter(|r| r.job == job) {
                    run.state = RunState::Running;
                    run.progress = progress;
                }
            }
            EngineEvent::Partial { job, instance, report } => {
                if let Some(run) = self.runs.get_mut(&instance).filter(|r| r.job == job) {
                    if let Some(old) = run.report_job.filter(|old| *old != job) {
                        self.engine.forget(old);
                    }
                    run.report = Some(report);
                    run.report_job = Some(job);
                }
            }
            EngineEvent::Finished { job, instance, report, .. } => {
                let mut name = None;
                if let Some(run) = self.runs.get_mut(&instance).filter(|r| r.job == job) {
                    if let Some(old) = run.report_job.filter(|old| *old != job) {
                        self.engine.forget(old);
                    }
                    run.state = RunState::Done;
                    run.report = Some(report);
                    run.report_job = Some(job);
                    name = self.assoc.instance(instance).map(title);
                }
                if let Some(name) = name {
                    self.toast(format!("{name} is ready"));
                }
            }
            EngineEvent::Failed { job, instance, error, .. } => {
                if let Some(run) = self.runs.get_mut(&instance).filter(|r| r.job == job) {
                    run.state = RunState::Failed;
                    run.error = Some(error);
                }
            }
            EngineEvent::Cancelled { job, instance } => {
                if let Some(run) = self.runs.get_mut(&instance).filter(|r| r.job == job) {
                    run.state = RunState::Cancelled;
                }
            }
            EngineEvent::Answer { ticket, answer, .. } => {
                if let Some(key) = self.answers.tickets.remove(&ticket) {
                    // The engine closes the least recently used result when a new analysis
                    // would not fit beside it, and says so only when that result is asked a
                    // question.
                    if matches!(&answer, Answer::Error(message) if message.contains("no longer loaded")) {
                        if let Some(run) = self.runs.values_mut().find(|r| r.report_job == Some(key.0) && r.state == RunState::Done) {
                            run.released = true;
                        }
                    }
                    self.answers.asked.insert(key, Some(answer));
                }
            }
        }
    }

    /// Files or folders the user dropped on the window or chose in a dialog.
    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let (dirs, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| p.is_dir());
        if let Some(dir) = dirs.into_iter().next() {
            if files.is_empty() {
                self.watch(Some(dir));
                return;
            }
        }
        if let (Some(watcher), false) = (&self.watcher, files.is_empty()) {
            watcher.add(files);
        }
    }

    pub fn watch(&mut self, dir: Option<PathBuf>) {
        if self.settings.watch_dir == dir {
            return;
        }
        for (_, run) in self.runs.drain() {
            self.engine.cancel(run.job);
            self.engine.forget(run.job);
        }
        self.assoc.clear();
        self.copying.clear();
        self.problems.clear();
        if let Some(dir) = &dir {
            self.toast(format!("Watching {}", dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string())));
        }
        self.settings.watch_dir = dir;
        self.dirty_settings = true;
        if !self.demo {
            self.start_watching();
        }
    }

    /// Carry out what the user asked for. Returns the actions the shell must handle itself
    /// (selection, the inspector): those are view state, not session state.
    pub fn apply(&mut self, actions: Vec<Action>) -> Vec<Action> {
        let now = self.now();
        let mut rest = Vec::new();
        for action in actions {
            match action {
                Action::Run(id) => {
                    let events = self.assoc.request_run(id, now);
                    self.on_instances(events);
                }
                Action::Cancel(id) => {
                    if let Some(run) = self.runs.get(&id) {
                        self.engine.cancel(run.job);
                    }
                }
                Action::ChooseFolder => {
                    let mut dialog = rfd::FileDialog::new().set_title("Choose a folder to watch");
                    if let Some(dir) = &self.settings.watch_dir {
                        dialog = dialog.set_directory(dir);
                    }
                    if let Some(dir) = dialog.pick_folder() {
                        self.watch(Some(dir));
                    }
                }
                Action::OpenFiles => {
                    if let Some(files) = rfd::FileDialog::new().set_title("Add dump files").pick_files() {
                        self.add_paths(files);
                    }
                }
                Action::StopWatching => self.watch(None),
                Action::SetAutostart(on) => {
                    self.settings.autostart = on;
                    self.assoc.set_policy(self.settings.settle_ms, on);
                    self.dirty_settings = true;
                }
                Action::SetTheme(theme) => {
                    self.settings.theme = theme;
                    self.dirty_settings = true;
                }
                Action::SetRoots(roots) => {
                    self.settings.roots = roots;
                    self.dirty_settings = true;
                }
                Action::ConfirmSame { heap, companion } => {
                    let events = self.assoc.confirm_same(&heap, &companion, now);
                    self.on_instances(events);
                }
                Action::SetApart { heap, companion } => {
                    let events = self.assoc.set_apart(&heap, &companion, now);
                    self.on_instances(events);
                }
                Action::CancelQuery(job, query) => {
                    let key = (job, query);
                    if let Some(ticket) = self.answers.tickets.iter().find_map(|(t, q)| (q == &key).then_some(*t)) {
                        self.engine.cancel_query(ticket);
                        self.answers.tickets.remove(&ticket);
                    }
                    self.answers.asked.remove(&key);
                }
                Action::Ask(job, query) => {
                    let key = (job, query.clone());
                    if !self.answers.asked.contains_key(&key) {
                        let ticket = self.engine.ask(job, query);
                        self.answers.asked.insert(key.clone(), None);
                        self.answers.tickets.insert(ticket, key);
                    }
                }
                Action::Reveal(path) => crate::platform::reveal(&path),
                Action::Copy(text) => self.ctx.copy_text(text),
                Action::Toast(text) => self.toast(text),
                Action::SetRerun(on) => {
                    self.settings.rerun_on_new_evidence = on;
                    self.dirty_settings = true;
                }
                Action::SetReduceMotion(choice) => {
                    self.settings.reduce_motion = choice;
                    self.dirty_settings = true;
                }
                other => rest.push(other),
            }
        }
        rest
    }

    /// A believable folder for interface work and screenshots. No files are read.
    fn seed_demo(&mut self) {
        let dir = Path::new(if cfg!(windows) { "C:\\Dumps\\was-prod-07" } else { "/dumps/was-prod-07" });
        self.settings.watch_dir = Some(dir.to_path_buf());
        let oom = "Dump Event \"systhrow\" (00040000) Detail \"java/lang/OutOfMemoryError\" \"Java heap space\" received";
        let files: &[(&str, DumpKind, Option<&str>)] = &[
            ("core.20200804.025942.3576.0001.dmp", DumpKind::Core, None),
            ("heapdump.20200804.025944.3576.0002.phd", DumpKind::Phd, None),
            ("javacore.20200804.025944.3576.0004.txt", DumpKind::Javacore, Some(oom)),
            ("Snap.20200804.025944.3576.0006.trc", DumpKind::Snap, None),
            ("heapdump.20200804.021210.3576.0001.phd", DumpKind::Phd, None),
            ("javacore.20200804.021210.3576.0002.txt", DumpKind::Javacore, Some("Dump Event \"user\" (00004000) received")),
            ("heapdump.20200803.174501.82225.0001.phd", DumpKind::Phd, None),
            ("javacore.20200803.174501.82225.0002.txt", DumpKind::Javacore, Some(oom)),
            ("Snap.20200803.174501.82225.0003.trc", DumpKind::Snap, None),
            ("heapdump.20200803.141920.5120.0001.phd", DumpKind::Phd, None),
            ("javacore.20200803.141920.5120.0002.txt", DumpKind::Javacore, Some(oom)),
            ("javacore.20200803.101333.4410.0001.txt", DumpKind::Javacore, Some("Dump Event \"gpf\" (00002000) received")),
        ];
        let mut events = Vec::new();
        for (name, kind, event) in files {
            let mut identity = FileIdentity::new(dir.join(name), *kind, Arrival::Existing);
            identity.size = 96 << 20;
            identity.build = Some("JRE 1.8.0 Linux amd64-64 (build 8.0.6.11 - pxa6480sr6fp11-20200602_01(SR6 FP11))".into());
            identity.pointer_bytes = Some(8);
            identity.event = event.map(str::to_owned);
            events.extend(self.assoc.upsert(identity, 0));
        }
        self.on_instances(events);
        self.arrived.clear();
        if let Some(first) = self.instances().first().map(|v| v.id) {
            let events = self.assoc.request_run(first, 0);
            self.on_instances(events);
        }
    }
}

/// What to call an instance: the event in a word or two.
pub fn title(view: &InstanceView) -> String {
    let event = view.event.as_deref().unwrap_or("");
    let lower = event.to_ascii_lowercase();
    if let Some(at) = event.find("Error") {
        let start = event[..at].rfind(|c: char| !(c.is_alphanumeric())).map_or(0, |i| i + 1);
        return event[start..at + 5].to_string();
    }
    for (needle, name) in [("\"user\"", "Requested dump"), ("\"gpf\"", "Crash"), ("\"abort\"", "Abort"), ("\"systhrow\"", "Exception thrown"), ("\"throw\"", "Exception thrown"), ("\"vmstop\"", "JVM stopped"), ("\"slow\"", "Slow exclusive access")] {
        if lower.contains(needle) {
            return name.to_string();
        }
    }
    match view.grouping.heap.as_ref() {
        Some(_) => "Heap dump".to_string(),
        None => "Waiting for a heap dump".to_string(),
    }
}

/// "PID 3576 · 02:59:44".
pub fn subtitle(view: &InstanceView) -> String {
    match view.grouping.stamp {
        Some(stamp) => format!("PID {} · {}", stamp.pid, clock(stamp.time)),
        None => view.grouping.anchor.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

pub fn clock(hhmmss: u32) -> String {
    format!("{:02}:{:02}:{:02}", hhmmss / 10000, hhmmss / 100 % 100, hhmmss % 100)
}

/// "4 Aug 2020" from 20200804.
pub fn day(yyyymmdd: u32) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, m, d) = (yyyymmdd / 10000, (yyyymmdd / 100 % 100) as usize, yyyymmdd % 100);
    format!("{d} {} {y}", MONTHS.get(m.wrapping_sub(1)).copied().unwrap_or("?"))
}
