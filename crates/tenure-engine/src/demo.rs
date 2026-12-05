//! Synthetic results for interface work. Deterministic, so screenshots are comparable.
//!
//! The numbers hang together: the heap is the sum of the histogram's shallow sizes, suspects'
//! shares are of that heap, the dominator tree's top level adds up to less than it, and every
//! object the tree mentions can be inspected, traced to a root and asked for its referrers.
//! The histogram is padded to 21,412 classes so the interface is exercised at a real size.
//! The run for PID 82225 fails part-way, to show what a failed run looks like, and the one for
//! PID 5120 is more than the computer can analyse: it stops with its class list on screen.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use tenure_core::report::*;
use tenure_core::{Progress, RootMode, RunRequest, Stage};

use crate::model::{Answer, HeapModel, Query, RetainedDrop};
use crate::pipeline::Emit;

const CLASSES: &[(&str, u64, u64, u64)] = &[
    // name, instances, shallow, retained
    ("org/apache/derby/impl/services/cache/ConcurrentCache", 4, 192, 412_316_860),
    ("com/ibm/ws/cache/Cache", 12, 1_344, 153_600_000),
    ("java/util/concurrent/ConcurrentHashMap$Node", 1_204_551, 38_545_632, 268_435_456),
    ("byte[]", 318_204, 381_681_664, 381_681_664),
    ("java/lang/String", 912_337, 21_896_088, 189_332_112),
    ("char[]", 402_118, 96_508_320, 96_508_320),
    ("com/ibm/ws/session/store/memory/MemorySession", 18_442, 1_917_968, 58_720_256),
    ("java/util/HashMap$Node", 644_020, 20_608_640, 71_303_168),
    ("java/lang/Object[]", 115_952, 14_842_112, 64_424_509),
    ("org/eclipse/osgi/internal/loader/EquinoxClassLoader", 412, 46_144, 25_165_824),
    ("java/lang/Class", 21_412, 2_740_736, 33_554_432),
    ("java/util/LinkedHashMap$Entry", 211_904, 8_476_160, 25_165_824),
    ("com/ibm/ejs/ras/TraceComponent", 9_218, 589_952, 3_145_728),
    ("java/util/ArrayList", 188_310, 4_519_440, 8_388_608),
    ("java/lang/Integer", 402_771, 6_444_336, 6_444_336),
    ("java/util/concurrent/locks/ReentrantLock$NonfairSync", 30_114, 963_648, 963_648),
];

/// How many classes the demo heap has, padding included.
const CLASS_COUNT: u64 = 21_412;

/// A small, fixed pseudo-random sequence: the same "random" heap every time.
fn mix(i: u64) -> u64 {
    let mut x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5851_F42D_4C95_7F2D;
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 29)
}

/// Thousands of ordinary application classes, each small, with believable names.
fn padding() -> Vec<ClassRow> {
    const PACKAGES: &[&str] = &[
        "com/acme/orders/api",
        "com/acme/orders/model",
        "com/acme/orders/persistence",
        "com/acme/billing/invoice",
        "com/acme/billing/tax",
        "com/acme/catalog/search",
        "com/acme/customer/profile",
        "org/apache/derby/impl/sql/execute",
        "org/apache/derby/iapi/types",
        "org/apache/derby/impl/store/access/btree",
        "com/ibm/ws/webcontainer/srt",
        "com/ibm/ws/http/channel/internal",
        "com/ibm/ws/jdbc/internal",
        "com/ibm/ws/kernel/service/util",
        "com/ibm/ws/security/authentication",
        "org/eclipse/osgi/internal/framework",
        "com/fasterxml/jackson/databind/deser",
        "org/hibernate/engine/spi",
        "io/netty/buffer",
        "sun/reflect/generated",
    ];
    const WORDS: &[&str] = &[
        "Order", "Customer", "Invoice", "Request", "Response", "Line", "Price", "Context", "Session", "Account", "Payment", "Address", "Query", "Result", "Page",
        "Index", "Row", "Column", "Token", "Entry", "Item", "Tax", "Rule", "Event", "Message", "Header", "Cookie", "Channel", "Buffer", "Cursor",
    ];
    const ROLES: &[&str] = &["Handler", "Factory", "Builder", "Provider", "Mapper", "Listener", "Registry", "Adapter", "Service", "Manager", "Resolver", "Descriptor", "Cache", "Holder", "Key"];
    const SUFFIX: &[&str] = &["", "Impl", "$1", "$Entry", "Proxy", "$State"];
    let combos = (PACKAGES.len() * WORDS.len() * ROLES.len() * SUFFIX.len()) as u64;
    let n = CLASS_COUNT - CLASSES.len() as u64;
    (0..n)
        .map(|i| {
            // A multiplier coprime with the number of combinations visits each name once.
            let k = (i * 7_919 + 13) % combos;
            let (s, k) = (k % SUFFIX.len() as u64, k / SUFFIX.len() as u64);
            let (r, k) = (k % ROLES.len() as u64, k / ROLES.len() as u64);
            let (w, k) = (k % WORDS.len() as u64, k / WORDS.len() as u64);
            let p = k % PACKAGES.len() as u64;
            let h = mix(i);
            let shallow = 64 + (h % 8_000) / 8 * 8;
            let instances = (shallow / (16 + h % 48)).max(1);
            let retained = shallow * (1 + (h >> 20) % 3);
            ClassRow {
                class_name: format!("{}.{}{}{}", PACKAGES[p as usize].replace('/', "."), WORDS[w as usize], ROLES[r as usize], SUFFIX[s as usize]),
                instances,
                shallow,
                retained: Some(retained),
            }
        })
        .collect()
}

pub struct DemoModel;

