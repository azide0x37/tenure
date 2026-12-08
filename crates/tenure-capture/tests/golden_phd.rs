//! The fidelity gate: PHD → HPROF must equal the workbench's own exports byte for byte.
//!
//! Goldens are `work/browser-test/web-*.hprof`, written by `work/browser-test/check.cjs` with
//! each PHD loaded alone and exported with the default root choice (synthetic anchors). The
//! header timestamp was the PHD's last-modified time; it is read back from the golden here.
//! A clean checkout includes the heap-only goldens. The Node.js comparison uses the external workbench.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tenure_capture::catalog::{
    catalog, Catalog, ClassInfo, CoreClass, FieldDecl, FieldPlan, IdSet, PlanPart, StaticValue,
};
use tenure_capture::convert::Silent;
use tenure_capture::hprof::{
    field_width, write_hprof, ArrayCheck, Companions, CoreSource, InstanceValues, JniRoot, JoinedThread, Recovery,
    StackFrame, VmThread, WriteRequest,
};
use tenure_capture::phd::{Phd, Record, RecordKind, WIDTH};
use tenure_capture::validate::{validate_hprof, Expected};
use tenure_capture::{convert, CaptureError, ConvertRequest, Input};
use tenure_core::{DumpKind, RootMode, RunInputs};

#[path = "../../../test-support/golden.rs"]
mod golden;
use golden::required;

fn inputs(heap: &Path) -> RunInputs {
    RunInputs { heap: heap.to_path_buf(), heap_kind: DumpKind::Phd, javacore: None, snap: None, core: None }
}

/// The 8-byte header timestamp after `JAVA PROFILE 1.0.2\0` and the identifier width.
fn golden_timestamp(golden: &[u8]) -> i64 {
    i64::from_be_bytes(golden[23..31].try_into().unwrap())
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y).or_else(|| (a.len() != b.len()).then(|| a.len().min(b.len())))
}

fn check_golden(phd: &str, golden: &str, roots: RootMode) {
    let (phd, golden) = (required(phd), required(golden));
    let expected = fs::read(&golden).unwrap();
    let out = tempfile::tempdir().unwrap();
    let inputs = inputs(&phd);
    let request =
        ConvertRequest { inputs: &inputs, roots, out_dir: out.path(), timestamp_ms: Some(golden_timestamp(&expected)) };
    let started = Instant::now();
    let conversion = convert(&request, &mut Silent).unwrap();
    let elapsed = started.elapsed();
    let actual = fs::read(&conversion.hprof).unwrap();
    if let Some(at) = first_difference(&actual, &expected) {
        panic!(
            "{} differs from {} at byte {at} (lengths {} and {})",
            conversion.hprof.display(),
            golden.display(),
            actual.len(),
            expected.len()
        );
    }
    assert_eq!(conversion.validation.bytes, expected.len() as u64);
    assert_eq!(conversion.validation.missing_roots, 0);
    assert_eq!(conversion.validation.instances, conversion.source.instances);
    assert_eq!(conversion.roots.synthetic_anchors, conversion.source.anchors);
    assert!(conversion.evidence.is_empty());
    // Linux preserves sparse extents through the validator's read-only mapping.
    #[cfg(target_os = "linux")]
    if conversion.source.placeholder_bytes >= 1 << 20 {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(&conversion.hprof).unwrap();
        let stored = meta.blocks() * 512;
        eprintln!("{}: {} bytes long, {stored} bytes stored", conversion.source.name, meta.len());
        assert!(stored + (1 << 20) < meta.len(), "{stored} of {} bytes stored", meta.len());
    }
    // Nothing else is left behind: no temporary file, no fallback CSV.
    let names: Vec<_> = fs::read_dir(out.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    eprintln!(
        "{}: {} records, {} bytes, identical to the workbench export, {:.1} ms",
        conversion.source.name,
        conversion.source.records,
        actual.len(),
        elapsed.as_secs_f64() * 1e3
    );
}

#[test]
fn legacy_matches_workbench() {
    check_golden("legacy.phd", "browser-test/web-legacy.hprof", RootMode::SyntheticAnchors);
}

#[test]
fn openj9_sample_matches_workbench() {
    check_golden("openj9-sample.phd", "browser-test/web-openj9-sample.hprof", RootMode::SyntheticAnchors);
}

#[test]
fn large_v5_matches_workbench() {
    check_golden("large-v5.phd", "browser-test/web-large-v5.hprof", RootMode::SyntheticAnchors);
}

/// On APFS, a read-only mmap can allocate the holes. Inspect the writer's file before validation maps it.
#[cfg(unix)]
#[test]
fn large_v5_writer_leaves_primitive_payload_sparse() {
    use std::os::unix::fs::MetadataExt;
    let phd = Phd::open(Input::open(&required("large-v5.phd")).unwrap()).unwrap();
    let cat = catalog(&phd, &IdSet::default(), &mut |_| Ok(())).unwrap();
    let file = tempfile::tempfile().unwrap();
    let req = WriteRequest {
        phd: &phd,
        catalog: &cat,
        companions: Companions::default(),
        timestamp_ms: 0,
        recovered_only: false,
        fallback_csv: None,
    };
    write_hprof(&req, file.try_clone().unwrap(), &mut |_| Ok(())).unwrap();
    let meta = file.metadata().unwrap();
    let stored = meta.blocks() * 512;
    assert!(stored + (1 << 20) < meta.len(), "{stored} of {} bytes stored", meta.len());
}

/// With nothing recovered, "recovered roots only" falls back to anchors, as in the workbench.
#[test]
fn recovered_only_without_roots_keeps_anchors() {
    check_golden_with_card("openj9-sample.phd", "browser-test/web-openj9-sample.hprof");
}

fn check_golden_with_card(phd: &str, golden: &str) {
    let (phd, golden) = (required(phd), required(golden));
    let expected = fs::read(&golden).unwrap();
    let out = tempfile::tempdir().unwrap();
    let inputs = inputs(&phd);
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::RecoveredOnly,
        out_dir: out.path(),
        timestamp_ms: Some(golden_timestamp(&expected)),
    };
    let conversion = convert(&request, &mut Silent).unwrap();
    assert_eq!(fs::read(&conversion.hprof).unwrap(), expected);
    assert_eq!(conversion.roots.mode, RootMode::SyntheticAnchors);
    assert_eq!(conversion.evidence.len(), 1);
}

