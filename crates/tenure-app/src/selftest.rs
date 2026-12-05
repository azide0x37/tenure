//! `Tenure.exe --self-test`: the whole path a dump takes, without a window.
//!
//! A small heap dump travels inside the executable. The test copies it into a scratch folder
//! that Tenure is watching, exactly as a user would drop a file, and then checks each thing
//! that has to work on this machine: the copy is noticed once it is complete, a javacore that
//! arrives later joins the same event, the dump converts and analyses, questions get answers,
//! a second event can be analysed while the first is still open, the disk-backed index works,
//! and nothing is left open afterwards. One line per check; exit code 0 only if all pass.
//!
//! Everything is written under Tenure's own data folder and removed at the end.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tenure_core::associate::Grade;
use tenure_core::instance::InstanceId;
use tenure_core::report::RunReport;
use tenure_core::{DumpKind, JobId, Settings};
use tenure_engine::{Answer, Query};

use crate::paths::Paths;
use crate::session::{Action, Lookup, RunState, Session};
use crate::{fmt, platform};

/// A 198 KB PHD from a JVM that ran out of heap in a test program: 741 classes, 11,396 objects.
const HEAP_GZ: &[u8] = include_bytes!("../assets/selftest/heap.phd.gz");
const HEAP: &str = "heapdump.20261204.101333.82225.0001.phd";
const JAVACORE: &str = "javacore.20261204.101333.82225.0002.txt";
/// The same heap under another process and time: a second, unrelated event.
const OTHER_HEAP: &str = "heapdump.20261204.111500.82300.0001.phd";

const SOON: Duration = Duration::from_secs(30);
const ANALYSIS: Duration = Duration::from_secs(180);

pub fn run() -> i32 {
    let base = Paths::locate();
    // The cache is a `cache` folder inside the data folder on Windows and in portable mode;
    // elsewhere the cache folder is all there is.
    let data = match base.cache.parent() {
        Some(parent) if base.cache.file_name().is_some_and(|n| n == "cache") => parent.to_path_buf(),
        _ => base.cache.clone(),
    };
    let work = base.cache.join(format!("self-test-{}", std::process::id()));
    let mut report = Report::default();

    report.say(format!("Tenure {} self-test", env!("CARGO_PKG_VERSION")));
    let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
    report.say(format!("  system       {} {}, {} of memory, {processors} processors", std::env::consts::OS, std::env::consts::ARCH, fmt::bytes(platform::physical_memory())));
    report.say(format!("  data folder  {}{}", data.display(), if base.portable { " (portable)" } else { "" }));
    report.say(String::new());

    report.check("Graphics", graphics);
    if report.check("Data folder", || data_folder(&work)) {
        report.check("Sparse files", || sparse(&work));
        dumps(&mut report, &base, &work);
    }
    report.check("Clean up", || clean_up(&work));

    report.say(String::new());
    let verdict = match report.failed {
        0 => format!("All {} checks passed.", report.checks),
        n => format!("{n} of {} checks failed.", report.checks),
    };
    report.say(verdict);
    let saved = data.join("self-test.txt");
    if fs::create_dir_all(&data).and_then(|()| fs::write(&saved, report.lines.join("\r\n") + "\r\n")).is_ok() {
        println!("Saved to {}", saved.display());
    }
    i32::from(report.failed > 0)
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
    checks: usize,
    failed: usize,
}

impl Report {
    fn say(&mut self, line: String) {
        println!("{line}");
        let _ = std::io::stdout().flush();
        self.lines.push(line);
    }

    /// Run one check. A panic inside it is a failure of that check, not of the whole test.
    fn check(&mut self, name: &str, body: impl FnOnce() -> Result<String, String>) -> bool {
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(body)).unwrap_or_else(|panic| {
            let what = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
            Err(format!("internal error ({})", what.unwrap_or_else(|| "no details".into())))
        });
        self.checks += 1;
        let took = started.elapsed().as_millis();
        match outcome {
            Ok(detail) => {
                self.say(format!("ok    {name:<26} {detail}  [{took} ms]"));
                true
            }
            Err(why) => {
                self.failed += 1;
                self.say(format!("FAIL  {name:<26} {why}  [{took} ms]"));
                false
            }
        }
    }
}