fn thread(name: &str, state: &str, object: Option<u64>, joined: bool, frames: &[&str]) -> ThreadRow {
    ThreadRow { name: name.into(), state: state.into(), object_id: object, joined, frames: frames.iter().map(|f| f.to_string()).collect(), snap_name: None }
}

/// A WebSphere Liberty process under load: executor threads inserting into the Derby page cache,
/// some blocked behind them, the rest idle; then the JVM's own threads.
fn threads() -> Vec<ThreadRow> {
    let insert: &[&str] = &[
        "org.apache.derby.impl.services.cache.ConcurrentCache.insert(ConcurrentCache.java:292)",
        "org.apache.derby.impl.services.cache.ConcurrentCache.create(ConcurrentCache.java:351)",
        "org.apache.derby.impl.store.raw.data.BaseDataFileFactory.newPage(BaseDataFileFactory.java:611)",
        "org.apache.derby.impl.store.raw.data.BaseContainer.addPage(BaseContainer.java:298)",
        "org.apache.derby.impl.store.access.heap.HeapController.doInsert(HeapController.java:307)",
        "org.apache.derby.impl.sql.execute.InsertResultSet.normalInsertCore(InsertResultSet.java:1081)",
        "org.apache.derby.impl.sql.GenericPreparedStatement.executeStmt(GenericPreparedStatement.java:472)",
        "org.apache.derby.impl.jdbc.EmbedPreparedStatement.executeUpdate(EmbedPreparedStatement.java:327)",
        "com.ibm.ws.rsadapter.jdbc.WSJdbcPreparedStatement.executeUpdate(WSJdbcPreparedStatement.java:520)",
        "com.acme.orders.persistence.OrderRepository.save(OrderRepository.java:88)",
        "com.acme.orders.api.OrderResource.create(OrderResource.java:61)",
        "com.ibm.ws.webcontainer.servlet.ServletWrapper.service(ServletWrapper.java:1258)",
        "com.ibm.ws.threading.internal.ExecutorServiceImpl$RunnableWrapper.run(ExecutorServiceImpl.java:238)",
        "java.util.concurrent.ThreadPoolExecutor.runWorker(ThreadPoolExecutor.java:1160)",
        "java.lang.Thread.run(Thread.java:822)",
    ];
    let blocked: &[&str] = &[
        "org.apache.derby.impl.services.cache.ConcurrentCache.findCached(ConcurrentCache.java:243)",
        "org.apache.derby.impl.store.raw.data.BaseContainer.getPage(BaseContainer.java:410)",
        "org.apache.derby.impl.store.access.btree.BTreeScan.positionAtStartPosition(BTreeScan.java:311)",
        "org.apache.derby.impl.sql.execute.TableScanResultSet.openCore(TableScanResultSet.java:250)",
        "org.apache.derby.impl.jdbc.EmbedPreparedStatement.executeQuery(EmbedPreparedStatement.java:285)",
        "com.acme.catalog.search.CatalogSearch.byKeyword(CatalogSearch.java:142)",
        "com.ibm.ws.threading.internal.ExecutorServiceImpl$RunnableWrapper.run(ExecutorServiceImpl.java:238)",
        "java.lang.Thread.run(Thread.java:822)",
    ];
    let idle: &[&str] = &[
        "java.lang.Object.wait(Native Method)",
        "java.lang.Object.wait(Object.java:218)",
        "com.ibm.ws.threading.internal.BoundedBuffer.waitGet_(BoundedBuffer.java:176)",
        "com.ibm.ws.threading.internal.BoundedBuffer.take(BoundedBuffer.java:542)",
        "java.util.concurrent.ThreadPoolExecutor.getTask(ThreadPoolExecutor.java:1085)",
        "java.util.concurrent.ThreadPoolExecutor.runWorker(ThreadPoolExecutor.java:1147)",
        "java.lang.Thread.run(Thread.java:822)",
    ];
    let session: &[&str] = &[
        "java.util.HashMap.resize(HashMap.java:704)",
        "java.util.HashMap.putVal(HashMap.java:663)",
        "com.ibm.ws.session.store.memory.MemorySession.setAttribute(MemorySession.java:410)",
        "com.ibm.ws.session.http.HttpSessionImpl.setAttribute(HttpSessionImpl.java:156)",
        "com.acme.customer.profile.ProfileFilter.doFilter(ProfileFilter.java:57)",
        "com.ibm.ws.webcontainer.filter.WebAppFilterChain.doFilter(WebAppFilterChain.java:201)",
        "com.ibm.ws.threading.internal.ExecutorServiceImpl$RunnableWrapper.run(ExecutorServiceImpl.java:238)",
        "java.lang.Thread.run(Thread.java:822)",
    ];
    let parked: &[&str] = &[
        "sun.misc.Unsafe.park(Native Method)",
        "java.util.concurrent.locks.LockSupport.parkNanos(LockSupport.java:226)",
        "java.util.concurrent.locks.AbstractQueuedSynchronizer$ConditionObject.awaitNanos(AbstractQueuedSynchronizer.java:2089)",
        "java.util.concurrent.ScheduledThreadPoolExecutor$DelayedWorkQueue.take(ScheduledThreadPoolExecutor.java:1104)",
        "java.util.concurrent.ThreadPoolExecutor.getTask(ThreadPoolExecutor.java:1085)",
        "java.lang.Thread.run(Thread.java:822)",
    ];
    let mut out = Vec::new();
    for n in 1..=24u64 {
        let name = format!("Default Executor-thread-{n}");
        let object = Some(0xf31a_0000 + n * 0x140);
        let (state, frames) = match n {
            14 | 2 | 9 => ("R", insert),
            5 | 17 | 21 => ("B", blocked),
            11 => ("R", session),
            _ => ("CW", idle),
        };
        out.push(thread(&name, state, object, true, frames));
    }
    out.push(thread("Scheduled Executor-thread-1", "P", Some(0xf31a_4000), true, parked));
    out.push(thread("Deferrable Alarm : 0", "P", Some(0xf31a_4140), true, parked));
    out.push(thread("DerbyRawStoreDaemon", "CW", Some(0xf31a_4280), true, &["java.lang.Object.wait(Native Method)", "org.apache.derby.impl.services.daemon.BasicDaemon.rest(BasicDaemon.java:576)", "org.apache.derby.impl.services.daemon.BasicDaemon.run(BasicDaemon.java:390)", "java.lang.Thread.run(Thread.java:822)"]));
    out.push(thread("Finalizer thread", "CW", Some(0xf31a_43c0), true, &["java.lang.Object.wait(Native Method)", "java.lang.ref.ReferenceQueue.remove(ReferenceQueue.java:143)", "java.lang.ref.Finalizer$FinalizerThread.run(Finalizer.java:211)"]));
    out.push(thread("Attach API wait loop", "R", Some(0xf31a_4500), true, &["com.ibm.tools.attach.target.IPC.waitSemaphore(Native Method)", "com.ibm.tools.attach.target.CommonDirectory.waitSemaphore(CommonDirectory.java:259)", "com.ibm.tools.attach.target.WaitLoop.waitForNotification(WaitLoop.java:66)", "com.ibm.tools.attach.target.WaitLoop.run(WaitLoop.java:154)"]));
    out.push(thread("Inbound Channel Thread : 0", "R", Some(0xf31a_4640), true, &["sun.nio.ch.EPollArrayWrapper.epollWait(Native Method)", "sun.nio.ch.EPollSelectorImpl.doSelect(EPollSelectorImpl.java:93)", "com.ibm.ws.tcpchannel.internal.NioSelectorManager.run(NioSelectorManager.java:118)", "java.lang.Thread.run(Thread.java:822)"]));
    out.push(thread("Signal Dispatcher", "R", Some(0xf31a_4780), true, &[]));
    out.push(thread("Signal Reporter", "CW", Some(0xf31a_48c0), false, &[]));
    for n in 0..4 {
        out.push(thread(&format!("GC Worker{}", if n == 0 { String::new() } else { format!(" {n}") }), "P", None, false, &[]));
    }
    for n in 0..3 {
        out.push(thread(&format!("JIT Compilation Thread-00{n}"), "CW", None, false, &[]));
    }
    out.push(thread("JIT Diagnostic Compilation Thread-007 Suspended", "S", None, false, &[]));
    out.push(thread("JIT-SamplerThread", "CW", None, false, &[]));
    out.push(thread("Common-Cleaner", "Z", Some(0xf31a_4a00), false, &[]));
    out
}