#[test]
fn missing_companions_warn_and_preserve_the_phd_export() {
    let (phd, golden) = (required("legacy.phd"), required("browser-test/web-legacy.hprof"));
    let expected = fs::read(&golden).unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut inputs = inputs(&phd);
    let javacore_name = "javacore.20200804.025944.3576.0004.txt";
    let core_name = "core.20200804.025942.3576.0001.dmp";
    let missing = |name: &str| tenure_core::run::Companion { path: out.path().join(name), stated: false, tolerance_secs: 0 };
    inputs.javacore = Some(missing(javacore_name));
    inputs.core = Some(missing(core_name));
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::SyntheticAnchors,
        out_dir: out.path(),
        timestamp_ms: Some(golden_timestamp(&expected)),
    };
    let conversion = convert(&request, &mut Silent).unwrap();
    assert_eq!(fs::read(&conversion.hprof).unwrap(), expected);
    let titles: Vec<_> = conversion.evidence.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, [javacore_name, core_name]);
    assert!(conversion
        .evidence
        .iter()
        .all(|c| c.tone == tenure_core::report::Tone::Warning && !c.detail.is_empty()));
}

/// Catalogue counts the workbench logged for the same fixture (`check.cjs`, `final-browser.log`).
#[test]
fn openj9_sample_catalogue() {
    let phd = required("openj9-sample.phd");
    let phd = Phd::open(Input::open(&phd).unwrap()).unwrap();
    assert_eq!((phd.version, phd.width, phd.j9), (6, 8, true));
    let cat = catalog(&phd, &IdSet::default(), &mut |_| Ok(())).unwrap();
    assert_eq!(cat.stats.records, 11827);
    let rows = cat.histogram();
    assert!(rows.windows(2).all(|w| w[0].count >= w[1].count));
    assert_eq!(
        rows.iter().map(|r| r.count).sum::<u64>(),
        cat.stats.instances + cat.stats.object_arrays + cat.stats.primitive_arrays
    );
}

