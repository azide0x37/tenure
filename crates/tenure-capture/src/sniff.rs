//! What a file is, judged by its bytes.
//!
//! Port of `signature()`, `hasJavacoreHeading()` and `classifyName()` in the workbench's
//! `formats.js`. Transfer
//! tools rename things; a gzip called `.txt` is still a gzip. The tests run in the original
//! order, because some formats are prefixes of others.

use std::path::Path;

use tenure_core::DumpKind;

use crate::error::Result;
use crate::input::Input;
use crate::text::{ebcdic_to_string, js_space, utf8, Encoding, Records};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SigKind {
    Gzip,
    Zip,
    SevenZ,
    Xz,
    Zstandard,
    Bzip2,
    UnixCompress,
    Tar,
    Phd,
    Hprof,
    Elf,
    ElfCore,
    AixCore,
    Zos,
    Snap,
    Minidump,
    WindowsDump,
    Html,
    JavacoreText,
    Text,
    Unknown,
}

impl SigKind {
    /// The workbench's name for the format, used verbatim in diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            SigKind::Gzip => "gzip",
            SigKind::Zip => "ZIP",
            SigKind::SevenZ => "7z",
            SigKind::Xz => "XZ",
            SigKind::Zstandard => "Zstandard",
            SigKind::Bzip2 => "bzip2",
            SigKind::UnixCompress => "Unix compress",
            SigKind::Tar => "tar",
            SigKind::Phd => "PHD",
            SigKind::Hprof => "HPROF",
            SigKind::Elf | SigKind::ElfCore => "ELF",
            SigKind::AixCore => "AIX core",
            SigKind::Zos => "z/OS dump",
            SigKind::Snap => "Snap",
            SigKind::Minidump => "Windows minidump",
            SigKind::WindowsDump => "Windows dump",
            SigKind::Html => "HTML",
            SigKind::JavacoreText => "javacore text",
            SigKind::Text => "text",
            SigKind::Unknown => "unknown",
        }
    }

    /// Containers Tenure opens itself.
    pub fn is_container(self) -> bool {
        matches!(self, SigKind::Gzip | SigKind::Zip | SigKind::Tar)
    }

    /// The role established by the header alone.
    pub fn dump_kind(self) -> Option<DumpKind> {
        match self {
            SigKind::Phd => Some(DumpKind::Phd),
            SigKind::Hprof => Some(DumpKind::Hprof),
            SigKind::JavacoreText => Some(DumpKind::Javacore),
            SigKind::Snap => Some(DumpKind::Snap),
            SigKind::ElfCore | SigKind::AixCore | SigKind::Zos => Some(DumpKind::Core),
            _ => None,
        }
    }

    /// Compression Tenure detects and names but does not unpack.
    pub fn is_unsupported_container(self) -> bool {
        matches!(self, SigKind::SevenZ | SigKind::Xz | SigKind::Zstandard | SigKind::Bzip2 | SigKind::UnixCompress)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub kind: SigKind,
    /// First 16 bytes as spaced hex, for diagnostics.
    pub head: String,
    pub size: u64,
    pub name: String,
}

impl Signature {
    /// The sentence appended to a reader's error, as the workbench's `diagnostic()` did.
    pub fn diagnostic(&self, error: &str) -> String {
        let head = if self.head.is_empty() { "(empty)" } else { &self.head };
        format!("{error} Detected {} · {} bytes · first bytes {head}.", self.kind.label(), self.size)
    }
}

pub fn sniff(path: &Path) -> Result<Signature> {
    Ok(signature(&Input::open(path)?))
}

/// Port of `signature()`. Reads the first 512 bytes, and the first record of a record-oriented
/// transfer when the plain bytes show no javacore heading.
pub fn signature(input: &Input) -> Signature {
    let bytes = input.peek(0, 512);
    let kind = kind_of(bytes, || Records::of(input.bytes()).and_then(|mut r| r.next()).and_then(|r| r.ok()).map(|(at, n)| input.peek(at, n.min(512)).to_vec()));
    Signature { kind, head: head_hex(bytes), size: input.len(), name: input.name().to_string() }
}

/// [`signature`] when only the head of a file is at hand (a member inside a compressed
/// container). `total` is the member's full size when known. The result equals [`signature`]
/// whenever `head` holds at least the first 512 bytes, or the first record of a record transfer.
pub fn signature_of_head(head: &[u8], total: u64, name: &str) -> Signature {
    let bytes = &head[..head.len().min(512)];
    let kind = kind_of(bytes, || {
        Records::of_prefix(head, total).and_then(|mut r| r.next()).and_then(|r| r.ok()).map(|(at, n)| {
            let from = (at as usize).min(head.len());
            head[from..(from + n.min(512) as usize).min(head.len())].to_vec()
        })
    });
    Signature { kind, head: head_hex(bytes), size: total, name: name.to_string() }
}