fn report_for(request: &RunRequest) -> RunReport {
    let name = request.inputs.heap.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut histogram: Vec<ClassRow> = CLASSES.iter().map(|&(n, i, s, r)| ClassRow { class_name: n.replace('/', "."), instances: i, shallow: s, retained: Some(r) }).collect();
    histogram.extend(padding());
    histogram.sort_by_key(|c| std::cmp::Reverse(c.retained.unwrap_or(c.shallow)));
    let total: u64 = histogram.iter().map(|c| c.shallow).sum();
    let instances: u64 = histogram.iter().map(|c| c.instances).sum();
    let share = |r: u64| (r as f64 * 1000.0 / total as f64).round() / 10.0;
    let has_javacore = request.inputs.javacore.is_some();
    let has_snap = request.inputs.snap.is_some();
    let has_core = request.inputs.core.is_some();
    let build = "JRE 1.8.0 Linux amd64-64 (build 8.0.6.11 - pxa6480sr6fp11-20200602_01(SR6 FP11))";
    let mut threads = threads();
    if has_snap {
        for t in threads.iter_mut().filter(|t| !t.name.starts_with("GC")) {
            t.snap_name = Some(t.name.clone());
        }
    }
    let snap_threads: Vec<(String, String)> = threads.iter().enumerate().filter(|(_, t)| t.snap_name.is_some()).map(|(i, t)| (format!("0x{:x}", 0x1f2_c400 + i * 0x700), t.name.clone())).collect();
    let thread_roots = if has_javacore { threads.iter().filter(|t| t.joined).count() as u64 } else { 0 };
    let mut evidence = Vec::new();
    if has_javacore {
        evidence.push(EvidenceCard {
            title: "Javacore".into(),
            detail: format!("Capture filenames agree on PID and time. {} thread records; {thread_roots} type-checked thread roots, 1,204 stack frames and 21,412 class loader links in HPROF.", threads.len()),
            tone: Tone::Good,
        });
    }
    if has_snap {
        evidence.push(EvidenceCard { title: "Snap trace".into(), detail: format!("Capture filenames agree on PID and time. 96 trace buffers, {} trace thread IDs, all also present in the javacore.", snap_threads.len()), tone: Tone::Good });
    }
    if has_core {
        evidence.push(EvidenceCard {
            title: "System core".into(),
            detail: "Capture filenames agree on PID and time within 2 s. 64-bit ELF, 1,412 file-backed memory segments, JVM PID 3576. DDR layout verified. 41,220 named instance field declarations and 39,298 static values. 4,298 permanent class roots, 92 VM thread roots and 47 JNI global roots matched the PHD.".into(),
            tone: Tone::Good,
        });
        evidence.push(EvidenceCard {
            title: "Arrays the core could not confirm".into(),
            detail: "54 primitive arrays sit in memory the core does not cover. They keep their PHD size with zeroed contents; their addresses are in the fallback list.".into(),
            tone: Tone::Warning,
        });
    }
    let hprof_name = name.replace(".phd", ".hprof");
    let hprof = if cfg!(windows) { format!("C:\\Users\\ops\\AppData\\Local\\Tenure\\cache\\3576-r1\\{hprof_name}") } else { format!("/Users/ops/Library/Caches/Tenure/3576-r1/{hprof_name}") };
    RunReport {
        source: Some(SourceSummary {
            name,
            phd_version: 6,
            pointer_bytes: 8,
            build: build.into(),
            records: 1_352_386,
            classes: CLASS_COUNT,
            instances: 1_001_666,
            object_arrays: 115_952,
            primitive_arrays: 216_443,
            placeholder_bytes: 381_681_664,
            synthesized_array_classes: 3,
            anchors: 18,
        }),
        evidence,
        coverage: has_core.then(|| Coverage {
            primitive_arrays: 191_174,
            primitive_bytes: 378_490_112,
            object_arrays: 115_952,
            array_fallbacks: 54,
            empty_arrays: 25_215,
            named_objects: 1_001_662,
            field_fallbacks: 4,
            instance_field_declarations: 41_220,
            static_values: 39_298,
            loader_links: 21_412,
            fallback_csv: None,
        }),
        roots: Some(RootSummary {
            mode: request.options.roots,
            thread_roots,
            vm_thread_roots: if has_core { 92 } else { 0 },
            jni_globals: if has_core { 47 } else { 0 },
            permanent_classes: if has_core { 4_298 } else { 0 },
            synthetic_anchors: if request.options.roots == RootMode::SyntheticAnchors { 18 } else { 0 },
            stack_frames: if has_javacore { 1_204 } else { 0 },
            omitted_frames: if has_javacore { 6 } else { 0 },
        }),
        validation: Some(Validation { bytes: 702_416_884, id_bytes: 8, version: "JAVA PROFILE 1.0.2".into(), classes: CLASS_COUNT + 21, instances: 1_001_666, object_arrays: 115_952, primitive_arrays: 216_443, roots: 4_455, segments: 322, missing_roots: 0 }),
        javacore: has_javacore.then(|| JavacoreSummary {
            name: "javacore.20200804.025944.3576.0004.txt".into(),
            date: "2020/08/04 at 02:59:44:386".into(),
            event: "Dump Event \"systhrow\" (00040000) Detail \"java/lang/OutOfMemoryError\" \"Java heap space\" received".into(),
            build: build.into(),
            encoding: "utf-8".into(),
            threads: threads.clone(),
        }),
        snap: has_snap.then(|| SnapSummary { name: "Snap.20200804.025944.3576.0006.trc".into(), build: "JRE 1.8.0 Linux amd64-64".into(), formatted: false, buffers: 96, threads: snap_threads, lines: vec![] }),
        totals: Some(HeapTotals { total_heap_size: total, reachable_heap_size: Some(total - 9_437_184), instances, classes: CLASS_COUNT, arrays: 332_395, gc_roots: 4_455 }),
        histogram,
        suspects: vec![
            Suspect {
                class_name: "org.apache.derby.impl.services.cache.ConcurrentCache".into(),
                object_id: Some(PAGE_CACHE),
                retained: 412_316_860,
                retained_percent: share(412_316_860),
                description: "One cache, named \"PageCache\", keeps 393 MB alive through a ConcurrentHashMap of 1.2 million pages. It is meant to hold 1,000.".into(),
                accumulation_point: Some("java.util.concurrent.ConcurrentHashMap$Node[]".into()),
            },
            Suspect {
                class_name: "com.ibm.ws.cache.Cache".into(),
                object_id: Some(DYNACACHE),
                retained: 153_600_000,
                retained_percent: share(153_600_000),
                description: "12 instances of the WebSphere dynamic cache together keep 146 MB alive. The largest, \"baseCache\", holds 38 MB of rendered fragments.".into(),
                accumulation_point: Some("java.util.HashMap$Node[]".into()),
            },
            Suspect {
                class_name: "com.ibm.ws.session.store.memory.MemorySession".into(),
                object_id: None,
                retained: 58_720_256,
                retained_percent: share(58_720_256),
                description: "18,442 HTTP sessions keep 56 MB alive, about 3 KB each. Most hold a customer profile and its order history.".into(),
                accumulation_point: None,
            },
        ],
        waste: Some(WasteSummary {
            total_wasted: 31_457_280,
            duplicate_strings: vec![
                WasteRow { label: "\"SELECT * FROM APP.ORDERS WHERE CUSTOMER_ID = ?\"".into(), count: 18_204, wasted_bytes: 9_437_184 },
                WasteRow { label: "\"application/json;charset=UTF-8\"".into(), count: 41_870, wasted_bytes: 3_349_600 },
                WasteRow { label: "\"en-US\"".into(), count: 92_118, wasted_bytes: 2_947_776 },
            ],
            empty_collections: vec![WasteRow { label: "java.util.ArrayList".into(), count: 91_002, wasted_bytes: 7_280_160 }, WasteRow { label: "java.util.HashMap".into(), count: 18_442, wasted_bytes: 885_216 }],
            over_allocated: vec![WasteRow { label: "java.util.HashMap$Node[]".into(), count: 2_311, wasted_bytes: 1_112_928 }],
            boxed_primitives: vec![WasteRow { label: "java.lang.Integer".into(), count: 402_771, wasted_bytes: 6_444_336 }],
        }),
        storage: Some(StorageInfo { mode: "memory".into(), estimated_index_bytes: 1_288_490_188, physical_memory_bytes: 34_359_738_368 }),
        hprof: Some(hprof.into()),
        retained_ready: true,
        elapsed_ms: 0,
    }
}

