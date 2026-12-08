//! Differential test of the container port against the workbench.
//!
//! `containers_expected.json` was written by `companions_expected.cjs`, which ran the
//! workbench's own `signature`, `classifyName` and `unwrapCapture` under Node over every
//! fixture in `work/` and over small synthetic archives (stored, ZIP64, nested, traversal,
//! long names, bad CRC, truncation, too deep, unsupported compression). The synthetic archives'
//! bytes are in the JSON, so they are always tested; fixtures that are absent are skipped with
//! a note.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tenure_capture::containers::{extract, peek, unwrap_capture, Location, PeekOptions};
use tenure_capture::convert::Silent;
use tenure_capture::input::Input;
use tenure_capture::sniff::{classify_name, role_word, signature};
use tenure_core::DumpKind;

fn expected() -> Value {
    serde_json::from_str(include_str!("containers_expected.json")).unwrap()
}

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;

#[test]
#[ignore = "requires the complete external workbench container corpus"]
fn every_workbench_container_is_present() {
    let expected = expected();
    for label in expected["signatures"].as_object().unwrap().keys().filter(|key| !key.starts_with("synthetic/")) {
        let path = fixtures::root().join(label);
        assert!(path.is_file(), "missing container fixture: {}", path.display());
    }
}

fn crc_of(path: &Path) -> String {
    let mut crc = flate2::Crc::new();
    crc.update(&fs::read(path).unwrap());
    format!("{:08x}", crc.sum())
}