fn head_hex(bytes: &[u8]) -> String {
    bytes.iter().take(16).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

/// The binary tests of `signature()`, in order, up to and including the Windows dumps.
/// `None` means the decision rests on the text tests that follow.
pub fn magic(bytes: &[u8]) -> Option<SigKind> {
    let at = |off: usize, pat: &[u8]| bytes.len() >= off + pat.len() && &bytes[off..off + pat.len()] == pat;
    // The workbench compares decoded text for some magics; its decoder drops a UTF-8 BOM.
    let text = utf8(&bytes[..bytes.len().min(512)]);
    let ebcdic = ebcdic_to_string(&bytes[..bytes.len().min(16)]);
    Some(if at(0, &[0x1f, 0x8b]) {
        SigKind::Gzip
    } else if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") {
        SigKind::Zip
    } else if at(0, &[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        SigKind::SevenZ
    } else if at(0, &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        SigKind::Xz
    } else if at(0, &[0x28, 0xb5, 0x2f, 0xfd]) {
        SigKind::Zstandard
    } else if at(0, b"BZh") {
        SigKind::Bzip2
    } else if at(0, &[0x1f, 0x9d]) {
        SigKind::UnixCompress
    } else if at(257, b"ustar") {
        SigKind::Tar
    } else if at(0, &[0, 18]) && at(2, b"portable heap dump") {
        SigKind::Phd
    } else if text.starts_with("JAVA PROFILE ") {
        SigKind::Hprof
    } else if at(0, &[0x7f, b'E', b'L', b'F']) {
        // ELF libraries and executables share the magic with process dumps. e_type
        // is at offset 16 for both ELF32 and ELF64, in the file's own byte order.
        let is_core = matches!(bytes.get(4), Some(1 | 2))
            && matches!((bytes.get(5), bytes.get(16..18)), (Some(1), Some([4, 0])) | (Some(2), Some([0, 4])));
        if is_core { SigKind::ElfCore } else { SigKind::Elf }
    } else if at(4, &[0x0f, 0xee, 0xdd, 0xb1]) || at(4, &[0x0f, 0xee, 0xdd, 0xb2]) {
        SigKind::AixCore
    } else if [0usize, 4, 8].iter().any(|&p| at(p, &[0xc4, 0xd9, 0xf1, 0x40]) || at(p, &[0xc4, 0xd9, 0xf2, 0x40])) {
        SigKind::Zos
    } else if text.starts_with("UTTH") || ebcdic.starts_with("UTTH") {
        SigKind::Snap
    } else if text.starts_with("MDMP") {
        SigKind::Minidump
    } else if text.starts_with("USERDUMP") || text.starts_with("PAGEDUMP") || text.starts_with("PAGEDU64") {
        SigKind::WindowsDump
    } else {
        return None;
    })
}

fn kind_of(bytes: &[u8], first_record: impl FnOnce() -> Option<Vec<u8>>) -> SigKind {
    if let Some(kind) = magic(bytes) {
        return kind;
    }
    let at = |off: usize, pat: &[u8]| bytes.len() >= off + pat.len() && &bytes[off..off + pat.len()] == pat;
    let text = utf8(bytes);
    let ebcdic = ebcdic_to_string(bytes);
    if is_html(&text) {
        SigKind::Html
    } else if javacore_heading(bytes) || first_record().is_some_and(|r| javacore_heading(&r)) {
        SigKind::JavacoreText
    } else if at(0, &[0xef, 0xbb, 0xbf]) || at(0, &[0xff, 0xfe]) || at(0, &[0xfe, 0xff]) || {
        let both = text + &ebcdic;
        ["0SECTION", "1TIDATETIME", "1CIJAVAVERSION"].iter().any(|t| both.contains(t))
    } {
        SigKind::Text
    } else {
        SigKind::Unknown
    }
}

/// `classifyName()`: the role a file name suggests, `phd`, `java`, `snap` or `core`. Unlike
/// [`DumpKind::from_name`] it never answers HPROF, which the workbench did not take by name.
pub fn classify_name(name: &str) -> Option<DumpKind> {
    DumpKind::from_name(name).filter(|k| *k != DumpKind::Hprof)
}

/// The workbench's role words, used in its messages ("contains 2 candidate phd files").
pub fn role_word(kind: DumpKind) -> &'static str {
    match kind {
        DumpKind::Phd | DumpKind::Hprof => "phd",
        DumpKind::Javacore => "java",
        DumpKind::Snap => "snap",
        DumpKind::Core => "core",
    }
}

fn is_html(text: &str) -> bool {
    let t = text.trim_start_matches(js_space).to_ascii_lowercase();
    t.starts_with("<!doctype html") || t.starts_with("<html")
}