pub fn run(request: &RunRequest, cancel: &AtomicBool, emit: &dyn Fn(Emit)) -> Result<(RunReport, Arc<dyn HeapModel>), String> {
    let full = report_for(request);
    // One event in the demo folder has a heap dump that was cut off while being copied.
    let truncated = request.inputs.heap.to_string_lossy().contains(".82225.");
    // Another is from a JVM far larger than this computer.
    let too_large = request.inputs.heap.to_string_lossy().contains(".5120.");
    for stage in Stage::STEPS {
        for step in 0..=8 {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            if truncated && stage == Stage::STEPS[1] && step == 5 {
                return Err("The heap dump ends early: record 812,433 at byte 48,211,034 is cut off. It was probably still being copied when it was read; analyze again once the copy has finished.".into());
            }
            emit(Emit::Progress(Progress::new(stage, Some(step as f32 / 8.0), stage.label())));
            thread::sleep(Duration::from_millis(45));
        }
        if stage == Stage::Check {
            emit(Emit::Partial(RunReport { totals: None, histogram: vec![], suspects: vec![], waste: None, storage: None, retained_ready: false, ..full.clone() }));
        }
        if stage == Stage::Index {
            let mut shallow = full.clone();
            shallow.retained_ready = false;
            shallow.suspects.clear();
            shallow.waste = None;
            for row in &mut shallow.histogram {
                row.retained = None;
            }
            shallow.histogram.sort_by_key(|c| std::cmp::Reverse(c.shallow));
            if let Some(t) = &mut shallow.totals {
                t.reachable_heap_size = None;
            }
            emit(Emit::Partial(shallow));
            if too_large {
                return Err("This dump is too large to analyse in full on this computer. It holds 412.6 M objects, and working out what keeps them in memory needs about 19 GB of memory; Tenure can use up to 12 GB of this computer's 16 GB. A computer with more memory can open it. The Histogram still lists every class with its instance count and size, without what each one keeps in memory.".into());
            }
        }
    }
    Ok((full, Arc::new(DemoModel)))
}