/// The reader reports the offset where a truncated PHD ran out.
#[test]
fn truncated_phd_reports_offset() {
    let source = fs::read(required("openj9-sample.phd")).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let phd = scratch.path().join("truncated.phd");
    fs::write(&phd, &source[..246]).unwrap();
    let out = tempfile::tempdir().unwrap();
    let inputs = inputs(&phd);
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::SyntheticAnchors,
        out_dir: out.path(),
        timestamp_ms: Some(0),
    };
    match convert(&request, &mut Silent) {
        Err(CaptureError::Truncated { offset }) => {
            // Records start after the 0x56-byte header; the next tag would be at end of file.
            assert!(offset > 0x56 && offset <= 246, "offset {offset}");
            let message = CaptureError::Truncated { offset }.to_string();
            assert!(message.contains(&offset.to_string()));
        }
        other => panic!("expected a truncation error, got {other:?}"),
    }
    // The partial HPROF is never left behind.
    assert_eq!(fs::read_dir(out.path()).map(|d| d.count()).unwrap_or(0), 0);
}

#[test]
fn cancellation_removes_partial_output() {
    let phd = required("large-v5.phd");
    struct Stop(u32);
    impl tenure_capture::Observer for Stop {
        fn progress(&mut self, p: tenure_core::Progress) {
            if p.stage == tenure_core::Stage::Write {
                self.0 += 1;
            }
        }
        fn cancelled(&self) -> bool {
            self.0 > 0
        }
    }
    let out = tempfile::tempdir().unwrap();
    let inputs = inputs(&phd);
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::SyntheticAnchors,
        out_dir: out.path(),
        timestamp_ms: Some(0),
    };
    let result = convert(&request, &mut Stop(0));
    assert!(matches!(result, Err(CaptureError::Cancelled)), "{result:?}");
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
}

#[test]
fn not_a_phd() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.phd");
    fs::write(&path, b"hello, this is not a heap dump").unwrap();
    let inputs = inputs(&path);
    let out = dir.path().join("out");
    let request =
        ConvertRequest { inputs: &inputs, roots: RootMode::SyntheticAnchors, out_dir: &out, timestamp_ms: Some(0) };
    let error = convert(&request, &mut Silent).unwrap_err().to_string();
    assert!(error.contains("Detected"), "{error}");
}

// ---------------------------------------------------------------------------------------------
// The validator: every golden passes; hand-built files hit each rejection.

#[test]
fn validator_accepts_goldens() {
    for name in ["web-legacy", "web-openj9-sample", "web-large-v5"] {
        let path = required(&format!("browser-test/{name}.hprof"));
        let v = validate_hprof(&Input::open(&path).unwrap(), None, &mut |_| Ok(())).unwrap();
        assert_eq!(v.missing_roots, 0, "{name}");
        assert_eq!(v.version, "JAVA PROFILE 1.0.2");
    }
}

#[test]
fn validator_rejects_short_fixture() {
    let golden = Input::open(&required("browser-test/web-legacy.hprof")).unwrap();
    let short = golden.slice("short.hprof", 0, golden.len() - 20).unwrap();
    let error = validate_hprof(&short, None, &mut |_| Ok(())).unwrap_err().to_string();
    assert!(error.contains("HPROF record offset"), "{error}");
}

/// A tiny HPROF builder with 4-byte identifiers.
struct H(Vec<u8>);

impl H {
    fn new() -> H {
        let mut v = b"JAVA PROFILE 1.0.2\0".to_vec();
        v.extend_from_slice(&4u32.to_be_bytes());
        v.extend_from_slice(&0u64.to_be_bytes());
        H(v)
    }
    fn record(mut self, tag: u8, body: &[u8]) -> H {
        self.0.push(tag);
        self.0.extend_from_slice(&0u32.to_be_bytes());
        self.0.extend_from_slice(&(body.len() as u32).to_be_bytes());
        self.0.extend_from_slice(body);
        self
    }
    fn load(self, class: u32) -> H {
        let body = [&1u32.to_be_bytes()[..], &class.to_be_bytes(), &0u32.to_be_bytes(), &0u32.to_be_bytes()].concat();
        self.record(2, &body)
    }
    fn segment(self, body: &[u8]) -> H {
        self.record(0x1c, body).record(0x2c, &[])
    }
    fn check(&self, expected: Option<&Expected>) -> String {
        let input = Input::from_vec("t.hprof", self.0.clone(), 0);
        match validate_hprof(&input, expected, &mut |_| Ok(())) {
            Ok(v) => format!("ok {v:?}"),
            Err(e) => e.to_string(),
        }
    }
}