/// The adapter the window would be drawn with. Not finding a hardware adapter is not a
/// failure (Windows then draws in software), but it is worth saying.
fn graphics() -> Result<String, String> {
    use eframe::wgpu;
    let backends = if cfg!(windows) { wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12 | wgpu::Backends::VULKAN) } else { wgpu::Backends::all() };
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    let instance = wgpu::Instance::new(descriptor);
    let adapters = pollster::block_on(instance.enumerate_adapters(backends));
    let chosen = crate::choose_adapter(&adapters, None)?.get_info();
    let software = if chosen.device_type == wgpu::DeviceType::Cpu { "; no graphics card found, so drawing is done in software" } else { "" };
    Ok(format!("{} ({:?}){software}", chosen.name.trim(), chosen.backend))
}

fn data_folder(work: &Path) -> Result<String, String> {
    let say = |what: &str, e: std::io::Error| format!("could not {what} in {}: {e}", work.display());
    fs::create_dir_all(work).map_err(|e| say("create a folder", e))?;
    let (first, second) = (work.join("probe.tmp"), work.join("probe.txt"));
    fs::write(&first, b"tenure").map_err(|e| say("write a file", e))?;
    fs::rename(&first, &second).map_err(|e| say("rename a file", e))?;
    let back = fs::read(&second).map_err(|e| say("read a file back", e))?;
    fs::remove_file(&second).map_err(|e| say("delete a file", e))?;
    if back != b"tenure" {
        return Err(format!("a file read back differently in {}", work.display()));
    }
    Ok("writable without elevation".to_string())
}

/// A generated HPROF is mostly holes. This only checks that asking for a sparse file and then
/// writing past a hole works; a file system without sparse files still passes.
fn sparse(work: &Path) -> Result<String, String> {
    const LENGTH: u64 = 64 << 20;
    let path = work.join("sparse.bin");
    let result = (|| -> std::io::Result<u64> {
        let mut file = File::options().create(true).truncate(true).read(true).write(true).open(&path)?;
        tenure_capture::sparse::mark_sparse(&file)?;
        file.set_len(LENGTH)?;
        file.seek(SeekFrom::Start(LENGTH - 1))?;
        file.write_all(&[7])?;
        file.sync_all()?;
        Ok(file.metadata()?.len())
    })();
    let _ = fs::remove_file(&path);
    match result {
        Ok(LENGTH) => Ok("a 64 MB file with one byte written".to_string()),
        Ok(other) => Err(format!("a 64 MB sparse file came out as {other} bytes")),
        Err(e) => Err(format!("could not write a sparse file: {e}")),
    }
}