// ------------------------------------------------------------------------- object graph

const PAGE_CACHE: u64 = 0xf28e_ae20;
const DYNACACHE: u64 = 0xe01f_3348;

struct Node {
    row: ObjectRow,
    parent: Option<u64>,
    children: Vec<u64>,
    fields: Vec<FieldRow>,
    text: Option<String>,
}

#[derive(Default)]
struct Graph {
    nodes: HashMap<u64, Node>,
    top: Vec<u64>,
    next: u64,
}

impl Graph {
    fn add(&mut self, parent: Option<u64>, id: Option<u64>, node_type: &str, class: &str, shallow: u64, retained: u64, via: &str) -> u64 {
        let id = id.unwrap_or_else(|| {
            self.next += shallow.div_ceil(8).max(2) * 8;
            self.next
        });
        // Real runs spell class names with dots; so does the demo.
        let class = &class.replace('/', ".");
        let row = ObjectRow { id, node_type: node_type.into(), class_name: class.into(), shallow, retained, via: (!via.is_empty()).then(|| via.to_string()), has_children: false };
        self.nodes.insert(id, Node { row, parent, children: vec![], fields: vec![], text: None });
        match parent {
            Some(p) => {
                let parent = self.nodes.get_mut(&p).expect("parent first");
                parent.children.push(id);
                parent.row.has_children = true;
                parent.fields.push(FieldRow { name: via.into(), type_name: class.into(), value: format!("0x{id:x}"), reference: Some(id) });
            }
            None => self.top.push(id),
        }
        id
    }

    fn value(&mut self, id: u64, name: &str, type_name: &str, value: &str) {
        self.nodes.get_mut(&id).unwrap().fields.push(FieldRow { name: name.into(), type_name: type_name.into(), value: value.into(), reference: None });
    }

    fn string(&mut self, parent: u64, via: &str, text: &str) -> u64 {
        let bytes = 24 + 16 + text.len() as u64 * 2;
        let s = self.add(Some(parent), None, "Instance", "java/lang/String", 24, bytes, via);
        let chars = self.add(Some(s), None, "Array", "char[]", 16 + text.len() as u64 * 2, 16 + text.len() as u64 * 2, "value");
        self.nodes.get_mut(&chars).unwrap().text = Some(text.into());
        self.value(s, "hash", "int", &format!("{}", mix(text.len() as u64) as i32));
        let node = self.nodes.get_mut(&s).unwrap();
        node.text = Some(text.into());
        node.fields.retain(|f| f.name != "value");
        node.fields.insert(0, FieldRow { name: "value".into(), type_name: "char[]".into(), value: format!("0x{chars:x}"), reference: Some(chars) });
        s
    }

    /// A hash map with `n` entries shown, each holding what `entry` builds.
    #[allow(clippy::too_many_arguments)]
    fn map(&mut self, parent: u64, via: &str, class: &str, node_class: &str, total: u64, shown: u64, size: u64, entry: &mut dyn FnMut(&mut Graph, u64, u64)) -> u64 {
        let m = self.add(Some(parent), None, "Instance", class, 64, total, via);
        self.value(m, "size", "int", &size.to_string());
        let table = self.add(Some(m), None, "Array", &format!("{node_class}[]"), 16 + size.next_power_of_two() * 8, total - 64, "table");
        for i in 0..shown {
            let each = (total - 64) / size.max(1);
            let weight = each + each * (shown - i) / shown; // a few heavier than average
            let n = self.add(Some(table), None, "Instance", node_class, 32, weight, &format!("[{}]", mix(i) % size.next_power_of_two()));
            self.value(n, "hash", "int", &format!("{}", mix(i + 7) as i32));
            entry(self, n, i);
        }
        m
    }
}

