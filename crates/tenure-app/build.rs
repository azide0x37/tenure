//! Build script for the Windows executable: link search path for the MinGW libraries, and the
//! resources (icon, version information, application manifest) as a COFF object.
//!
//! There is no resource compiler in a rustup-only cross toolchain, so the `.rsrc` section is
//! written here directly: a resource directory tree, the data blobs, and an ADDR32NB
//! relocation per data entry so the linker can turn offsets into image RVAs. rust-lld merges
//! it into the executable's `.rsrc` like any `windres` output. Nothing runs for other targets.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const RT_MANIFEST: u32 = 24;
const LANG_EN_US: u32 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/tenure.ico");
    println!("cargo:rerun-if-env-changed=TENURE_MINGW_LIBS");
    println!("cargo:rerun-if-env-changed=TENURE_WINDOWS_NOTICES");
    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("-windows-") {
        return;
    }
    if target.ends_with("-windows-gnu") || target.ends_with("-windows-gnullvm") {
        if let Some(dir) = mingw_libs(&target) {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
    }
    if target.starts_with("x86_64-") && !target.ends_with("-msvc") {
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("tenure-resources.o");
        fs::write(&out, resource_object()).expect("write resource object");
        // Named on the link line (not archived) so the linker keeps it although nothing
        // refers to its symbols.
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

/// The `self-contained` directory of the matching Windows-host toolchain's `rust-mingw`.
fn mingw_libs(target: &str) -> Option<PathBuf> {
    if let Some(dir) = env::var_os("TENURE_MINGW_LIBS") {
        return Some(dir.into());
    }
    let home = env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".rustup")))?;
    let channel = env::var("RUSTUP_TOOLCHAIN").ok().and_then(|t| t.split('-').next().map(str::to_owned)).unwrap_or_else(|| "stable".into());
    let dir = home.join("toolchains").join(format!("{channel}-{target}")).join("lib/rustlib").join(target).join("lib/self-contained");
    if dir.join("libkernel32.a").exists() {
        Some(dir)
    } else {
        println!("cargo:warning=MinGW libraries not found at {}; run `rustup toolchain install {channel}-{target} --force-non-host --profile minimal` or set TENURE_MINGW_LIBS", dir.display());
        None
    }
}

/// Everything that goes into `.rsrc`, as (type, id, data).
fn resources() -> Vec<(u32, u32, Vec<u8>)> {
    let ico = fs::read(Path::new("assets/tenure.ico")).expect("assets/tenure.ico (run assets/make_icon.py)");
    let mut out = Vec::new();
    // An .ico file is a directory of images; in a PE each image is its own RT_ICON and an
    // RT_GROUP_ICON directory refers to them by id (2-byte id instead of a 4-byte offset).
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut group = ico[0..6].to_vec();
    for i in 0..count {
        let e = &ico[6 + 16 * i..6 + 16 * (i + 1)];
        let size = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        let id = i as u32 + 1;
        out.push((RT_ICON, id, ico[offset..offset + size].to_vec()));
        group.extend_from_slice(&e[0..12]);
        group.extend_from_slice(&(id as u16).to_le_bytes());
    }
    out.push((RT_GROUP_ICON, 1, group));
    if let Some(path) = env::var_os("TENURE_WINDOWS_NOTICES") {
        println!("cargo:rerun-if-changed={}", Path::new(&path).display());
        // RT_RCDATA resource 1 travels with the standalone executable.
        out.push((10, 1, fs::read(path).expect("read Windows third-party notices")));
    }
    out.push((RT_VERSION, 1, version_info()));
    out.push((RT_MANIFEST, 1, manifest().into_bytes()));
    out
}

fn version_numbers() -> [u16; 4] {
    let part = |name: &str| env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    [part("CARGO_PKG_VERSION_MAJOR"), part("CARGO_PKG_VERSION_MINOR"), part("CARGO_PKG_VERSION_PATCH"), 0]
}

fn manifest() -> String {
    let [a, b, c, d] = version_numbers();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Tenure" version="{a}.{b}.{c}.{d}" processorArchitecture="amd64"/>
  <description>Tenure</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and Windows 11 -->
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
</assembly>
"#
    )
}

