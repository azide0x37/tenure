//! Differential test of the system core readers against the workbench's own `readCore`
//! (`companions.js`, `platforms.js`, `ddr.js`) run under Node.
//!
//! The goldens cover a 64-bit little-endian Linux ELF core (`web-ibm8.hprof`) and the
//! constructed big-endian AIX and z/OS cores (`revision-test/fixtures/*/check.hprof`). This test
//! builds the variants no golden reaches — 32-bit and big-endian ELF, `PN_XNUM`, overlapping and
//! truncated segments, `NT_PRSTATUS` notes, 32-bit AIX with loader entries, z/OS with several
//! address spaces, DR1 records and damaged inputs — and checks that both readers agree on the
//! outcome (error message, or format, width, byte order, segment count, truncation, PIDs) and
//! on what `locate` and `read` return at addresses around every segment edge.
//!
//! Skipped with a note when Node or `work/browser-src` is absent.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;
use std::process::Command;

use serde_json::{json, Value};
use tenure_capture::input::Input;
use tenure_capture::phd::Phd;
use tenure_capture::sniff::signature;
use tenure_capture::syscore::{read_core, CoreFile};

const DRIVER: &str = r#"
const fs=require("node:fs"),path=require("node:path"),vm=require("node:vm");
const [src,listPath,phdName]=process.argv.slice(2);
class FileReaderSync{readAsArrayBuffer(b){return b.buf.buffer.slice(b.buf.byteOffset,b.buf.byteOffset+b.buf.byteLength);}}
function fileFrom(p){const bytes=fs.readFileSync(p);return {name:path.basename(p),size:bytes.length,lastModified:0,slice:(a=0,b=bytes.length)=>({buf:bytes.subarray(a,b)})};}
const ctx=vm.createContext({FileReaderSync,TextDecoder,TextEncoder,console,self:{postMessage(){}},message(){}});
const code=["phd.js","formats.js","companions.js","ddr.js","platforms.js"].map(f=>fs.readFileSync(path.join(src,f),"utf8")).join("\n;\n")+"\n;({readCore,signature})";
const W=vm.runInContext(code,ctx);
const out=[];
for(const item of JSON.parse(fs.readFileSync(listPath,"utf8"))) {
  let r;
  try {
    const file=fileFrom(item.path), kind=W.signature(file).kind;
    const c=W.readCore(file,{name:phdName,width:8},kind);
    if(!c.supported) r={supported:false,detail:c.detail};
    else r={supported:true,format:c.format,width:c.width,le:c.le,machine:String(c.machine),osPid:Number(c.osPid||0),
      truncated:c.truncated,loads:c.loads,pid:Number(c.pid||0),asid:c.asid??null,
      probes:item.probes.map(([a,n])=>{const addr=BigInt(a),loc=c.locate(addr,n),v=c.read(addr,n);
        return [loc?[loc.fileOffset,loc.length]:null,v?Buffer.from(v).toString("hex"):null];})};
  } catch(e) { r={error:e.message}; }
  out.push(r);
}
process.stdout.write(JSON.stringify(out));
"#;

const PHD_NAME: &str = "heapdump.20200101.120000.123.0001.phd";

