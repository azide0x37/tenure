//! The folder watcher.
//!
//! One thread owns an intake table keyed by path. Operating-system notifications and a periodic
//! rescan both feed it; nothing is reported until a file has stopped changing, can be opened
//! without a sharing violation, and has been identified by `tenure_capture::probe_all`. An
//! archive can hold several dumps; each is reported at its path inside the archive, and each is
//! reported removed when the archive goes or no longer holds it.
//! See DESIGN.md §4.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use notify::{RecursiveMode, Watcher as _};
use tenure_core::{Arrival, FileIdentity, Millis};

#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// Folder to watch. `None` watches nothing; files can still be added with
    /// [`Watcher::add`], which is how drag-and-drop works before a folder is chosen.
    pub root: Option<PathBuf>,
    /// Directory levels below the root that are watched.
    pub depth: u8,
    /// Interval between stability polls. A file is stable after two identical observations.
    pub poll: Duration,
    /// Full rescan interval, for network shares and missed notifications.
    pub rescan: Duration,
    /// Files in one directory that arrive within this window share a drop batch.
    pub batch_window: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        WatchConfig {
            root: None,
            depth: 3,
            poll: Duration::from_millis(750),
            rescan: Duration::from_secs(30),
            batch_window: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone)]
pub enum WatchEvent {
    /// Watching began (or the initial scan of a new root finished).
    Watching { root: Option<PathBuf>, existing: usize },
    /// A candidate file is still being written or copied.
    Copying { path: PathBuf, size: u64 },
    /// A file has settled and been identified.
    Stable(FileIdentity),
    /// A previously reported file (or archive member) is gone or was renamed away.
    Removed(PathBuf),
    /// The folder could not be watched, or a file could not be read.
    Problem { path: Option<PathBuf>, message: String },
}

enum Msg {
    Fs(notify::Result<notify::Event>),
    Add(Vec<PathBuf>),
    Stop,
}

/// Handle to the intake thread. Dropping it stops watching.
pub struct Watcher {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Start watching. `sink` is called on the intake thread for every event; it should forward
    /// to a channel and wake the UI, nothing more.
    pub fn start(config: WatchConfig, sink: impl FnMut(WatchEvent) + Send + 'static) -> Watcher {
        let (tx, rx) = mpsc::channel();
        let fs_tx = tx.clone();
        let thread = thread::Builder::new()
            .name("tenure-watch".into())
            .spawn(move || Intake::new(config, Box::new(sink)).run(rx, fs_tx))
            .expect("spawn watcher thread");
        Watcher { tx, thread: Some(thread) }
    }

    /// Feed files or folders in by hand (drag-and-drop). They count as arrivals.
    pub fn add(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Msg::Add(paths));
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Seen; waiting for two identical observations.
    Pending { same_polls: u8 },
    Reported,
    /// Not a dump (or unreadable after several tries). Re-examined only if it changes.
    Ignored,
}

struct Entry {
    size: u64,
    modified: i64,
    state: State,
    arrival: Arrival,
    failures: u8,
    /// Identity paths reported for this file: the file itself, or members inside it.
    reported: Vec<PathBuf>,
}

struct Intake {
    config: WatchConfig,
    sink: Box<dyn FnMut(WatchEvent) + Send>,
    table: HashMap<PathBuf, Entry>,
    started: Instant,
    /// Per directory: the current drop batch and when it last grew.
    batches: HashMap<PathBuf, (u64, Millis)>,
    next_batch: u64,
}

fn stat(path: &Path) -> Option<(u64, i64)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
    Some((meta.len(), modified))
}

/// Files that are never dumps, or are another program's work in progress.
pub fn ignored_name(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return true };
    name.starts_with('.')
        || name.starts_with("~$")
        || name == "desktop.ini"
        || name == "thumbs.db"
        || [".tmp", ".part", ".partial", ".crdownload", ".download", ".filepart"].iter().any(|s| name.ends_with(s))
}

#[cfg(windows)]
fn hidden_or_system(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    fs::metadata(path).map(|m| m.file_attributes() & (HIDDEN | SYSTEM) != 0).unwrap_or(false)
}
#[cfg(not(windows))]
fn hidden_or_system(_path: &Path) -> bool {
    false
}

/// On Windows a file that a copier or the JVM still holds open for writing fails an
/// exclusive-share open. Elsewhere the size/time polls are the only signal.
#[cfg(windows)]
fn released(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(0).open(path).is_ok()
}
#[cfg(not(windows))]
fn released(path: &Path) -> bool {
    fs::File::open(path).is_ok()
}