fn u4(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

/// CLASS_DUMP with no statics and `fields` instance fields of the given types.
fn class_dump(id: u32, parent: u32, fields: &[u8]) -> Vec<u8> {
    let mut b = vec![0x20];
    b.extend(u4(id));
    b.extend(u4(0));
    b.extend(u4(parent));
    for _ in 0..5 {
        b.extend(u4(0));
    }
    b.extend(u4(0)); // instance size
    b.extend([0, 0, 0, 0]); // constant pool, statics
    b.extend((fields.len() as u16).to_be_bytes());
    for (i, &t) in fields.iter().enumerate() {
        b.extend(u4(100 + i as u32));
        b.push(t);
    }
    b
}

fn instance(id: u32, class: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![0x21];
    b.extend(u4(id));
    b.extend(u4(0));
    b.extend(u4(class));
    b.extend(u4(body.len() as u32));
    b.extend_from_slice(body);
    b
}

fn root(id: u32) -> Vec<u8> {
    let mut b = vec![0xff];
    b.extend(u4(id));
    b
}

#[test]
fn validator_accepts_a_minimal_file() {
    let body = [class_dump(0x100, 0, &[10]), instance(0x200, 0x100, &[0, 0, 0, 7]), root(0x200)].concat();
    let ok = H::new().load(0x100).segment(&body);
    let expected = Expected { classes: 1, instances: 1, object_arrays: 0, primitive_arrays: 0, roots: 1 };
    assert!(ok.check(Some(&expected)).starts_with("ok"), "{}", ok.check(Some(&expected)));
}

#[test]
fn validator_rejections() {
    let class = class_dump(0x100, 0, &[10]);
    let good = |extra: &[u8]| [class.clone(), extra.to_vec()].concat();
    let expected = Expected { classes: 1, instances: 1, object_arrays: 0, primitive_arrays: 0, roots: 1 };
    let cases: Vec<(H, Option<Expected>, &str)> = vec![
        (H(b"JAVA PROFILE 9.9\0".to_vec()), None, "no supported binary HPROF header"),
        (
            {
                let mut h = H::new();
                h.0[19..23].copy_from_slice(&3u32.to_be_bytes());
                h
            },
            None,
            "Invalid HPROF identifier width 3",
        ),
        (H::new().record(1, &[1, 2]), None, "Short UTF-8 record"),
        (H::new().record(2, &[0; 4]), None, "Invalid LOAD_CLASS size"),
        (H::new().record(0x2c, &[0]).record(0x1c, &[]), None, "Nonempty HEAP_DUMP_END"),
        (H::new().record(1, &[0; 8]), None, "Missing complete heap dump"),
        (H::new().record(0x1c, &good(&[])), None, "Missing complete heap dump"),
        (
            {
                let mut h = H::new().record(1, &[0; 8]);
                h.0.truncate(h.0.len() - 2);
                h
            },
            None,
            "Truncated top-level record",
        ),
        (H::new().load(0x100).segment(&good(&class)), None, "Zero or duplicate object ID 0x100"),
        (
            H::new()
                .load(0x100)
                .segment(&good(&[instance(0x200, 0x100, &[0; 4]), instance(0x200, 0x100, &[0; 4])].concat())),
            None,
            "Zero or duplicate object ID 0x200",
        ),
        (H::new().load(0x100).segment(&good(&[0x42, 0, 0, 0, 1])), None, "Unsupported heap subrecord 0x42"),
        (H::new().load(0x100).segment(&class_dump(0x100, 0, &[3])), None, "Invalid HPROF field type 3"),
        (
            H::new()
                .load(0x100)
                .segment(&good(&[instance(0x200, 0x100, &[0; 4]), instance(0x204, 0x100, &[0; 8])].concat())),
            None,
            "Inconsistent instance body sizes for class 0x100",
        ),
        (H::new().load(0x100).segment(&good(&instance(0x200, 0x100, &[0; 8]))), None, "Instance body disagrees"),
        (
            H::new().load(0x100).segment(&class_dump(0x100, 0x300, &[])),
            None,
            "Missing superclass or instance class 0x300",
        ),
        (
            H::new()
                .load(0x100)
                .load(0x104)
                .segment(&[class_dump(0x100, 0x104, &[]), class_dump(0x104, 0x100, &[])].concat()),
            None,
            "Cyclic superclass chain",
        ),
        (
            H::new().load(0x100).segment(&good(&[0x23, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 3])),
            None,
            "Invalid primitive array type 3",
        ),
        (
            H::new().load(0x100).segment(&good(&[0x22, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x9, 0])),
            None,
            "Missing HPROF class definition or load record 0x900",
        ),
        (H::new().segment(&good(&[])), Some(expected), "Missing LOAD_CLASS for 0x100"),
        (
            H::new().load(0x100).load(0x500).segment(&good(&[])),
            Some(expected),
            "Missing HPROF class definition or load record 0x500",
        ),
        (H::new().load(0x100).segment(&good(&root(0x100))), Some(expected), "count mismatch for instances"),
        (
            H::new().load(0x100).segment(&good(&instance(0x200, 0x100, &[0; 4]))),
            Some(expected),
            "Exported class or root count mismatch",
        ),
        (
            H::new().load(0x100).segment(&good(&[instance(0x200, 0x100, &[0; 4]), root(0x999)].concat())),
            Some(expected),
            "Root IDs are absent",
        ),
        (
            {
                // A segment whose last subrecord runs past the segment's declared length.
                let body = good(&[]);
                let mut h = H::new().load(0x100).record(0x1c, &body[..body.len() - 3]);
                h.0.extend_from_slice(&body[body.len() - 3..]);
                h.record(0x2c, &[])
            },
            None,
            "extends past its segment",
        ),
        (
            {
                let mut h = H::new().load(0x100).segment(&good(&[]));
                h.0.truncate(h.0.len() - 9);
                h.0.extend_from_slice(&[0x2c, 0, 0, 0, 0, 0, 0, 0]);
                h
            },
            None,
            "Truncated input at file offset",
        ),
    ];
    for (h, expected, want) in cases {
        let got = h.check(expected.as_ref());
        assert!(got.contains(want), "wanted {want:?}, got {got:?}");
    }
}

/// Release-mode timing on the largest fixture: `cargo test --release -p tenure-capture --test
/// golden_phd time_large_v5 -- --ignored --exact --nocapture`.
#[test]
#[ignore = "benchmark: 20 conversions"]
fn time_large_v5() {
    let (phd, golden) = (required("large-v5.phd"), required("browser-test/web-large-v5.hprof"));
    let expected = fs::read(&golden).unwrap();
    let inputs = inputs(&phd);
    let mut best = f64::MAX;
    for _ in 0..20 {
        let out = tempfile::tempdir().unwrap();
        let request = ConvertRequest {
            inputs: &inputs,
            roots: RootMode::SyntheticAnchors,
            out_dir: out.path(),
            timestamp_ms: Some(golden_timestamp(&expected)),
        };
        let started = Instant::now();
        let c = convert(&request, &mut Silent).unwrap();
        best = best.min(started.elapsed().as_secs_f64());
        assert_eq!(fs::read(&c.hprof).unwrap(), expected);
    }
    eprintln!("large-v5.phd → HPROF, read, write and check: best of 20 {:.2} ms", best * 1e3);
}

// ---------------------------------------------------------------------------------------------
// The companion half of the writer's contract, checked against the workbench's own writer.
//
// No golden exercises thread roots, frames, VM threads, JNI globals, permanent classes, loader
// links, core statics, named-field plans, core array payloads or the fallback CSV, because
// those need joins built elsewhere. Here the same fixed synthetic companion data is fed to the
// JS `writeHprof` (under Node) and to `write_hprof`, and both outputs must be identical.

const DRIVER: &str = r#"// Run the workbench writer on a PHD with fixed, synthetic companion data.
const fs=require("node:fs"),path=require("node:path"),vm=require("node:vm");
const [src,phdPath,outDir]=process.argv.slice(2);
class FileReaderSync{readAsArrayBuffer(b){return b.buf.buffer.slice(b.buf.byteOffset,b.buf.byteOffset+b.buf.byteLength);}}
const bytes=fs.readFileSync(phdPath);
const file={name:path.basename(phdPath),size:bytes.length,lastModified:0,slice:(a,b)=>({buf:bytes.subarray(a,b)})};
const ctx=vm.createContext({FileReaderSync,TextDecoder,TextEncoder,Blob,console,BigInt,Map,Set,Uint8Array,DataView,Math,Number,Array,Object,Error,Boolean,String,JSON,Promise});
const code=["phd.js","core-fields.js","ddr.js","validate.js","hprof.js"].map(f=>fs.readFileSync(path.join(src,f),"utf8")).join("\n");
vm.runInContext(code+"\nfunction updates(){return ()=>{};}\nthis.api={Phd,catalog,writeHprof,validateHprof,fieldWidth,WIDTH};",ctx);
const {Phd,catalog,writeHprof,validateHprof,fieldWidth,WIDTH}=ctx.api;
vm.runInContext(`recoveredInstance=function(r,t,source){
  if((r.id>>3n)&1n)return null;
  const left=Array.from({length:r.refs.count},(_,i)=>r.refs.get(i));
  const values=t.fieldPlan.all.map(f=>f.type===2?(left.length?left.shift():0n):(r.id&0xffffn));
  return {values,left};
};`,ctx);
(async()=>{
  const phd=new Phd(file), cat=catalog(phd,new Set(),()=>{});
  const ex=[...cat.examples], types=[...cat.types.values()];
  const joined=[{id:ex[0][1],serial:1,name:"worker-1",frames:[{method:"run",file:"Worker.java",classSerial:3,line:42},{method:"waitImpl",file:"",classSerial:5,line:-3}]},
    {id:ex[1][1],serial:2,name:"main",frames:[]}];
  const vmThreads=[{id:ex[2][1],serial:3}], jni=[{id:ex[3][1],slot:0x7f0000001000n}];
  types[0].sticky=true; types[7].sticky=true; types[10].loader=ex[4][1];
  const s=types.find(t=>t.refs.length>=2 && !t.anchor);
  s.coreStatics=[{name:"count",type:10,value:7n},{name:"flag",type:4,value:1n},{name:"big",type:11,value:0x1122334455667788n},
    {name:"ref",type:2,value:s.refs[0]},{name:"ch",type:5,value:0x41n},{name:"d",type:7,value:0x400921fb54442d18n}];
  s.remainingRefs=s.refs.slice(1);
  cat.byName.get("java/lang/String")[0].coreLocal=[{name:"size",type:10},{name:"next",type:2}];
  cat.byName.get("java/lang/Object")[0].coreLocal=[{name:"lock",type:9}];
  function plan(t){
    if(t.fieldPlan!==undefined)return t.fieldPlan;
    const parent=t.parent?plan(cat.typeOf(t.parent)):null,local=t.coreLocal||[];
    if(!local.length && !parent)return t.fieldPlan=null;
    const marker=Boolean(local.length && !parent);
    const parts=[{fields:local,slots:t.slots-t.inherited,marker},...(parent?.parts||[])];
    const all=[...local,...(parent?.all||[])];
    const extra=local.reduce((n,f)=>n+fieldWidth(f.type,cat.width),marker?1:0)+(parent?.extra||0);
    t.fieldMark=marker; return t.fieldPlan={parts,all,extra};
  }
  for(const t of types)plan(t);
  const core={le:true,read:(a,n)=>Uint8Array.from({length:n},(_,i)=>Number(((a+BigInt(i))*31n+7n)&0xffn))};
  const check=r=>{
    if(!r.length)return {empty:true};
    if(Number(r.id>>4n)%3===0)return {reason:"class mirror mismatch"};
    const element=r.k==="P"?WIDTH[r.type]:8; return {off:r.id+16n,element,payload:r.length*element};
  };
  const recovery={check,core,shift:3n,vmThreads,jni,fields:{instanceFields:2}};
  const realRoots=joined.length+vmThreads.length+jni.length+2;
  for(const ro of [false,true]) {
    const res=await writeHprof(phd,cat,joined,recovery,null,1234567890123,()=>{},ro);
    const buf=Buffer.from(await res.blob.arrayBuffer()), name=ro?"recovered":"anchors";
    fs.writeFileSync(path.join(outDir,name+".hprof"),buf);
    if(res.csv)fs.writeFileSync(path.join(outDir,name+".csv"),Buffer.from(await res.csv.arrayBuffer()));
    const hfile={name:"x",size:buf.length,slice:(a,b)=>({buf:buf.subarray(a,b)})};
    const v=validateHprof(hfile,{...cat.stats,classes:cat.types.size-(ro?cat.stats.anchors:0),roots:realRoots+(ro?0:cat.stats.anchors)});
    console.log(name,JSON.stringify({coverage:res.coverage,stats:v.stats,bytes:res.bytes}));
  }
})().catch(e=>{console.error(e);process.exit(1);});
"#;

/// A pretend core: deterministic bytes everywhere, a third of the arrays "mismatched", and
/// named values readable on every other object.
struct FakeCore;

impl CoreSource for FakeCore {
    fn check(&self, _phd: &Phd, r: &Record) -> ArrayCheck {
        if r.length == 0 {
            return ArrayCheck::Empty;
        }
        if (r.id >> 4).is_multiple_of(3) {
            return ArrayCheck::Fallback("class mirror mismatch");
        }
        let element = if r.kind == RecordKind::PrimitiveArray { WIDTH[r.type_id as usize] } else { 8 };
        ArrayCheck::Core { off: r.id + 16, element: element as u8, payload: r.length as u64 * element }
    }
    fn read(&self, address: u64, buf: &mut [u8]) -> bool {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((address.wrapping_add(i as u64)).wrapping_mul(31).wrapping_add(7) & 0xff) as u8;
        }
        true
    }
    fn little_endian(&self) -> bool {
        true
    }
    fn shift(&self) -> u32 {
        3
    }
    fn instance(&self, phd: &Phd, r: &Record, class: &ClassInfo, out: &mut InstanceValues) -> bool {
        if (r.id >> 3) & 1 == 1 {
            return false;
        }
        let plan = class.core.as_ref().and_then(|c| c.plan.as_ref()).expect("called with a plan");
        out.left.clear();
        out.left.extend((0..r.refs.count()).map(|i| phd.reference(&r.refs, i)));
        out.values.clear();
        for &t in plan.parts.iter().flat_map(|p| &p.field_types) {
            let v = if t == 2 {
                if out.left.is_empty() {
                    0
                } else {
                    out.left.remove(0)
                }
            } else {
                r.id & 0xffff
            };
            out.values.push(v);
        }
        true
    }
}