fn graph() -> &'static Graph {
    static GRAPH: OnceLock<Graph> = OnceLock::new();
    GRAPH.get_or_init(|| {
        let mut g = Graph { next: 0xf400_0000, ..Default::default() };

        // 1. Derby's page cache, configured for 1,000 pages and holding 1.2 million.
        let cache = g.add(None, Some(PAGE_CACHE), "Instance", "org/apache/derby/impl/services/cache/ConcurrentCache", 48, 412_316_860, "");
        g.string(cache, "name", "PageCache");
        g.value(cache, "maxSize", "int", "1000");
        g.value(cache, "stopped", "boolean", "false");
        g.map(cache, "cache", "java/util/concurrent/ConcurrentHashMap", "java/util/concurrent/ConcurrentHashMap$Node", 412_316_000, 40, 1_204_551, &mut |g, node, i| {
            let key = g.add(Some(node), None, "Instance", "org/apache/derby/iapi/store/raw/PageKey", 24, 64, "key");
            g.value(key, "pageNumber", "long", &(81_244 + i * 17).to_string());
            let page = g.add(Some(node), None, "Instance", "org/apache/derby/impl/services/cache/CacheEntry", 40, 4_320, "val");
            g.value(page, "keepCount", "int", "0");
            let stored = g.add(Some(page), None, "Instance", "org/apache/derby/impl/store/raw/data/StoredPage", 160, 4_256, "cacheable");
            g.value(stored, "isDirty", "boolean", if i % 3 == 0 { "true" } else { "false" });
            g.add(Some(stored), None, "Array", "byte[]", 4_112, 4_112, "pageData");
        });
        g.add(Some(cache), None, "Instance", "java/util/concurrent/locks/ReentrantLock", 16, 48, "evictionLock");
        if let Some(n) = g.nodes.get_mut(&cache) {
            n.fields.sort_by_key(|f| f.reference.is_some());
        }

        // 2. Dynamic caches: twelve, four shown at the top.
        for (k, (name, size)) in [("baseCache", 39_845_888u64), ("ws/com.acme/fragments", 31_457_280), ("ws/com.acme/catalog", 18_874_368), ("ws/com.ibm.ws.security", 6_291_456)].into_iter().enumerate() {
            let id = if k == 0 { Some(DYNACACHE) } else { None };
            let c = g.add(None, id, "Instance", "com/ibm/ws/cache/Cache", 112, size, "");
            g.string(c, "cacheName", name);
            g.value(c, "cacheSizeInMB", "int", "-1");
            let entries = 1_200 + (size / 4096) as u64;
            g.map(c, "entryHashtable", "java/util/HashMap", "java/util/HashMap$Node", size - 200, 24, entries, &mut |g, node, i| {
                g.string(node, "key", &format!("/acme/fragment/{}?lang=en-US", 1000 + i * 37));
                let e = g.add(Some(node), None, "Instance", "com/ibm/ws/cache/CacheEntry", 96, 3_800, "value");
                g.value(e, "timeLimit", "int", "-1");
                g.add(Some(e), None, "Array", "byte[]", 3_640, 3_640, "value");
            });
        }

        // 3. HTTP sessions, held by the in-memory store.
        let store = g.add(None, None, "Instance", "com/ibm/ws/session/store/memory/MemoryStore", 88, 58_720_256, "");
        g.string(store, "storeId", "default_host/acme-shop");
        g.map(store, "_sessions", "java/util/concurrent/ConcurrentHashMap", "java/util/concurrent/ConcurrentHashMap$Node", 58_719_000, 20, 18_442, &mut |g, node, i| {
            let s = g.add(Some(node), None, "Instance", "com/ibm/ws/session/store/memory/MemorySession", 104, 3_180, "val");
            g.string(s, "_sessionId", &format!("0000{:x}:1d{:03}", mix(i) & 0xffff_ffff, i));
            g.value(s, "_maxInactiveInterval", "int", "1800");
            let attrs = g.add(Some(s), None, "Instance", "java/util/HashMap", 48, 2_900, "_attributes");
            g.value(attrs, "size", "int", "3");
            g.add(Some(attrs), None, "Instance", "com/acme/customer/profile/CustomerProfile", 72, 1_400, "customerProfile");
            g.add(Some(attrs), None, "Instance", "java/util/ArrayList", 24, 1_300, "orderHistory");
        });

        // 4. The application's class loader and the classes it defined.
        let loader = g.add(None, None, "Instance", "org/eclipse/osgi/internal/loader/EquinoxClassLoader", 112, 25_165_824, "");
        let classes = g.add(Some(loader), None, "Instance", "java/util/Vector", 32, 25_165_000, "classes");
        let data = g.add(Some(classes), None, "Array", "java/lang/Object[]", 32_784, 25_164_900, "elementData");
        for (i, c) in ["com.acme.orders.api.OrderResource", "com.acme.catalog.search.CatalogSearch", "com.acme.billing.invoice.InvoiceService", "com.acme.customer.profile.ProfileFilter"].iter().enumerate() {
            let k = g.add(Some(data), None, "Class", &c.replace('.', "/"), 160, 6_291_000 - i as u64 * 1_000_000, &format!("[{i}]"));
            g.add(Some(k), None, "Array", "java/lang/Object[]", 1_040, 6_000_000 - i as u64 * 1_000_000, "statics");
        }

        // 5. The executor thread that was inserting when memory ran out.
        let t = g.add(None, Some(0xf31a_0000 + 14 * 0x140), "Instance", "java/lang/Thread", 160, 6_815_744, "");
        g.string(t, "name", "Default Executor-thread-14");
        g.value(t, "priority", "int", "5");
        g.value(t, "daemon", "boolean", "true");
        let local = g.add(Some(t), None, "Instance", "java/lang/ThreadLocal$ThreadLocalMap", 24, 6_815_000, "threadLocals");
        let batch = g.add(Some(local), None, "Instance", "com/acme/orders/persistence/OrderBatch", 40, 6_814_000, "[3]");
        g.add(Some(batch), None, "Instance", "java/util/ArrayList", 24, 6_813_000, "pending");

        // 6. A class whose statics hold trace state.
        let tc = g.add(None, None, "Class", "com/ibm/ejs/ras/TraceComponent", 192, 3_145_728, "");
        g.add(Some(tc), None, "Instance", "java/util/concurrent/ConcurrentHashMap", 64, 3_145_000, "traceComponents");
        g
    })
}