fn role(word: &str) -> DumpKind {
    match word {
        "phd" => DumpKind::Phd,
        "java" => DumpKind::Javacore,
        "snap" => DumpKind::Snap,
        "core" => DumpKind::Core,
        other => panic!("role {other}"),
    }
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// Every labelled input on disk: fixtures where present, synthetic archives always.
fn inputs(scratch: &Path) -> Vec<(String, PathBuf)> {
    let e = expected();
    let mut out = Vec::new();
    for label in e["signatures"].as_object().unwrap().keys() {
        if let Some(name) = label.strip_prefix("synthetic/") {
            let path = scratch.join(name);
            fs::write(&path, unhex(e["synthetic"][name].as_str().unwrap())).unwrap();
            out.push((label.clone(), path));
        } else {
            let path = fixtures::root().join(label);
            if path.exists() {
                out.push((label.clone(), path));
            } else {
                println!("note: fixture {label} is absent; skipped");
            }
        }
    }
    out
}

#[test]
fn signatures_and_names_match_the_workbench() {
    let scratch = tempfile::tempdir().unwrap();
    let e = expected();
    let mut checked = 0;
    for (label, path) in inputs(scratch.path()) {
        let want = &e["signatures"][&label];
        let sig = signature(&Input::open(&path).unwrap());
        assert_eq!(sig.kind.label(), want["kind"].as_str().unwrap(), "{label}");
        assert_eq!(sig.head, want["head"].as_str().unwrap(), "{label}");
        assert_eq!(sig.size, want["size"].as_u64().unwrap(), "{label}");
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(classify_name(&name).map(role_word).unwrap_or(""), want["classify"].as_str().unwrap(), "{label}");
        checked += 1;
    }
    println!("{checked} signatures match");
    assert!(checked >= 22, "the synthetic archives alone give 22");
}

#[test]
fn unwrap_matches_the_workbench() {
    let scratch = tempfile::tempdir().unwrap();
    let e = expected();
    let inputs = inputs(scratch.path());
    let mut checked = 0;
    for (key, want) in e["unwrap"].as_object().unwrap() {
        let (label, word) = key.rsplit_once('#').unwrap();
        let Some((_, path)) = inputs.iter().find(|(l, _)| l == label) else { continue };
        let out = scratch.path().join(format!("out-{checked}"));
        let mut notes = Vec::new();
        let got = unwrap_capture(&Location::file(path), role(word), &out, &mut notes, &mut Silent);
        let want_notes: Vec<String> = serde_json::from_value(want["notes"].clone()).unwrap();
        assert_eq!(notes, want_notes, "{key} notes");
        match (got, want.get("error")) {
            (Err(err), Some(message)) => assert_eq!(err.to_string(), message.as_str().unwrap(), "{key}"),
            (Err(err), None) => panic!("{key}: unexpected error {err}"),
            (Ok(u), Some(message)) => panic!("{key}: expected error {message}, got {}", u.name),
            (Ok(u), None) => {
                assert_eq!(u.name, want["name"].as_str().unwrap(), "{key}");
                assert_eq!(fs::metadata(&u.path).unwrap().len(), want["size"].as_u64().unwrap(), "{key}");
                assert_eq!(crc_of(&u.path), want["crc"].as_str().unwrap(), "{key}");
                let want_extra = want["extra"].as_object().unwrap();
                assert_eq!(u.extra.len(), want_extra.len(), "{key} extras");
                for x in &u.extra {
                    let w = &want_extra[role_word(x.role)];
                    let p = extract(&x.location, &out.join("extra"), &mut Silent).unwrap();
                    assert_eq!(x.name, w["name"].as_str().unwrap(), "{key} extra");
                    assert_eq!(fs::metadata(&p).unwrap().len(), w["size"].as_u64().unwrap(), "{key} extra");
                    assert_eq!(crc_of(&p), w["crc"].as_str().unwrap(), "{key} extra");
                }
                // Nothing but finished files is left behind.
                if out.exists() {
                    for f in fs::read_dir(&out).unwrap().flatten() {
                        let n = f.file_name().to_string_lossy().into_owned();
                        assert!(!n.ends_with(".part") && !n.ends_with(".spill"), "{key}: left {n}");
                    }
                }
            }
        }
        checked += 1;
    }
    println!("{checked} unwrap results match");
    assert!(checked >= 88, "the synthetic archives alone give 88");
}

#[test]
fn peek_lists_members_without_extracting() {
    let scratch = tempfile::tempdir().unwrap();
    let inputs = inputs(scratch.path());
    let find = |label: &str| inputs.iter().find(|(l, _)| l == label).map(|(_, p)| p.clone());

    let tgz = find("synthetic/gz-in-tar.tar.gz").unwrap();
    let listing = peek(&tgz, &PeekOptions::default()).unwrap();
    assert!(listing.complete);
    let names: Vec<_> = listing.members.iter().map(|m| (m.path.as_str(), m.name.as_str(), m.signature.kind.label())).collect();
    assert_eq!(names, [("heapdump.phd.gz", "heapdump.phd", "PHD"), ("core.dmp", "core.dmp", "ELF")]);
    let labels: Vec<_> = listing.members[0].containers.iter().map(|k| k.label()).collect();
    assert_eq!(labels, ["gzip", "tar", "gzip"]);
    assert_eq!(listing.members[0].size, Some(32), "read to the end within the budget");
    assert_eq!(listing.members[0].virtual_path(), tgz.join("heapdump.phd.gz"));
    assert_eq!(tenure_capture::containers::locate(&tgz.join("heapdump.phd.gz")).unwrap(), listing.members[0].location);

    let traversal = peek(&find("synthetic/traversal.tar").unwrap(), &PeekOptions::default()).unwrap();
    for m in &traversal.members {
        let v = m.virtual_path();
        assert!(v.starts_with(scratch.path().join("traversal.tar")), "{} stays inside the archive's name", v.display());
        assert!(m.input.is_some(), "tar members are mapped, not copied");
    }

    let bad = peek(&find("synthetic/badcrc.zip").unwrap(), &PeekOptions::default()).unwrap();
    assert_eq!(bad.members[0].problem.as_deref(), Some("ZIP member size or CRC mismatch."));
    let deep = peek(&find("synthetic/deep.phd.gz").unwrap(), &PeekOptions::default()).unwrap();
    assert_eq!(deep.members[0].problem.as_deref(), Some("Too many nested capture containers."));
    let xz = peek(&find("synthetic/xz.phd").unwrap(), &PeekOptions::default()).unwrap();
    assert!(xz.members[0].problem.as_deref().unwrap().starts_with("Detected XZ compression in xz.phd."));

    // A tiny budget stops the listing instead of inflating everything.
    let partial = peek(&tgz, &PeekOptions { head: 512, budget: 10 }).unwrap();
    assert!(!partial.complete);

    if let Some(zip) = find("revision-test/fixtures/capture.zip") {
        let listing = peek(&zip, &PeekOptions::default()).unwrap();
        let kinds: Vec<_> = listing.members.iter().map(|m| m.signature.kind.label()).collect();
        assert_eq!(kinds, ["javacore text", "Snap", "PHD"]);
        assert!(listing.members.iter().all(|m| m.tail.is_some() && m.problem.is_none()));
    } else {
        println!("note: capture.zip is absent; skipped");
    }
}

#[test]
fn extraction_can_be_cancelled_and_leaves_nothing() {
    struct Cancel;
    impl tenure_capture::Observer for Cancel {
        fn progress(&mut self, _: tenure_core::Progress) {}
        fn cancelled(&self) -> bool {
            true
        }
    }
    let scratch = tempfile::tempdir().unwrap();
    let inputs = inputs(scratch.path());
    let zip = &inputs.iter().find(|(l, _)| l == "synthetic/bomb-ish.zip").unwrap().1;
    let out = scratch.path().join("cancelled");
    let loc = Location::file(zip).join(tenure_capture::containers::Step::Member("javacore.txt".into()));
    let err = extract(&loc, &out, &mut Cancel).unwrap_err();
    assert!(matches!(err, tenure_capture::CaptureError::Cancelled));
    assert_eq!(fs::read_dir(&out).map(|d| d.count()).unwrap_or(0), 0);
}

#[test]
fn extraction_charges_all_layers_and_removes_partial_files() {
    use std::io::Write;
    use flate2::{write::GzEncoder, Compression};
    use tenure_capture::containers::{extract_with_budget, Expansion, Step};

    let scratch = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let fixtures = expected();
    let stored = unhex(fixtures["synthetic"]["stored.zip"].as_str().unwrap());
    let outer = scratch.path().join("event.zip.gz");
    let mut gzip = GzEncoder::new(fs::File::create(&outer).unwrap(), Compression::fast());
    gzip.write_all(&stored).unwrap();
    gzip.finish().unwrap();
    let loc = Location::file(outer).join(Step::Gzip).join(Step::Member("dir/heapdump.20200101.120000.123.0001.phd".into()));

    // The ZIP decode and its random-access spill fit. Its 32-byte selected
    // member no longer fits even though each individual operation would.
    let limit = 2 * stored.len() as u64 + 31;
    let error = extract_with_budget(&loc, output.path(), &Expansion::new(limit), &mut Silent).unwrap_err();
    assert!(error.to_string().contains("allowance"), "{error}");
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    let path = extract_with_budget(&loc, output.path(), &Expansion::new(limit + 1), &mut Silent).unwrap();
    assert_eq!(fs::metadata(path).unwrap().len(), 32);

    let archive = scratch.path().join("nested.tar.gz");
    fs::write(&archive, unhex(fixtures["synthetic"]["gz-in-tar.tar.gz"].as_str().unwrap())).unwrap();
    let other = tempfile::tempdir().unwrap();
    let loc = Location::file(archive).join(Step::Gzip).join(Step::Member("heapdump.phd.gz".into())).join(Step::Gzip);
    let error = extract_with_budget(&loc, other.path(), &Expansion::new(32), &mut Silent).unwrap_err();
    assert!(error.to_string().contains("allowance"), "{error}");
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
}