/// `plan()` from `core-fields.js`.
fn plan(cat: &mut Catalog, i: usize, done: &mut Vec<bool>) -> Option<FieldPlan> {
    if done[i] {
        return cat.types[i].core.as_ref().and_then(|c| c.plan.clone());
    }
    let t = &cat.types[i];
    let parent = if t.parent != 0 {
        let p = cat.types.iter().position(|c| c.id == t.parent).unwrap();
        plan(cat, p, done)
    } else {
        None
    };
    let t = &cat.types[i];
    let local: Vec<FieldDecl> = t.core.as_ref().map(|c| c.local.clone()).unwrap_or_default();
    done[i] = true;
    if local.is_empty() && parent.is_none() {
        return None;
    }
    let marker = !local.is_empty() && parent.is_none();
    let mut parts = vec![PlanPart {
        field_types: local.iter().map(|f| f.hprof_type).collect(),
        slots: t.slots - t.inherited,
        marker,
    }];
    let mut extra = local.iter().map(|f| field_width(f.hprof_type, cat.width)).sum::<u64>() + marker as u64;
    if let Some(p) = &parent {
        parts.extend(p.parts.iter().cloned());
        extra += p.extra;
    }
    let result = FieldPlan { parts, extra };
    let core = cat.types[i].core.get_or_insert_with(Default::default);
    core.field_mark = marker;
    core.plan = Some(result.clone());
    Some(result)
}