/// VS_VERSIONINFO: a tree of (length, value length, type, key, value, children) nodes, each
/// 32-bit aligned, with UTF-16 keys and strings.
fn version_info() -> Vec<u8> {
    enum Value<'a> {
        None,
        Binary(&'a [u8]),
        Text(&'a str),
    }
    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
    }
    fn pad(b: &mut Vec<u8>) {
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
    }
    fn node(key: &str, value: Value, children: &[Vec<u8>]) -> Vec<u8> {
        let (value_len, kind, bytes) = match value {
            Value::None => (0, 1u16, Vec::new()),
            Value::Binary(b) => (b.len(), 0, b.to_vec()),
            // Text value lengths count UTF-16 units, including the terminator.
            Value::Text(s) => (s.encode_utf16().count() + 1, 1, utf16z(s)),
        };
        let mut b = vec![0, 0];
        b.extend_from_slice(&(value_len as u16).to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend(utf16z(key));
        pad(&mut b);
        b.extend(bytes);
        for child in children {
            pad(&mut b);
            b.extend_from_slice(child);
        }
        let len = b.len() as u16;
        b[0..2].copy_from_slice(&len.to_le_bytes());
        b
    }

    let [a, b, c, d] = version_numbers();
    let ms = (a as u32) << 16 | b as u32;
    let ls = (c as u32) << 16 | d as u32;
    let mut fixed = Vec::new();
    for v in [
        0xFEEF_04BDu32, // signature
        0x0001_0000,    // structure version
        ms, ls,         // file version
        ms, ls,         // product version
        0x3F,           // flags mask
        0,              // flags
        0x0004_0004,    // VOS_NT_WINDOWS32
        1,              // VFT_APP
        0, 0, 0,        // subtype, date
    ] {
        fixed.extend_from_slice(&v.to_le_bytes());
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let strings: Vec<Vec<u8>> = [
        ("FileDescription", "Tenure \u{2013} IBM and OpenJ9 dump analysis"),
        ("FileVersion", version.as_str()),
        ("InternalName", "tenure"),
        ("OriginalFilename", "Tenure.exe"),
        ("ProductName", "Tenure"),
        ("ProductVersion", version.as_str()),
        ("Comments", "Portable; runs without installation or administrator rights and never uses the network."),
    ]
    .iter()
    .map(|(k, v)| node(k, Value::Text(v), &[]))
    .collect();
    let table = node("040904B0", Value::None, &strings);
    let string_info = node("StringFileInfo", Value::None, &[table]);
    let translation = node("Translation", Value::Binary(&[0x09, 0x04, 0xB0, 0x04]), &[]);
    let var_info = node("VarFileInfo", Value::None, &[translation]);
    node("VS_VERSION_INFO", Value::Binary(&fixed), &[string_info, var_info])
}

/// A COFF object with one `.rsrc` section holding `resources()`.
fn resource_object() -> Vec<u8> {
    let mut res = resources();
    res.sort_by_key(|r| (r.0, r.1));
    let mut types: Vec<u32> = res.iter().map(|r| r.0).collect();
    types.dedup();

    // Layout: root directory, one directory per type, one per (type, id) holding the
    // language entry, then the data entries, then the data. Offsets are from the section start.
    let dir_size = |entries: usize| 16 + 8 * entries;
    let root_size = dir_size(types.len());
    let mut type_dirs = Vec::new(); // (type, offset)
    let mut at = root_size;
    for &t in &types {
        type_dirs.push((t, at));
        at += dir_size(res.iter().filter(|r| r.0 == t).count());
    }
    let mut name_dirs = Vec::new(); // offset per resource
    for _ in &res {
        name_dirs.push(at);
        at += dir_size(1);
    }
    let entries_at = at;
    at += 16 * res.len();
    let mut data_at = Vec::new();
    for r in &res {
        at = (at + 7) & !7;
        data_at.push(at);
        at += r.2.len();
    }
    let mut sec = vec![0u8; (at + 3) & !3];

    fn dir(sec: &mut [u8], at: usize, entries: &[(u32, u32)]) {
        // Characteristics, timestamp and version stay zero; all entries are numeric ids.
        sec[at + 14..at + 16].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (i, (id, target)) in entries.iter().enumerate() {
            let e = at + 16 + 8 * i;
            sec[e..e + 4].copy_from_slice(&id.to_le_bytes());
            sec[e + 4..e + 8].copy_from_slice(&target.to_le_bytes());
        }
    }
    const SUBDIR: u32 = 0x8000_0000;
    dir(&mut sec, 0, &type_dirs.iter().map(|&(t, o)| (t, SUBDIR | o as u32)).collect::<Vec<_>>());
    for &(t, o) in &type_dirs {
        let ids: Vec<(u32, u32)> =
            res.iter().enumerate().filter(|(_, r)| r.0 == t).map(|(i, r)| (r.1, SUBDIR | name_dirs[i] as u32)).collect();
        dir(&mut sec, o, &ids);
    }
    let mut relocs = Vec::new();
    for (i, r) in res.iter().enumerate() {
        let entry = entries_at + 16 * i;
        dir(&mut sec, name_dirs[i], &[(LANG_EN_US, entry as u32)]);
        // OffsetToData is an RVA: store the section offset and let the relocation add the base.
        sec[entry..entry + 4].copy_from_slice(&(data_at[i] as u32).to_le_bytes());
        sec[entry + 4..entry + 8].copy_from_slice(&(r.2.len() as u32).to_le_bytes());
        sec[data_at[i]..data_at[i] + r.2.len()].copy_from_slice(&r.2);
        relocs.push(entry as u32);
    }

    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_REL_AMD64_ADDR32NB: u16 = 3;
    const CHARACTERISTICS: u32 = 0x4000_0040; // initialized data, readable
    let raw_at = 20 + 40;
    let relocs_at = raw_at + sec.len();
    let symbols_at = relocs_at + 10 * relocs.len();
    let mut o = Vec::new();
    o.extend_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes());
    o.extend_from_slice(&1u16.to_le_bytes()); // sections
    o.extend_from_slice(&0u32.to_le_bytes()); // timestamp: none, for reproducible builds
    o.extend_from_slice(&(symbols_at as u32).to_le_bytes());
    o.extend_from_slice(&2u32.to_le_bytes()); // symbol + its auxiliary record
    o.extend_from_slice(&0u16.to_le_bytes()); // optional header size
    o.extend_from_slice(&0u16.to_le_bytes()); // characteristics
    o.extend_from_slice(b".rsrc\0\0\0");
    o.extend_from_slice(&0u32.to_le_bytes()); // virtual size
    o.extend_from_slice(&0u32.to_le_bytes()); // virtual address
    o.extend_from_slice(&(sec.len() as u32).to_le_bytes());
    o.extend_from_slice(&(raw_at as u32).to_le_bytes());
    o.extend_from_slice(&(relocs_at as u32).to_le_bytes());
    o.extend_from_slice(&0u32.to_le_bytes()); // line numbers
    o.extend_from_slice(&(relocs.len() as u16).to_le_bytes());
    o.extend_from_slice(&0u16.to_le_bytes());
    o.extend_from_slice(&CHARACTERISTICS.to_le_bytes());
    o.extend_from_slice(&sec);
    for r in &relocs {
        o.extend_from_slice(&r.to_le_bytes());
        o.extend_from_slice(&0u32.to_le_bytes()); // symbol 0: the section
        o.extend_from_slice(&IMAGE_REL_AMD64_ADDR32NB.to_le_bytes());
    }
    // Symbol 0: `.rsrc`, static, section 1, with a section-definition auxiliary record.
    o.extend_from_slice(b".rsrc\0\0\0");
    o.extend_from_slice(&0u32.to_le_bytes());
    o.extend_from_slice(&1u16.to_le_bytes());
    o.extend_from_slice(&0u16.to_le_bytes());
    o.push(3); // IMAGE_SYM_CLASS_STATIC
    o.push(1);
    o.extend_from_slice(&(sec.len() as u32).to_le_bytes());
    o.extend_from_slice(&(relocs.len() as u16).to_le_bytes());
    o.extend_from_slice(&[0; 12]);
    o.extend_from_slice(&4u32.to_le_bytes()); // empty string table
    o
}