/// Everything that needs the built-in dump. Later checks depend on earlier ones, so the first
/// failure ends this part.
fn dumps(report: &mut Report, base: &Paths, work: &Path) {
    let watched = work.join("watched");
    let mut heap = Vec::new();
    if !report.check("Built-in dump", || {
        flate2::read::GzDecoder::new(HEAP_GZ).read_to_end(&mut heap).map_err(|e| format!("the built-in dump could not be unpacked: {e}"))?;
        fs::create_dir_all(&watched).map_err(|e| format!("could not create {}: {e}", watched.display()))?;
        Ok(format!("{} heap dump unpacked", fmt::bytes(heap.len() as u64)))
    }) {
        return;
    }

    let settings = Settings { watch_dir: Some(watched.clone()), settle_ms: 400, ..Settings::default() };
    let session_paths = |cache: &str| Paths { settings: work.join("settings.toml"), cache: work.join(cache), portable: base.portable };
    let mut session = Session::headless(session_paths("cache"), settings.clone(), None);

    let mut first = None;
    if !report.check("Watched folder", || {
        // A file that is there before the watcher's first look counts as already present, and
        // nothing starts by itself for those; so the copy begins only once it has looked.
        match wait(&mut session, "the watcher's first look at the folder", SOON, |s| s.looked.map(Ok))? {
            0 => {}
            n => return Err(format!("{n} files were found in a folder that was just created")),
        }
        slow_copy(&watched.join(HEAP), &heap).map_err(|e| format!("could not copy the dump into {}: {e}", watched.display()))?;
        let copied = Instant::now();
        let id = wait(&mut session, "the copied dump being listed", SOON, |s| instance_of(s, HEAP).map(Ok))?;
        first = Some(id);
        Ok(format!("a dump copied in two parts was listed {} ms after the copy ended", copied.elapsed().as_millis()))
    }) {
        return;
    }
    let first = first.expect("set by the check above");

    if !report.check("Analysis starts by itself", || {
        let done = wait(&mut session, "the analysis finishing", ANALYSIS, |s| outcome(s, first, 1))?;
        describe(&done, "memory")
    }) {
        return;
    }

    if !report.check("Javacore joins the event", || {
        let before = session.instance(first).map_or(0, |v| v.revision);
        fs::write(watched.join(JAVACORE), javacore()).map_err(|e| format!("could not write the javacore: {e}"))?;
        let reason = wait(&mut session, "the javacore joining the heap dump's event", SOON, |s| {
            let member = s.instance(first)?.grouping.member(DumpKind::Javacore)?;
            Some(if member.grade == Grade::Confirmed { Ok(member.reason.clone()) } else { Err(format!("it joined only as a probable match: {}", member.reason)) })
        })?;
        if session.instances().len() != 1 {
            return Err(format!("the javacore was listed as a separate event ({} events)", session.instances().len()));
        }
        let again = wait(&mut session, "the analysis repeating with the javacore", ANALYSIS, |s| outcome(s, first, before + 1))?;
        describe(&again, "memory")?;
        // The javacore names two threads by the address of their Thread objects, and both are
        // in the built-in dump: read is not enough, they have to become roots of the heap.
        let rows = again.javacore.as_ref().map_or(&[][..], |j| &j.threads[..]);
        let tied = rows.iter().filter(|t| t.joined).count();
        let roots = again.roots.as_ref().map_or(0, |r| r.thread_roots);
        if rows.len() != 2 || tied != 2 || roots != 2 {
            return Err(format!("the javacore's 2 threads came out as {} read, {tied} tied to objects in the heap dump and {roots} thread roots", rows.len()));
        }
        Ok(format!("{} Analysis repeated with both of its threads as roots", reason.trim_end_matches('.').to_string() + "."))
    }) {
        return;
    }

    if !report.check("Questions", || questions(&mut session, first)) {
        return;
    }

    if !report.check("Second event", || {
        slow_copy(&watched.join(OTHER_HEAP), &heap).map_err(|e| format!("could not copy the second dump: {e}"))?;
        let second = wait(&mut session, "the second dump being listed", SOON, |s| instance_of(s, OTHER_HEAP).map(Ok))?;
        if second == first {
            return Err("a dump from another process and time was put in the first event".into());
        }
        let done = wait(&mut session, "the second analysis finishing", ANALYSIS, |s| outcome(s, second, 1))?;
        describe(&done, "memory")?;
        // The first result must still answer: both are open at once.
        questions(&mut session, first)?;
        Ok("analysed while the first result stayed open".to_string())
    }) {
        return;
    }
    drop(session);

    // The same folder again, as a machine with almost no memory would see it: the files are
    // already there (so nothing starts by itself) and the index has to live on disk.
    let mut session = Session::headless(session_paths("cache-disk"), settings, Some(1));
    report.check("Disk index", || {
        let both = wait(&mut session, "the existing dumps being listed", SOON, |s| Some(Ok((instance_of(s, HEAP)?, instance_of(s, OTHER_HEAP)?))))?;
        for id in [both.0, both.1] {
            if session.runs.contains_key(&id) {
                return Err("a dump that was already in the folder was analysed without being asked".into());
            }
            session.apply(vec![Action::Run(id)]);
        }
        let mut last = String::new();
        for id in [both.0, both.1] {
            let done = wait(&mut session, "an analysis with the disk index finishing", ANALYSIS, |s| outcome(s, id, 1))?;
            last = describe(&done, "disk")?;
            questions(&mut session, id)?;
        }
        Ok(format!("two events on request; {last}"))
    });

    // The same dump when the disk has no room for its working files: Tenure says so before it
    // starts, and still reads the class list. (The free space is pretended; nothing is filled.)
    report.check("Too little disk space", || {
        let id = wait(&mut session, "the existing dumps being listed", SOON, |s| instance_of(s, HEAP).map(Ok))?;
        tenure_engine::disk::override_free_bytes(Some(32 << 20));
        session.apply(vec![Action::Run(id)]);
        let stopped = wait(&mut session, "the analysis stopping for want of disk space", ANALYSIS, |s| match outcome(s, id, 1) {
            Some(Ok(_)) => Some(Err("the analysis ran although the disk was reported full".to_string())),
            Some(Err(message)) => Some(Ok(message)),
            None => None,
        });
        tenure_engine::disk::override_free_bytes(None);
        let message = stopped?;
        if !message.starts_with("There is not enough free disk space to analyse this dump") {
            return Err(format!("the analysis stopped for another reason: {message}"));
        }
        let listed = session.runs.get(&id).and_then(|r| r.report.clone()).ok_or("nothing was shown in place of the analysis")?;
        let objects: u64 = listed.histogram.iter().map(|c| c.instances).sum();
        if listed.retained_ready || objects < 10_000 {
            return Err(format!("the class list shown in place of the analysis has {} classes and {objects} objects", listed.histogram.len()));
        }
        Ok(format!("stopped before any work; {} objects listed in {} classes", fmt::count(objects), fmt::count(listed.histogram.len() as u64)))
    });
    drop(session);
}