/// Root first: the GC root that reaches `id`, then each object down to it.
fn root_path(g: &Graph, id: u64) -> Vec<ObjectRow> {
    let mut chain = Vec::new();
    let mut at = Some(id);
    while let Some(i) = at {
        let Some(n) = g.nodes.get(&i) else { break };
        chain.push(n.row.clone());
        at = n.parent;
    }
    if let Some(top) = chain.last() {
        let root = if top.class_name == "java.lang.Thread" {
            ObjectRow { id: top.id, node_type: "Root".into(), class_name: "Thread Default Executor-thread-14".into(), via: Some("thread object".into()), ..Default::default() }
        } else if top.node_type == "Class" {
            ObjectRow { id: top.id, node_type: "Root".into(), class_name: "System class".into(), via: Some("permanent class".into()), ..Default::default() }
        } else {
            ObjectRow { id: 0xf000_0f40, node_type: "Root".into(), class_name: "JNI global".into(), via: Some("JNI global reference".into()), ..Default::default() }
        };
        chain.push(root);
    }
    chain.reverse();
    chain
}

fn children(g: &Graph, of: Option<u64>) -> Vec<ObjectRow> {
    let ids: &[u64] = match of {
        None => &g.top,
        Some(id) => g.nodes.get(&id).map(|n| n.children.as_slice()).unwrap_or(&[]),
    };
    let mut rows: Vec<ObjectRow> = ids.iter().filter_map(|i| g.nodes.get(i)).map(|n| n.row.clone()).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.retained));
    rows
}

/// A very small reading of HeapQL: enough to show tables, paging and errors.
fn heapql(text: &str, page: u64, page_size: u64) -> Answer {
    let t = text.trim();
    let upper = t.to_ascii_uppercase();
    if !upper.starts_with("SELECT") && !t.starts_with(':') {
        let first = t.split_whitespace().next().unwrap_or("");
        return Answer::Error(format!("Parse error: Expected SELECT or ':' command, got Ident(\"{first}\")"));
    }
    let table = upper.split("FROM").nth(1).and_then(|r| r.split_whitespace().next()).unwrap_or("").to_ascii_lowercase();
    let limit = upper.split("LIMIT").nth(1).and_then(|r| r.trim().split_whitespace().next()).and_then(|n| n.parse::<usize>().ok());
    let like = t.split("LIKE '").nth(1).and_then(|r| r.split('\'').next()).map(|p| p.trim_matches('%').to_lowercase());
    let (columns, mut rows): (Vec<&str>, Vec<Vec<String>>) = match table.as_str() {
        "class_histogram" => {
            let report = report_for(&RunRequest {
                instance: tenure_core::instance::InstanceId(0),
                revision: 0,
                inputs: tenure_core::RunInputs { heap: "demo.phd".into(), heap_kind: tenure_core::DumpKind::Phd, javacore: None, snap: None, core: None },
                options: Default::default(),
            });
            (
                vec!["class_name", "instance_count", "shallow_size", "retained_size"],
                report.histogram.iter().map(|c| vec![c.class_name.clone(), c.instances.to_string(), c.shallow.to_string(), c.retained.unwrap_or(0).to_string()]).collect(),
            )
        }
        "instances" | "dominator_tree" if upper.contains("GROUP BY") => (
            vec!["node_type", "objects", "retained"],
            vec![vec!["Instance".into(), "1001666".into(), "498112400".into()], vec!["Array".into(), "332395".into(), "478190080".into()], vec!["Class".into(), "21412".into(), "33554432".into()]],
        ),
        "instances" | "dominator_tree" => {
            let mut all: Vec<&Node> = graph().nodes.values().collect();
            all.sort_by_key(|n| (std::cmp::Reverse(n.row.retained), n.row.id));
            (
                vec!["object_id", "node_type", "class_name", "shallow_size", "retained_size"],
                all.iter().map(|n| vec![n.row.id.to_string(), n.row.node_type.clone(), n.row.class_name.clone(), n.row.shallow.to_string(), n.row.retained.to_string()]).collect(),
            )
        }
        "leak_suspects" => {
            let report = report_for(&RunRequest {
                instance: tenure_core::instance::InstanceId(0),
                revision: 0,
                inputs: tenure_core::RunInputs { heap: "demo.phd".into(), heap_kind: tenure_core::DumpKind::Phd, javacore: None, snap: None, core: None },
                options: Default::default(),
            });
            (
                vec!["class_name", "retained_size", "retained_percentage", "description"],
                report.suspects.iter().map(|s| vec![s.class_name.clone(), s.retained.to_string(), format!("{:.1}", s.retained_percent), s.description.clone()]).collect(),
            )
        }
        "" => return Answer::Error("Parse error: Expected FROM after the column list".into()),
        other => return Answer::Error(format!("Unknown table: {other}")),
    };
    if let (Some(p), Some(c)) = (like, columns.iter().position(|c| *c == "class_name")) {
        rows.retain(|r| r[c].to_lowercase().contains(&p));
    }
    // The column list, when it names columns, picks them in order.
    let list = upper[6..].split("FROM").next().unwrap_or("").trim().to_string();
    let (columns, rows) = if list == "*" || upper.contains("GROUP BY") {
        (columns.iter().map(|c| c.to_string()).collect::<Vec<_>>(), rows)
    } else {
        let wanted: Vec<String> = list.split(',').map(|c| c.trim().to_ascii_lowercase()).collect();
        let idx: Vec<usize> = wanted.iter().filter_map(|w| columns.iter().position(|c| c == w)).collect();
        if let Some(bad) = wanted.iter().find(|w| !columns.contains(&w.as_str())) {
            return Answer::Error(format!("Unknown column '{bad}' for table '{table}'"));
        }
        (idx.iter().map(|&i| columns[i].to_string()).collect(), rows.into_iter().map(|r| idx.iter().map(|&i| r[i].clone()).collect()).collect())
    };
    let mut rows: Vec<Vec<String>> = rows;
    if let Some(l) = limit {
        rows.truncate(l);
    }
    let total = rows.len() as u64;
    let size = page_size.max(1);
    let start = (page * size) as usize; // pages count from 0
    let rows = rows.into_iter().skip(start).take(size as usize).collect();
    Answer::Table(QueryTable { columns, rows, total_rows: total })
}

