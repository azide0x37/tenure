//! Differential test of the javacore and Snap readers against the workbench.
//!
//! `companions_expected.json` was written by `companions_expected.cjs`, which ran the
//! workbench's `unwrapCapture` and then `readJavacore` / `snapInput` under Node over every
//! javacore and Snap fixture in `work/`. Scalars are compared as values; each collection
//! (threads with their frames, `byObject`, loaders, class loaders, Snap thread names and lines)
//! as a count plus an FNV-1a hash of its canonical JSON, the same on both sides. Set
//! `TENURE_DUMP_DIR` to write the Rust side's full JSON for diffing against the script's.

use std::fs;
use std::path::PathBuf;

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;

use serde_json::{json, Map, Value};
use tenure_capture::containers::{unwrap_capture, Location};
use tenure_capture::convert::Silent;
use tenure_capture::input::Input;
use tenure_capture::javacore::Javacore;
use tenure_capture::snap::Snap;
use tenure_core::DumpKind;

fn hex(v: u64) -> String {
    format!("0x{v:x}")
}

fn javacore_json(jc: &Javacore) -> Value {
    json!({
        "name": jc.name, "encoding": jc.encoding.label(), "pid": jc.pid, "build": jc.build,
        "internal": jc.internal, "date": jc.date, "event": jc.event,
        "threads": jc.threads.iter().map(|t| json!({
            "name": t.name, "vm": t.vm, "id": hex(t.id), "state": t.state,
            "frames": t.frames.iter().map(|f| json!({"raw": f.raw, "cls": f.cls, "method": f.method, "file": f.file, "line": f.line})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "byObject": jc.by_object.iter().map(|(id, i)| json!([hex(*id), i])).collect::<Vec<_>>(),
        "loaders": jc.loaders.iter().map(|(id, n)| json!([hex(*id), n])).collect::<Vec<_>>(),
        "classLoaders": jc.class_loaders.iter().map(|(n, ids)| json!([n, ids.iter().map(|i| hex(*i)).collect::<Vec<_>>()])).collect::<Vec<_>>(),
    })
}

fn snap_json(s: &Snap) -> Value {
    json!({
        "name": s.name, "formatted": s.formatted,
        "version": s.version.map(|v| v.to_string()).unwrap_or_else(|| "formatted".to_string()),
        "build": s.build, "width": s.width, "buffers": s.buffers, "trailing": s.trailing,
        "names": s.names.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "lines": s.lines,
    })
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The script's `digest`: arrays become a count and a hash of their compact JSON.
fn digest(full: &Value) -> Value {
    let mut out = Map::new();
    for (k, v) in full.as_object().unwrap() {
        match v {
            Value::Array(items) => {
                out.insert(format!("{k}Count"), json!(items.len()));
                out.insert(format!("{k}Hash"), json!(fnv(&serde_json::to_string(v).unwrap())));
            }
            // The embedded filename is evidence. A workstation's directory is local.
            Value::String(name) if k == "internal" => {
                out.insert(k.clone(), json!(name.rsplit(['/', '\\']).next().unwrap_or(name)));
            }
            other => {
                out.insert(k.clone(), other.clone());
            }
        }
    }
    Value::Object(out)
}

#[test]
fn readers_match_the_workbench() {
    let expected: Value = serde_json::from_str(include_str!("companions_expected.json")).unwrap();
    let work = fixtures::root();
    let dump: Option<PathBuf> = std::env::var_os("TENURE_DUMP_DIR").map(PathBuf::from);
    let scratch = tempfile::tempdir().unwrap();
    let mut checked = 0;
    for (key, want) in expected.as_object().unwrap() {
        let (label, word) = key.rsplit_once('#').unwrap();
        let path = work.join(label);
        if !path.exists() {
            println!("note: fixture {label} is absent; skipped");
            continue;
        }
        let role = if word == "java" { DumpKind::Javacore } else { DumpKind::Snap };
        let mut notes = Vec::new();
        let inner = unwrap_capture(&Location::file(&path), role, &scratch.path().join(format!("u{checked}")), &mut notes, &mut Silent).unwrap();
        let input = Input::open(&inner.path).unwrap().renamed(inner.name.as_str());
        let full = if role == DumpKind::Javacore { Javacore::read(&input).map(|j| javacore_json(&j)) } else { Snap::read(&input).map(|s| snap_json(&s)) };
        let got = match full {
            Ok(full) => {
                if let Some(dir) = &dump {
                    fs::create_dir_all(dir).unwrap();
                    fs::write(dir.join(format!("{}.json", key.replace(['/', '\\'], "_"))), serde_json::to_string_pretty(&full).unwrap()).unwrap();
                }
                digest(&full)
            }
            Err(e) => json!({"error": e.to_string()}),
        };
        assert_eq!(&got, want, "{key}");
        checked += 1;
    }
    println!("{checked} javacore and Snap results match");
}