/// Exercise tree navigation, object inspection and HeapQL against one finished analysis.
fn questions(session: &mut Session, id: InstanceId) -> Result<String, String> {
    let job = session.runs.get(&id).and_then(|r| r.report_job).ok_or("there is no finished analysis to ask")?;
    let top = match ask(session, job, Query::Dominated { object: None })? {
        Answer::Objects(rows) if !rows.is_empty() => rows,
        Answer::Objects(_) => return Err("the dominator tree is empty".into()),
        other => return Err(format!("the dominator tree came back as {}", kind(&other))),
    };
    let largest = &top[0];
    match ask(session, job, Query::LargestDrop { object: None })? {
        Answer::RetainedDrop(Some(drop)) if drop.child_count > 0 && drop.parent.retained > drop.largest_child_bytes => {
            match ask(session, job, Query::Dominated { object: Some(drop.parent.id) })? {
                Answer::Objects(rows) if rows.first().is_some_and(|r| r.retained == drop.largest_child_bytes) => {}
                _ => return Err("the largest child in the drop did not match the opened subtree".into()),
            }
        }
        _ => return Err("no positive retained drop was found in the test heap".into()),
    }
    match ask(session, job, Query::Inspect { object: largest.id })? {
        Answer::Detail(_) => {}
        other => return Err(format!("inspecting an object came back as {}", kind(&other))),
    }
    let text = "SELECT class_name, instance_count, retained_size FROM class_histogram ORDER BY retained_size DESC LIMIT 5";
    match ask(session, job, Query::HeapQl { text: text.to_string(), page: 0, page_size: 50 })? {
        Answer::Table(_) => {}
        other => return Err(format!("a query came back as {}", kind(&other))),
    }
    Ok(format!("tree, largest drop, inspector and query answered. {} keeps {}", fmt::class(&largest.class_name), fmt::bytes(largest.retained)))
}

fn ask(session: &mut Session, job: JobId, query: Query) -> Result<Answer, String> {
    session.apply(vec![Action::Ask(job, query.clone())]);
    wait(session, "an answer", ANALYSIS, |s| match s.answers.get(job, &query) {
        Lookup::Ready(Answer::Error(message)) => Some(Err(message.clone())),
        Lookup::Ready(answer) => Some(Ok(answer.clone())),
        _ => None,
    })
}