fn node() -> Option<PathBuf> {
    for candidate in ["/opt/homebrew/bin/node", "/usr/local/bin/node", "node"] {
        if Command::new(candidate).arg("--version").output().is_ok_and(|o| o.status.success()) {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

/// A file whose every byte differs from its neighbours, so reads show where they came from.
fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8 ^ (i >> 8) as u8).collect()
}

fn put(b: &mut [u8], at: usize, v: u64, width: usize, le: bool) {
    for i in 0..width {
        let byte = (v >> (8 * i)) as u8;
        let k = if le { at + i } else { at + width - 1 - i };
        // Tables may run past the end of a deliberately short file.
        if let Some(slot) = b.get_mut(k) {
            *slot = byte;
        }
    }
}

/// (type, file offset, vaddr, filesz)
type Ph = (u32, u64, u64, u64);

/// (name, file bytes, probes as (address, length))
type Case = (String, Vec<u8>, Vec<(u64, u64)>);

fn elf(class64: bool, le: bool, kind: u16, machine: u16, phs: &[Ph], len: usize, xnum: bool) -> Vec<u8> {
    let mut b = pattern(len);
    b[..16].copy_from_slice(&[127, 69, 76, 70, if class64 { 2 } else { 1 }, if le { 1 } else { 2 }, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let (phoff, stride, shoff): (u64, u64, u64) = if class64 { (64, 56, 2048) } else { (52, 32, 2048) };
    put(&mut b, 16, kind as u64, 2, le);
    put(&mut b, 18, machine as u64, 2, le);
    if class64 {
        put(&mut b, 32, phoff, 8, le);
        put(&mut b, 40, shoff, 8, le);
        put(&mut b, 54, stride, 2, le);
        put(&mut b, 56, if xnum { 65535 } else { phs.len() as u64 }, 2, le);
        if xnum {
            put(&mut b, shoff as usize + 44, phs.len() as u64, 4, le);
        }
    } else {
        put(&mut b, 28, phoff, 4, le);
        put(&mut b, 32, shoff, 4, le);
        put(&mut b, 42, stride, 2, le);
        put(&mut b, 44, if xnum { 65535 } else { phs.len() as u64 }, 2, le);
        if xnum {
            put(&mut b, shoff as usize + 28, phs.len() as u64, 4, le);
        }
    }
    for (i, &(t, off, vaddr, size)) in phs.iter().enumerate() {
        let p = (phoff + i as u64 * stride) as usize;
        put(&mut b, p, t as u64, 4, le);
        if class64 {
            put(&mut b, p + 8, off, 8, le);
            put(&mut b, p + 16, vaddr, 8, le);
            put(&mut b, p + 32, size, 8, le);
        } else {
            put(&mut b, p + 4, off, 4, le);
            put(&mut b, p + 8, vaddr, 4, le);
            put(&mut b, p + 16, size, 4, le);
        }
    }
    b
}

/// An `NT_PRSTATUS` note naming `pid`, at `at`.
fn prstatus(b: &mut [u8], at: usize, pid: u32, le: bool) -> u64 {
    put(b, at, 5, 4, le);
    put(b, at + 4, 336, 4, le);
    put(b, at + 8, 3, 4, le);
    b[at + 12..at + 20].copy_from_slice(b"CORE\0\0\0\0");
    put(b, at + 20 + 24, pid as u64, 4, le);
    20 + 336
}

fn aix(width64: bool, len: usize, regions: &[(u64, u64, u64)], loader: &[(u64, u64, u64)], cut: bool) -> Vec<u8> {
    let mut b = vec![0u8; len];
    for (i, v) in pattern(len).into_iter().enumerate().skip(0x1000) {
        b[i] = v;
    }
    put(&mut b, 4, if width64 { 0x0fee_ddb2 } else { 0x0fee_ddb1 }, 4, false);
    if cut {
        b[1] = 0x80;
    }
    put(&mut b, 8, 512, 8, false); // file descriptors
    put(&mut b, 16, 0x800, 8, false); // loader entries
    // Data and stack regions: (offset, address, size) at 64/72/80 and 88/96/104.
    put(&mut b, 64, regions[0].2, 8, false);
    put(&mut b, 72, regions[0].0, 8, false);
    put(&mut b, 80, regions[0].1, 8, false);
    // The memory-range table at 56 with 32-byte entries.
    put(&mut b, 48, (regions.len() - 1) as u64, 8, false);
    put(&mut b, 56, 0x600, 8, false);
    for (i, &(addr, size, off)) in regions[1..].iter().enumerate() {
        let p = 0x600 + i * 32;
        put(&mut b, p, addr, 8, false);
        put(&mut b, p + 8, size, 8, false);
        put(&mut b, p + 16, off, 8, false);
    }
    let w = if width64 { 8 } else { 4 };
    let head = if width64 { 8 } else { 4 };
    let entry = head + 5 * w + 8;
    put(&mut b, 24, (loader.len() * entry) as u64, 8, false);
    for (i, &(addr, size, off)) in loader.iter().enumerate() {
        let p = 0x800 + i * entry;
        put(&mut b, p, if i + 1 < loader.len() { entry as u64 } else { 0 }, 4, false);
        put(&mut b, p + head, off, w, false);
        put(&mut b, p + head + 3 * w, addr, w, false);
        put(&mut b, p + head + 4 * w, size, w, false);
    }
    // The 32-bit layout bit of a pre-AIX5 core lives at 0x420.
    put(&mut b, 0x420, 0, 4, false);
    b
}

/// z/OS DR records: (asid, address, DR2?).
fn zos(pages: &[(u32, u64, bool)], rdw: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, &(asid, addr, dr2)) in pages.iter().enumerate() {
        let mut rec = pattern(4160);
        rec[..4].copy_from_slice(if dr2 { &[0xc4, 0xd9, 0xf2, 0x40] } else { &[0xc4, 0xd9, 0xf1, 0x40] });
        put(&mut rec, 12, asid as u64, 4, false);
        if dr2 {
            put(&mut rec, 20, addr, 8, false);
        } else {
            put(&mut rec, 20, addr, 4, false);
        }
        rec[64] = i as u8;
        if rdw {
            out.extend_from_slice(&((4164u16).to_be_bytes()));
            out.extend_from_slice(&[0, 0]);
        }
        out.extend_from_slice(&rec);
    }
    out
}

fn minimal_phd() -> Vec<u8> {
    let utf = |s: &str| {
        let mut v = (s.len() as u16).to_be_bytes().to_vec();
        v.extend_from_slice(s.as_bytes());
        v
    };
    let mut d = utf("portable heap dump");
    d.extend_from_slice(&6u32.to_be_bytes());
    d.extend_from_slice(&5u32.to_be_bytes());
    d.extend_from_slice(&[1, 4]);
    d.extend_from_slice(&utf("JRE 1.8.0 z/OS 64 (test)"));
    d.extend_from_slice(&[2, 2]);
    d
}

fn rust_result(path: &Path, phd: &Phd, probes: &[(u64, u64)]) -> Value {
    let input = Input::open(path).unwrap();
    let kind = signature(&input).kind;
    match read_core(input, phd, kind) {
        Err(e) => json!({"error": e.to_string()}),
        Ok(CoreFile::Unsupported { detail, .. }) => json!({"supported": false, "detail": detail}),
        Ok(CoreFile::Supported(c)) => json!({
            "supported": true, "format": c.format, "width": c.width, "le": c.little_endian, "machine": c.machine,
            "osPid": c.os_pid, "truncated": c.truncated, "loads": c.segments(), "pid": c.pid(), "asid": c.asid,
            "probes": probes.iter().map(|&(a, n)| {
                let loc = c.locate(a, n).map(|(off, len)| json!([off, len]));
                let bytes = c.read(a, n).map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>());
                json!([loc, bytes])
            }).collect::<Vec<_>>(),
        }),
    }
}

/// Addresses around each edge of the given ranges, with a few read sizes.
fn probes_for(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(addr, size) in ranges {
        let end = addr.saturating_add(size);
        for a in [addr.saturating_sub(1), addr, addr + 1, end.saturating_sub(4), end.saturating_sub(1), end] {
            for n in [1, 4, 8, 24] {
                out.push((a, n));
            }
        }
    }
    out
}

#[test]
fn core_readers_match_the_workbench() {
    let src = fixtures::root().join("browser-src");
    if !src.join("platforms.js").exists() {
        eprintln!("skipped: {} is not present", src.display());
        return;
    }
    let Some(node) = node() else {
        eprintln!("skipped: node is not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let phd_path = dir.path().join(PHD_NAME);
    fs::write(&phd_path, minimal_phd()).unwrap();
    let phd = Phd::open(Input::open(&phd_path).unwrap()).unwrap();

    let mut cases: Vec<Case> = Vec::new();
    let mut case = |name: &str, bytes: Vec<u8>, ranges: &[(u64, u64)]| {
        cases.push((name.to_string(), bytes, probes_for(ranges)));
    };
    // 64-bit little-endian x86-64 with a process note, overlapping and adjacent segments, and a
    // last segment cut by the end of the file.
    {
        let phs = [(4, 0x700, 0, 400), (1, 0x1000, 0x40_0000, 0x800), (1, 0x1800, 0x40_0800, 0x800), (1, 0x1400, 0x40_0400, 0x100), (1, 0x2000, 0x7f00_0000, 0x1000)];
        let mut b = elf(true, true, 4, 62, &phs, 0x2800, false);
        prstatus(&mut b, 0x700, 4504, true);
        case("elf64le", b, &[(0x40_0000, 0x800), (0x40_0800, 0x800), (0x40_0400, 0x100), (0x7f00_0000, 0x1000)]);
    }
    // 64-bit big-endian POWER with PN_XNUM and a segment past the end of the file.
    {
        let phs = [(1, 0x1000, 0x1000_0000, 0x400), (4, 0x700, 0, 400), (1, 0x9000, 0x2000_0000, 0x100), (1, 0x1400, 0x1000_0400, 0x400)];
        let mut b = elf(true, false, 4, 21, &phs, 0x2000, true);
        prstatus(&mut b, 0x700, 77, false);
        case("elf64be-xnum", b, &[(0x1000_0000, 0x800), (0x2000_0000, 0x100)]);
    }
    // 32-bit, both byte orders; notes are only read for 64-bit cores.
    for (name, le) in [("elf32le", true), ("elf32be", false)] {
        let phs = [(1, 0x400, 0x0804_8000, 0x200), (1, 0x600, 0x0804_8200, 0x200), (1, 0x800, 0xbfff_f000, 0x900), (4, 0x300, 0, 64)];
        case(name, elf(false, le, 4, 3, &phs, 0x1000, false), &[(0x0804_8000, 0x400), (0xbfff_f000, 0x900)]);
    }
    case("elf-not-core", elf(true, true, 2, 62, &[], 0x200, false), &[]);
    case("elf-short-table", elf(true, true, 4, 62, &[(1, 0, 0, 0); 40], 0x400, false), &[]);
    {
        let mut b = elf(true, true, 4, 62, &[], 0x100, false);
        b[4] = 3;
        case("elf-bad-class", b, &[]);
    }
    case("not-a-core", b"This is a text file, not a core at all.".to_vec(), &[]);
    // AIX: 64-bit with tables and loader entries, 32-bit with a truncated region.
    case(
        "aix64",
        aix(true, 0x6000, &[(0x1100_0000, 0x400, 0x1000), (0x2000_0000, 0x800, 0x1400), (0x2000_0800, 0x100, 0x2000)], &[(0x3000_0000, 0x200, 0x3000), (0x3000_0100, 0x300, 0x3400)], false),
        &[(0x1100_0000, 0x400), (0x2000_0000, 0x900), (0x3000_0000, 0x400)],
    );
    case(
        "aix32-cut",
        aix(false, 0x3000, &[(0x2ff2_0000, 0x400, 0x1000), (0x2000_0000, 0x4000, 0x2000)], &[(0xd000_0000, 0x200, 0x1800)], true),
        &[(0x2ff2_0000, 0x400), (0x2000_0000, 0x1000), (0xd000_0000, 0x200)],
    );
    {
        // A loader table whose stated size ends inside its second entry.
        let mut b = aix(false, 0x3000, &[(0x2ff2_0000, 0x400, 0x1000)], &[(0xd000_0000, 0x200, 0x1800), (0xd000_1000, 0x100, 0x1c00)], false);
        put(&mut b, 24, 40, 8, false);
        case("aix32-loader-cut", b, &[(0x2ff2_0000, 0x400), (0xd000_0000, 0x200)]);
    }
    {
        let mut b = aix(true, 0x3000, &[(0x1000, 0x10, 0x1000), (0, 0, 0)], &[], false);
        put(&mut b, 16, 4, 8, false);
        case("aix-bad-offsets", b, &[]);
    }
    // z/OS: one private space merged with ASID 1 and the shared area; a repeated page keeps its
    // first copy; system spaces above 0x80000000 are skipped.
    case(
        "zos-one",
        zos(&[(1, 0x1000, true), (7, 0x2000, true), (0xc9c1_d9c8, 0x3000, true), (7, 0x3000, true), (7, 0x2000, true), (0x8000_0001, 0x5000, true), (7, 0x4000, false)], false),
        &[(0x1000, 0x1000), (0x2000, 0x3000)],
    );
    case("zos-rdw", zos(&[(7, 0x2000, true), (7, 0x3000, true)], true), &[(0x2000, 0x2000)]);
    case("zos-two-spaces", zos(&[(7, 0x2000, true), (9, 0x2000, true)], false), &[]);
    {
        let mut b = zos(&[(7, 0x2000, true)], false);
        b.truncate(4000);
        case("zos-short", b, &[]);
    }

    let mut list = Vec::new();
    for (name, bytes, probes) in &cases {
        let path = dir.path().join(format!("core.20200101.120000.123.{name}.dmp"));
        fs::write(&path, bytes).unwrap();
        list.push(json!({"path": path, "probes": probes.iter().map(|&(a, n)| json!([format!("{a}"), n])).collect::<Vec<_>>()}));
    }
    // The constructed DDR fixtures, when present.
    let fixtures = fixtures::root().join("revision-test/fixtures");
    for variant in ["AIX", "zOS", "zOS-RDW", "zOS-VB"] {
        let path = fixtures.join(variant).join("core.20200101.120000.123.0002.dmp");
        if path.exists() {
            let probes = probes_for(&[(0x100000, 0x6000)]);
            list.push(json!({"path": path, "probes": probes.iter().map(|&(a, n)| json!([format!("{a}"), n])).collect::<Vec<_>>()}));
            cases.push((variant.to_string(), Vec::new(), probes));
        }
    }
    let list_path = dir.path().join("cores.json");
    fs::write(&list_path, serde_json::to_vec(&list).unwrap()).unwrap();
    let driver = dir.path().join("cores.cjs");
    fs::write(&driver, DRIVER).unwrap();
    let output = Command::new(&node).arg(&driver).arg(&src).arg(&list_path).arg(PHD_NAME).output().unwrap();
    assert!(output.status.success(), "driver failed: {}", String::from_utf8_lossy(&output.stderr));
    let theirs: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(theirs.len(), cases.len());
    for ((item, (name, _, probes)), want) in list.iter().zip(&cases).zip(&theirs) {
        let path = PathBuf::from(item["path"].as_str().unwrap());
        let got = rust_result(&path, &phd, probes);
        assert_eq!(&got, want, "{name}");
        let summary = if let Some(e) = want.get("error") {
            format!("error: {e}")
        } else if want["supported"] == json!(false) {
            format!("unsupported: {}", want["detail"])
        } else {
            format!(
                "{} {}-byte, {} segments, {} truncated, os pid {}, jvm pid {}",
                want["format"], want["width"], want["loads"], want["truncated"], want["osPid"], want["pid"]
            )
        };
        eprintln!("{name}: {summary}, {} probes agree", probes.len());
    }
}