/// A javacore opens with a section heading, possibly behind a BOM or carriage-control
/// character, in any of four encodings. Port of `matches` inside `hasJavacoreHeading`.
fn javacore_heading(bytes: &[u8]) -> bool {
    heading(&utf8(bytes))
        || heading(&ebcdic_to_string(bytes))
        || (bytes.contains(&0) && (heading(&Encoding::Utf16Le.decode(bytes)) || heading(&Encoding::Utf16Be.decode(bytes))))
}

/// `(?:^|[\r\n\u0085])[ \t﻿]*[+01-]?(?:0SECTION[ \t]+(?:TITLE\b|[A-Z0-9_]+[ \t]+subcomponent dump routine\b)|1TIFILENAME[ \t]+Javacore filename:)`
fn heading(text: &str) -> bool {
    let blank = |c: char| c == ' ' || c == '\t';
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let after_blanks = |s: &str| -> Option<String> {
        let t = s.trim_start_matches(blank);
        (t.len() < s.len()).then(|| t.to_string())
    };
    let pattern = |s: &str| -> bool {
        if let Some(rest) = s.strip_prefix("0SECTION").and_then(|r| after_blanks(r)) {
            if let Some(tail) = rest.strip_prefix("TITLE") {
                if !tail.starts_with(word) {
                    return true;
                }
            }
            let name_len = rest.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(rest.len());
            if name_len > 0 {
                if let Some(tail) = after_blanks(&rest[name_len..]).and_then(|t| t.strip_prefix("subcomponent dump routine").map(str::to_string)) {
                    if !tail.starts_with(word) {
                        return true;
                    }
                }
            }
        }
        s.strip_prefix("1TIFILENAME").and_then(|r| after_blanks(r)).is_some_and(|r| r.starts_with("Javacore filename:"))
    };
    text.split(['\r', '\n', '\u{85}']).any(|line| {
        let line = line.trim_start_matches(|c: char| blank(c) || c == '\u{feff}');
        pattern(line) || (line.starts_with(['+', '0', '1', '-']) && pattern(&line[1..]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(bytes: &[u8]) -> SigKind {
        signature(&Input::from_vec("f", bytes.to_vec(), 0)).kind
    }

    #[test]
    fn magic_numbers() {
        assert_eq!(kind(&[0x1f, 0x8b, 8, 0]), SigKind::Gzip);
        assert_eq!(kind(b"PK\x03\x04rest"), SigKind::Zip);
        assert_eq!(kind(b"JAVA PROFILE 1.0.2\0"), SigKind::Hprof);
        assert_eq!(kind(b"\x7fELF\x02\x01"), SigKind::Elf);
        assert_eq!(kind(b"UTTH\0\0\0\0"), SigKind::Snap);
        assert_eq!(kind(&[0xe4, 0xe3, 0xe3, 0xc8, 0, 0]), SigKind::Snap, "EBCDIC UTTH");
        let mut phd = vec![0, 18];
        phd.extend_from_slice(b"portable heap dump");
        phd.extend_from_slice(&[0, 0, 0, 6]);
        assert_eq!(kind(&phd), SigKind::Phd);
        assert_eq!(kind(b"\x00\x01\x02\x03"), SigKind::Unknown);
        assert_eq!(kind(b""), SigKind::Unknown);
    }

    #[test]
    fn javacore_headings() {
        assert_eq!(kind(b"0SECTION       TITLE subcomponent dump routine\nNULL\n"), SigKind::JavacoreText);
        assert_eq!(kind(b"\xef\xbb\xbf0SECTION       TITLE subcomponent dump routine\n"), SigKind::JavacoreText);
        assert_eq!(kind(b"NULL\r\n1TIFILENAME    Javacore filename:    /tmp/javacore.txt\r\n"), SigKind::JavacoreText);
        // ASA carriage control in column one.
        assert_eq!(kind(b"10SECTION       TITLE subcomponent dump routine\n"), SigKind::JavacoreText);
        let utf16: Vec<u8> = "0SECTION       TITLE subcomponent dump routine\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(kind(&utf16), SigKind::JavacoreText);
        assert_eq!(kind(b"just some notes\n1TIDATETIME mentioned in passing\n"), SigKind::Text);
        assert_eq!(kind(b"0SECTIONTITLE\n"), SigKind::Text);
        assert_eq!(kind(b"<!DOCTYPE html><html>"), SigKind::Html);
    }

    #[test]
    fn diagnostic_wording() {
        let sig = signature(&Input::from_vec("x.phd", vec![0xde, 0xad], 0));
        assert_eq!(sig.diagnostic("Nope."), "Nope. Detected unknown · 2 bytes · first bytes de ad.");
    }
}