#[test]
#[ignore = "requires the external workbench JavaScript sources and Node.js"]
fn companion_contract_matches_workbench_writer() {
    let writer = required("browser-src/hprof.js");
    let src = writer.parent().unwrap();
    let phd_path = required("openj9-sample.phd");
    let out = tempfile::tempdir().unwrap();
    let driver = out.path().join("drive.cjs");
    fs::write(&driver, DRIVER).unwrap();
    let node = std::process::Command::new("node")
        .arg(&driver).arg(src).arg(&phd_path).arg(out.path()).output()
        .expect("the workbench writer comparison requires Node.js");
    assert!(node.status.success(), "the workbench driver failed: {}", String::from_utf8_lossy(&node.stderr));
    eprintln!("{}", String::from_utf8_lossy(&node.stdout).trim());

    let phd = Phd::open(Input::open(&phd_path).unwrap()).unwrap();
    let mut cat = catalog(&phd, &IdSet::default(), &mut |_| Ok(())).unwrap();
    let ex: Vec<(u64, u64)> = cat.examples().collect();
    let threads = vec![
        JoinedThread {
            id: ex[0].1,
            serial: 1,
            name: "worker-1".into(),
            frames: vec![
                StackFrame { method: "run".into(), file: Some("Worker.java".into()), class_serial: 3, line: 42 },
                StackFrame { method: "waitImpl".into(), file: Some(String::new()), class_serial: 5, line: -3 },
            ],
        },
        JoinedThread { id: ex[1].1, serial: 2, name: "main".into(), frames: vec![] },
    ];
    cat.types[0].sticky = true;
    cat.types[7].sticky = true;
    cat.types[10].loader = ex[4].1;
    let s = cat.types.iter().position(|t| t.refs.len() >= 2 && !t.anchor).unwrap();
    let refs = cat.types[s].refs.clone();
    let value = |name: &str, hprof_type: u8, value: u64| StaticValue { name: name.into(), hprof_type, value };
    cat.types[s].core = Some(Box::new(CoreClass {
        statics: vec![
            value("count", 10, 7),
            value("flag", 4, 1),
            value("big", 11, 0x1122334455667788),
            value("ref", 2, refs[0]),
            value("ch", 5, 0x41),
            value("d", 7, 0x400921fb54442d18),
        ],
        remaining_refs: Some(refs[1..].to_vec()),
        ..Default::default()
    }));
    for (name, local) in
        [("java/lang/String", vec![("size", 10), ("next", 2)]), ("java/lang/Object", vec![("lock", 9)])]
    {
        let id = cat.by_name(name).next().unwrap().id;
        let class = cat.class_mut(id).unwrap();
        class.core.get_or_insert_with(Default::default).local =
            local.into_iter().map(|(n, t)| FieldDecl { name: n.into(), hprof_type: t }).collect();
    }
    let mut done = vec![false; cat.types.len()];
    for i in 0..cat.types.len() {
        plan(&mut cat, i, &mut done);
    }
    let core = FakeCore;
    let recovery = Recovery {
        source: &core,
        vm_threads: vec![VmThread { id: ex[2].1, serial: 3 }],
        jni: vec![JniRoot { id: ex[3].1, slot: 0x7f0000001000 }],
        instance_fields: 2,
    };
    let real_roots = 2 + 1 + 1 + 2;
    for (name, recovered_only) in [("anchors", false), ("recovered", true)] {
        let path = out.path().join(format!("{name}.rust.hprof"));
        let csv = out.path().join(format!("{name}.rust.csv"));
        let file = fs::File::create(&path).unwrap();
        let req = WriteRequest {
            phd: &phd,
            catalog: &cat,
            companions: Companions { threads: &threads, recovery: Some(&recovery) },
            timestamp_ms: 1234567890123,
            recovered_only,
            fallback_csv: Some(&csv),
        };
        let written = write_hprof(&req, file, &mut |_| Ok(())).unwrap();
        let ours = fs::read(&path).unwrap();
        let theirs = fs::read(out.path().join(format!("{name}.hprof"))).unwrap();
        if let Some(at) = first_difference(&ours, &theirs) {
            panic!("{name}: differs from the workbench at byte {at} (lengths {} and {})", ours.len(), theirs.len());
        }
        assert_eq!(fs::read(&csv).unwrap(), fs::read(out.path().join(format!("{name}.csv"))).unwrap(), "{name} CSV");
        let c = written.coverage.unwrap();
        assert!(c.named_objects > 0 && c.field_fallback > 0 && c.fallback > 0 && c.primitive > 0 && c.arrays > 0);
        let expected = tenure_capture::convert::expected_counts(&cat, real_roots, recovered_only);
        let v = validate_hprof(&Input::open(&path).unwrap(), Some(&expected), &mut |_| Ok(())).unwrap();
        assert_eq!(v.roots, expected.roots);
    }
}