impl Intake {
    fn new(config: WatchConfig, sink: Box<dyn FnMut(WatchEvent) + Send>) -> Self {
        Intake { config, sink, table: HashMap::new(), started: Instant::now(), batches: HashMap::new(), next_batch: 1 }
    }

    fn now(&self) -> Millis {
        self.started.elapsed().as_millis() as Millis
    }

    fn run(mut self, rx: Receiver<Msg>, fs_tx: Sender<Msg>) {
        // Keep the OS watcher alive for the life of the thread.
        let mut os_watcher = None;
        if let Some(root) = self.config.root.clone() {
            let existing = self.scan(&root, self.config.depth, Arrival::Existing);
            match notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Opening a directory during our own scan can itself emit an access event.
                // Create, modify and remove events report content changes. A periodic poll
                // checks when a writer has released a file.
                if matches!(&event, Ok(e) if e.kind.is_access()) {
                    return;
                }
                let _ = fs_tx.send(Msg::Fs(event));
            }) {
                Ok(mut w) => match w.watch(&root, RecursiveMode::Recursive) {
                    Ok(()) => os_watcher = Some(w),
                    Err(e) => (self.sink)(WatchEvent::Problem { path: Some(root.clone()), message: format!("Cannot watch this folder: {e}") }),
                },
                Err(e) => (self.sink)(WatchEvent::Problem { path: Some(root.clone()), message: format!("File notifications are unavailable: {e}") }),
            }
            (self.sink)(WatchEvent::Watching { root: Some(root), existing });
        } else {
            (self.sink)(WatchEvent::Watching { root: None, existing: 0 });
        }

        let mut last_rescan = Instant::now();
        let mut next_poll = Instant::now() + self.config.poll;
        loop {
            match rx.recv_timeout(next_poll.saturating_duration_since(Instant::now())) {
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Msg::Fs(Ok(event))) => {
                    for path in event.paths {
                        self.touched(&path);
                    }
                }
                Ok(Msg::Fs(Err(e))) => (self.sink)(WatchEvent::Problem { path: None, message: e.to_string() }),
                Ok(Msg::Add(paths)) => {
                    for path in paths {
                        if path.is_dir() {
                            let arrival = self.arrival_for(&path.join("_"));
                            self.scan(&path, self.config.depth, arrival);
                        } else {
                            self.touched(&path);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            // A busy share can send changes continuously. Stability checks still need
            // two observations a full poll interval apart.
            if Instant::now() >= next_poll {
                self.poll();
                next_poll = Instant::now() + self.config.poll;
            }
            if last_rescan.elapsed() >= self.config.rescan {
                last_rescan = Instant::now();
                self.rescan();
            }
        }
        drop(os_watcher);
    }

    fn within_depth(&self, path: &Path) -> bool {
        match &self.config.root {
            Some(root) => match path.strip_prefix(root) {
                Ok(rel) => rel.components().count() <= self.config.depth as usize + 1,
                Err(_) => true, // added by hand from elsewhere
            },
            None => true,
        }
    }

    fn arrival_for(&mut self, path: &Path) -> Arrival {
        let now = self.now();
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let window = self.config.batch_window.as_millis() as Millis;
        let batch = match self.batches.get_mut(&dir) {
            Some((batch, last)) if now.saturating_sub(*last) <= window => {
                *last = now;
                *batch
            }
            _ => {
                let batch = self.next_batch;
                self.next_batch += 1;
                self.batches.insert(dir, (batch, now));
                batch
            }
        };
        Arrival::Arrived { batch, at: now }
    }

    /// The OS said something happened to this path, or the user dropped it.
    fn touched(&mut self, path: &Path) {
        if path.is_dir() {
            if self.within_depth(path) {
                let arrival = self.arrival_for(&path.join("_"));
                self.scan(path, self.config.depth, arrival);
            }
            return;
        }
        match stat(path) {
            Some((size, modified)) => {
                if ignored_name(path) || hidden_or_system(path) || !self.within_depth(path) {
                    return;
                }
                let arrival = match self.table.get(path) {
                    Some(e) => e.arrival,
                    None => self.arrival_for(path),
                };
                let entry = self.table.entry(path.to_path_buf()).or_insert(Entry { size, modified, state: State::Pending { same_polls: 0 }, arrival, failures: 0, reported: Vec::new() });
                if entry.size != size || entry.modified != modified || !matches!(entry.state, State::Pending { .. }) {
                    // Changed since we last looked: start the stability count again.
                    if entry.size != size || entry.modified != modified {
                        entry.size = size;
                        entry.modified = modified;
                        entry.state = State::Pending { same_polls: 0 };
                        entry.failures = 0;
                    }
                }
            }
            None => {
                if let Some(entry) = self.table.remove(path) {
                    for reported in entry.reported {
                        (self.sink)(WatchEvent::Removed(reported));
                    }
                }
            }
        }
    }

    /// Walk a directory and enter every candidate file. Returns how many were found.
    fn scan(&mut self, dir: &Path, depth: u8, arrival: Arrival) -> usize {
        let mut found = 0;
        let Ok(read) = fs::read_dir(dir) else {
            (self.sink)(WatchEvent::Problem { path: Some(dir.to_path_buf()), message: "This folder cannot be read.".to_string() });
            return 0;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if depth > 0 && !ignored_name(&path) {
                    found += self.scan(&path, depth - 1, arrival);
                }
            } else if kind.is_file() && !ignored_name(&path) && !hidden_or_system(&path) && !self.table.contains_key(&path) {
                if let Some((size, modified)) = stat(&path) {
                    if size > 0 {
                        self.table.insert(path, Entry { size, modified, state: State::Pending { same_polls: 0 }, arrival, failures: 0, reported: Vec::new() });
                        found += 1;
                    }
                }
            }
        }
        found
    }

    /// Catch what notifications missed: new files, changed files, vanished files.
    fn rescan(&mut self) {
        let Some(root) = self.config.root.clone() else { return };
        let gone: Vec<PathBuf> = self.table.keys().filter(|p| stat(p).is_none()).cloned().collect();
        for path in gone {
            self.touched(&path);
        }
        let known: Vec<PathBuf> = self.table.keys().cloned().collect();
        for path in known {
            self.touched(&path);
        }
        let arrival = self.arrival_for(&root.join("_"));
        self.scan(&root, self.config.depth, arrival);
    }

    fn poll(&mut self) {
        let pending: Vec<PathBuf> = self.table.iter().filter(|(_, e)| matches!(e.state, State::Pending { .. })).map(|(p, _)| p.clone()).collect();
        for path in pending {
            let Some((size, modified)) = stat(&path) else {
                if let Some(entry) = self.table.remove(&path) {
                    for reported in entry.reported {
                        (self.sink)(WatchEvent::Removed(reported));
                    }
                }
                continue;
            };
            let entry = self.table.get_mut(&path).expect("pending entry");
            let State::Pending { same_polls } = entry.state else { continue };
            if size != entry.size || modified != entry.modified {
                entry.size = size;
                entry.modified = modified;
                entry.state = State::Pending { same_polls: 0 };
                (self.sink)(WatchEvent::Copying { path: path.clone(), size });
                continue;
            }
            if size == 0 {
                continue;
            }
            if same_polls == 0 || !released(&path) {
                entry.state = State::Pending { same_polls: same_polls.saturating_add(1).min(1) };
                if same_polls > 0 {
                    (self.sink)(WatchEvent::Copying { path: path.clone(), size });
                }
                continue;
            }
            let arrival = entry.arrival;
            match tenure_capture::probe::probe_all(&path, arrival) {
                Ok(identities) => {
                    // A rewritten archive may no longer hold what it held before.
                    let now: Vec<PathBuf> = identities.iter().map(|id| id.path.clone()).collect();
                    for gone in std::mem::take(&mut entry.reported).into_iter().filter(|p| !now.contains(p)) {
                        (self.sink)(WatchEvent::Removed(gone));
                    }
                    entry.state = if now.is_empty() { State::Ignored } else { State::Reported };
                    entry.reported = now;
                    for identity in identities {
                        (self.sink)(WatchEvent::Stable(identity));
                    }
                }
                Err(e) => {
                    entry.failures += 1;
                    if entry.failures >= 5 {
                        entry.state = State::Ignored;
                        (self.sink)(WatchEvent::Problem { path: Some(path.clone()), message: e.to_string() });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc::channel;
    use tenure_core::{Associator, DumpKind, InstanceEvent};

    const JAVACORE: &str = "0SECTION       TITLE subcomponent dump routine\n1CIPROCESSID   Process ID: 3576 (0xDF8)\nNULL           ------- END OF DUMP -------\n";

    fn phd_bytes() -> Vec<u8> {
        let mut b = vec![0, 18];
        b.extend_from_slice(b"portable heap dump");
        b.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 5, 1, 2, 2, 3]);
        b
    }

    fn fast() -> WatchConfig {
        WatchConfig { poll: Duration::from_millis(40), rescan: Duration::from_millis(400), batch_window: Duration::from_secs(5), ..Default::default() }
    }

    fn collect_stable(rx: &Receiver<WatchEvent>, want: usize, within: Duration) -> Vec<FileIdentity> {
        let deadline = Instant::now() + within;
        let mut out = Vec::new();
        while out.len() < want && Instant::now() < deadline {
            if let Ok(WatchEvent::Stable(id)) = rx.recv_timeout(Duration::from_millis(50)) {
                out.push(id);
            }
        }
        out
    }

    #[test]
    fn ignores_work_in_progress_names() {
        for name in ["heapdump.phd.part", "~$notes.txt", ".DS_Store", "Thumbs.db", "core.dmp.crdownload"] {
            assert!(ignored_name(Path::new(name)), "{name}");
        }
        assert!(!ignored_name(Path::new("heapdump.20200804.025944.3576.0002.phd")));
    }

    #[test]
    fn existing_then_arriving_files_become_one_instance() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("javacore.20200804.025944.3576.0004.txt"), JAVACORE).unwrap();
        fs::write(root.join("readme.md"), "not a dump").unwrap();

        let (tx, rx) = channel();
        let watcher = Watcher::start(WatchConfig { root: Some(root.clone()), ..fast() }, move |e| {
            let _ = tx.send(e);
        });
        let first = collect_stable(&rx, 1, Duration::from_secs(5));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, DumpKind::Javacore);
        assert!(!first[0].arrived(), "it was there before watching began");

        // The heap dump is copied in slowly: nothing is reported until the writer is done.
        let phd = root.join("heapdump.20200804.025944.3576.0002.phd");
        let bytes = phd_bytes();
        let mut f = fs::File::create(&phd).unwrap();
        f.write_all(&bytes[..10]).unwrap();
        f.flush().unwrap();
        thread::sleep(Duration::from_millis(60));
        f.write_all(&bytes[10..]).unwrap();
        drop(f);

        let second = collect_stable(&rx, 1, Duration::from_secs(5));
        assert_eq!(second.len(), 1, "the heap dump is reported once, complete");
        assert_eq!(second[0].kind, DumpKind::Phd);
        assert_eq!(second[0].size, bytes.len() as u64);
        assert!(second[0].arrived());

        let mut associator = Associator::new(3000, true);
        associator.upsert(first[0].clone(), 0);
        let events = associator.upsert(second[0].clone(), 10);
        assert_eq!(associator.instances().count(), 1);
        assert!(events.iter().any(|e| matches!(e, InstanceEvent::Changed(_))));
        let view = associator.instances().next().unwrap();
        assert!(view.grouping.usable(DumpKind::Javacore).is_some());
        drop(watcher);
    }

    #[test]
    fn dropped_files_outside_the_root_are_taken_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("heapdump.20200804.025944.3576.0002.phd");
        fs::write(&path, phd_bytes()).unwrap();
        let (tx, rx) = channel();
        let watcher = Watcher::start(fast(), move |e| {
            let _ = tx.send(e);
        });
        watcher.add(vec![path.clone()]);
        let stable = collect_stable(&rx, 1, Duration::from_secs(5));
        assert_eq!(stable.len(), 1);
        assert!(stable[0].arrived());
    }

    #[test]
    fn continuous_notifications_allow_a_quiet_file_to_settle() {
        let dir = tempfile::tempdir().unwrap();
        let heap = dir.path().join("heapdump.20200804.025944.3576.0002.phd");
        fs::write(&heap, phd_bytes()).unwrap();
        let (tx, rx) = channel();
        let watcher = Watcher::start(fast(), move |event| { let _ = tx.send(event); });
        watcher.add(vec![heap.clone()]);
        let deadline = Instant::now() + Duration::from_secs(3);
        let busy = dir.path().join("another-file.part");
        while Instant::now() < deadline {
            let update = notify::Event::new(notify::EventKind::Any).add_path(busy.clone());
            watcher.tx.send(Msg::Fs(Ok(update))).unwrap();
            if let Ok(WatchEvent::Stable(id)) = rx.recv_timeout(Duration::from_millis(5)) {
                assert_eq!(id.path, heap);
                return;
            }
        }
        panic!("a stable dump was never reported while the share was busy");
    }

    #[test]
    fn removal_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("heapdump.20200804.025944.3576.0002.phd");
        fs::write(&path, phd_bytes()).unwrap();
        let (tx, rx) = channel();
        let _watcher = Watcher::start(WatchConfig { root: Some(root), ..fast() }, move |e| {
            let _ = tx.send(e);
        });
        assert_eq!(collect_stable(&rx, 1, Duration::from_secs(5)).len(), 1);
        fs::remove_file(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut removed = false;
        while !removed && Instant::now() < deadline {
            if let Ok(WatchEvent::Removed(p)) = rx.recv_timeout(Duration::from_millis(50)) {
                removed = p == path;
            }
        }
        assert!(removed);
    }
}