impl HeapModel for DemoModel {
    fn fill(&self, _report: &mut RunReport) {}

    fn answer(&self, query: &Query) -> Answer {
        let g = graph();
        // Something not in the drawn part of the graph still answers, plainly.
        let unknown = |id: u64| ObjectRow { id, node_type: "Instance".into(), class_name: "java.lang.Object".into(), shallow: 16, retained: 16, via: None, has_children: false };
        match query {
            Query::LargestDrop { object } => {
                let roots = object.as_ref().map_or(g.top.as_slice(), std::slice::from_ref);
                let found = hprof_analyzer::indexed::analysis::largest_drop_in(
                    roots,
                    |id| g.nodes.get(&id).map_or(&[], |n| n.children.as_slice()),
                    |id| g.nodes.get(&id).map_or(0, |n| n.row.retained),
                    Some,
                );
                Answer::RetainedDrop(found.map(|(id, largest_child_bytes, child_count)| RetainedDrop {
                    parent: g.nodes[&id].row.clone(), largest_child_bytes, child_count,
                }))
            }
            Query::Dominated { object } => Answer::Objects(children(g, *object)),
            Query::Referrers { object } => {
                let mut out = Vec::new();
                if let Some(parent) = g.nodes.get(object).and_then(|n| n.parent).and_then(|p| g.nodes.get(&p)) {
                    let via = parent.fields.iter().find(|f| f.reference == Some(*object)).map(|f| f.name.clone());
                    out.push(ObjectRow { via, ..parent.row.clone() });
                }
                if *object == PAGE_CACHE {
                    out.push(ObjectRow { id: 0xf28e_9a10, node_type: "Instance".into(), class_name: "org.apache.derby.impl.services.monitor.TopService".into(), shallow: 56, retained: 56, via: Some("pageCache".into()), has_children: false });
                }
                Answer::Objects(out)
            }
            Query::RootPath { object } => Answer::Objects(root_path(g, *object)),
            Query::Inspect { object } => {
                let detail = match g.nodes.get(object) {
                    Some(n) => ObjectDetail { row: n.row.clone(), fields: n.fields.clone(), core_fields_read: Some(true), array_source: n.row.class_name.ends_with("[]").then(|| "Contents read from the system core.".to_string()), text: n.text.clone() },
                    None => ObjectDetail { row: unknown(*object), fields: vec![], core_fields_read: Some(false), array_source: None, text: None },
                };
                Answer::Detail(Box::new(detail))
            }
            Query::Instances { class_name, limit } => {
                // Either spelling of the name is accepted, as the real engine does.
                let class_name = &class_name.replace('/', ".");
                let mut found: Vec<ObjectRow> = g.nodes.values().filter(|n| n.row.class_name == *class_name).map(|n| n.row.clone()).collect();
                found.sort_by_key(|r| (std::cmp::Reverse(r.retained), r.id));
                if found.len() < 12 {
                    // Fill out with plausible siblings so every class has something to show.
                    let class = CLASSES.iter().find(|c| c.0.replace('/', ".") == *class_name).map(|c| (c.2.max(16), c.3)).unwrap_or((64, 640));
                    let instances = CLASSES.iter().find(|c| c.0.replace('/', ".") == *class_name).map(|c| c.1).unwrap_or(40);
                    let each_shallow = (class.0 / instances.max(1)).max(16);
                    let each_retained = (class.1 / instances.max(1)).max(each_shallow);
                    for i in 0..(12 - found.len() as u64).min(instances) {
                        let id = 0xf500_0000 + (mix(i ^ class_name.len() as u64) % 0x0100_0000) / 8 * 8;
                        found.push(ObjectRow { id, node_type: "Instance".into(), class_name: class_name.clone(), shallow: each_shallow, retained: each_retained * (12 - i) / 6, via: None, has_children: false });
                    }
                }
                found.truncate(*limit);
                Answer::Objects(found)
            }
            Query::HeapQl { text, page, page_size } => heapql(text, *page, *page_size),
            #[allow(unreachable_patterns)]
            _ => Answer::Error("The demo model does not answer this question.".into()),
        }
    }
}