/// Heap-only conversion of any PHD, for timing at scale: `TENURE_PHD=/path/to.phd cargo test
/// --release -p tenure-capture --test golden_phd time_any_phd -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark: requires TENURE_PHD"]
fn time_any_phd() {
    let phd = PathBuf::from(std::env::var_os("TENURE_PHD").expect("set TENURE_PHD for this benchmark"));
    // `TENURE_OUT` keeps the HPROF for comparison; otherwise it goes to a temporary folder.
    let temp = tempfile::tempdir().unwrap();
    let out = std::env::var_os("TENURE_OUT").map(PathBuf::from).unwrap_or_else(|| temp.path().to_path_buf());
    let inputs = inputs(&phd);
    let request =
        ConvertRequest { inputs: &inputs, roots: RootMode::SyntheticAnchors, out_dir: &out, timestamp_ms: Some(0) };
    let started = Instant::now();
    let c = convert(&request, &mut Silent).unwrap();
    let elapsed = started.elapsed().as_secs_f64();
    #[cfg(unix)]
    let stored = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&c.hprof).unwrap().blocks() * 512
    };
    #[cfg(not(unix))]
    let stored = 0;
    eprintln!(
        "{}: {} records, {} classes → {} byte HPROF ({stored} bytes stored), read + write + check in {elapsed:.2} s",
        c.source.name, c.source.records, c.source.classes, c.validation.bytes
    );
}