fn kind(answer: &Answer) -> &'static str {
    match answer {
        Answer::Objects(_) => "a list of objects",
        Answer::RetainedDrop(_) => "a retained-size drop",
        Answer::Detail(_) => "one object",
        Answer::Table(_) => "a table",
        Answer::Error(_) => "an error",
    }
}

/// Keep the session's messages moving until `done` has an answer.
fn wait<T>(session: &mut Session, what: &str, limit: Duration, mut done: impl FnMut(&Session) -> Option<Result<T, String>>) -> Result<T, String> {
    let started = Instant::now();
    loop {
        session.pump();
        if let Some(result) = done(session) {
            return result;
        }
        if started.elapsed() > limit {
            let watcher = session.problems.last().map(|(_, message)| format!(" The watcher reported: {message}")).unwrap_or_default();
            // Where things stood, so that a stall says which part stalled.
            let runs: Vec<String> = session
                .runs
                .values()
                .filter(|r| r.active())
                .map(|r| format!(" An analysis was {} ({}).", if r.state == RunState::Queued { "queued" } else { "running" }, r.progress.detail))
                .collect();
            let runs = if session.runs.is_empty() { " No analysis had been started.".to_string() } else { runs.concat() };
            return Err(format!("gave up waiting {} s for {what}.{runs}{watcher}", limit.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The event whose heap dump has this file name.
fn instance_of(session: &Session, heap: &str) -> Option<InstanceId> {
    session.instances().into_iter().find(|v| v.grouping.heap.as_deref().and_then(Path::file_name).is_some_and(|n| n == heap)).map(|v| v.id)
}

/// The finished analysis of `id` at `revision` or later, or why it failed.
fn outcome(session: &Session, id: InstanceId, revision: u32) -> Option<Result<Arc<RunReport>, String>> {
    let run = session.runs.get(&id).filter(|r| r.revision >= revision)?;
    match run.state {
        RunState::Done => Some(run.report.clone().ok_or_else(|| "the analysis finished without a report".to_string())),
        RunState::Failed => Some(Err(run.error.clone().unwrap_or_else(|| "the analysis failed without saying why".to_string()))),
        _ => None,
    }
}

fn describe(report: &RunReport, storage: &str) -> Result<String, String> {
    let totals = report.totals.as_ref().ok_or("the report has no heap totals")?;
    if !report.retained_ready {
        return Err("retained sizes were not computed".into());
    }
    if totals.instances + totals.arrays < 10_000 || totals.classes < 700 {
        return Err(format!("the heap came out too small: {} objects, {} classes", totals.instances + totals.arrays, totals.classes));
    }
    let checked = report.validation.as_ref().ok_or("the generated HPROF was not checked")?;
    let used = report.storage.as_ref().map_or("unknown", |s| s.mode.as_str());
    if used != storage {
        return Err(format!("the index was kept in {used} storage, not {storage}"));
    }
    Ok(format!("{} objects in {} classes; {} HPROF written and checked; {used} index", fmt::count(totals.instances + totals.arrays), fmt::count(totals.classes), fmt::bytes(checked.bytes)))
}

/// Write a file the way a copy over a slow link arrives: part of it, a pause, the rest.
fn slow_copy(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let (head, tail) = bytes.split_at(bytes.len() / 2);
    let mut file = File::create(path)?;
    file.write_all(head)?;
    file.flush()?;
    std::thread::sleep(Duration::from_millis(500));
    file.write_all(tail)?;
    file.sync_all()
}

/// A javacore for the built-in dump's event: same process, same second, same JVM build. It is
/// written here rather than carried as a file because a real javacore records the machine it
/// came from (paths, environment, user name).
fn javacore() -> String {
    let lines = [
        "0SECTION       TITLE subcomponent dump routine",
        "NULL           ===============================",
        "1TICHARSET     UTF-8",
        "1TISIGINFO     Dump Event \"systhrow\" (00040000) Detail \"java/lang/OutOfMemoryError\" \"Java heap space\" received",
        "1TIDATETIMEUTC Date: 2026/12/04 at 16:13:33:229 (UTC)",
        "1TIDATETIME    Date: 2026/12/04 at 10:13:33:229",
        "1TIFILENAME    Javacore filename:    javacore.20261204.101333.82225.0002.txt",
        "1TIREQFLAGS    Request Flags: 0x41 (exclusive+preempt)",
        "1TIPREPSTATE   Prep State: 0x84 (exclusive_vm_access+trace_disabled)",
        "NULL           ------------------------------------------------------------------------",
        "0SECTION       ENVINFO subcomponent dump routine",
        "NULL           =================================",
        "1CIJAVAVERSION JRE 21 Mac OS X aarch64-64 (build 21.0.13.0.3+1-LTS)",
        "1CIPROCESSID   Process ID: 82225 (0x14131)",
        "NULL           ------------------------------------------------------------------------",
        "0SECTION       THREADS subcomponent dump routine",
        "NULL           =================================",
        "NULL",
        "1XMTHDINFO     Thread Details",
        "NULL",
        "3XMTHREADINFO      \"main\" J9VMThread:0x00000001010CAD00, omrthread_t:0x000000758AC10050, java/lang/Thread:0x00000001103285F8, state:R, rawStateValue:0x1, prio=5",
        "3XMJAVALTHREAD            (java/lang/Thread getId:0x2, isDaemon:false)",
        "3XMTHREADINFO1            (native thread ID:0x23FF3F, native priority:0x5, native policy:UNKNOWN, vmstate:R, vm thread flags:0x00041020)",
        "3XMTHREADINFO3           Java callstack:",
        "4XESTACKTRACE                at Capture.main(Capture.java:12)",
        "3XMTHREADINFO3           No native callstack available for this thread",
        "NULL",
        "3XMTHREADINFO      \"offline-fixture-worker\" J9VMThread:0x000000758AF1AB00, omrthread_t:0x000000758AF21050, java/lang/Thread:0x0000000110331448, state:CW, rawStateValue:0x4, prio=5",
        "3XMJAVALTHREAD            (java/lang/Thread getId:0x1A, isDaemon:true)",
        "3XMTHREADINFO1            (native thread ID:0x23FF76, native priority:0x5, native policy:UNKNOWN, vmstate:CW, vm thread flags:0x00000101)",
        "3XMTHREADINFO3           Java callstack:",
        "4XESTACKTRACE                at java/lang/Object.waitImpl(Native Method)",
        "4XESTACKTRACE                at java/lang/Object.wait(Bytecode PC:8)",
        "4XESTACKTRACE                at java/lang/Object.wait(Bytecode PC:3)",
        "4XESTACKTRACE                at Capture.waitHere(Capture.java:17)",
        "4XESTACKTRACE                at java/lang/Thread.runWith(Bytecode PC:7)",
        "4XESTACKTRACE                at java/lang/Thread.run(Bytecode PC:19)",
        "3XMTHREADINFO3           No native callstack available for this thread",
        "NULL",
        "NULL           ------------------------------------------------------------------------",
        "0SECTION       Javadump End section",
        "NULL           ---------------------- END OF DUMP -------------------------------------",
    ];
    lines.join("\n") + "\n"
}

/// Remove the scratch folder. On Windows this fails while any file in it is still open or
/// mapped, which is exactly what it is here to find.
fn clean_up(work: &Path) -> Result<String, String> {
    if !work.exists() {
        return Ok("nothing was left behind".to_string());
    }
    let started = Instant::now();
    let mut last = None;
    // The engine's threads let go of their files a moment after the session is dropped.
    while started.elapsed() < Duration::from_secs(10) {
        match fs::remove_dir_all(work) {
            Ok(()) => return Ok("scratch folder removed; no file was left open".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("scratch folder removed; no file was left open".to_string()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("could not remove {}: {}", work.display(), last.map_or_else(|| "it is still there".to_string(), |e| e.to_string())))
}
