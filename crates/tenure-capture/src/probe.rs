//! [`FileIdentity`] from bounded reads.
//!
//! The watcher calls this for every stable file. It must be quick on a multi-gigabyte core on a
//! network share, so it reads the first 256 KiB and a little of the tail, never the body.
//! Anything expensive (a core's JVM PID from J9RAS, a javacore's thread list) belongs to the run.
//!
//! A container (gzip, ZIP, tar, nested) is peeked into with [`containers::peek`]: every member
//! that is a dump becomes its own identity, at a virtual path inside the archive
//! (`capture.zip/folder/javacore.txt`) with the wrappers named in `containers`. A gzip file's
//! content keeps the file's own path. Because one archive can hold a whole dump event,
//! [`probe_all`] returns every identity; [`probe`] keeps the one-file answer for callers that
//! want it.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use tenure_core::{Arrival, Completeness, DumpKind, FileIdentity, Stamp};

use crate::containers::{self, PeekOptions};
use crate::error::{CaptureError, Result};
use crate::input::Input;
use crate::javacore::{each_java_line_in_head, has_javacore_records, process_id, strip_through, tagged};
use crate::sniff::{classify_name, signature_of_head, SigKind};
use crate::snap::header_in_head;
use crate::text::{java_text_encoding_of, js_trim};

/// How much of the head of a file the probe may read.
pub const PROBE_BYTES: u64 = 256 * 1024;
/// Most bytes inflated while peeking into one compressed container.
pub const PEEK_BUDGET: u64 = 16 << 20;
/// Most bytes of ELF notes read for the process id.
const NOTE_BYTES: u64 = 16 << 20;

/// Identify a file, or `None` when it is nothing Tenure analyses. For an archive holding
/// several dumps this is its heap dump (else its first dump); use [`probe_all`] for all.
pub fn probe(path: &Path, arrival: Arrival) -> Result<Option<FileIdentity>> {
    let all = probe_all(path, arrival)?;
    let heap = all.iter().position(|id| id.kind.is_heap()).unwrap_or(0);
    Ok(all.into_iter().nth(heap))
}

/// Every dump a file is or holds. Empty when it is nothing Tenure analyses.
///
/// Errors are for files that look like dumps but cannot be read: an archive whose directory is
/// missing, or a dump compressed with 7z/XZ/bzip2/Zstandard/compress, with the workbench's
/// diagnostic.
pub fn probe_all(path: &Path, arrival: Arrival) -> Result<Vec<FileIdentity>> {
    let mut file = crate::snapshot::source(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() { return Ok(Vec::new()); }
    let total = meta.len();
    let modified = meta.modified().ok().and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut head = Vec::new();
    (&mut file).take(PROBE_BYTES).read_to_end(&mut head)?;
    let input = Input::from_vec(name, head, modified);
    let sig = signature_of_head(input.bytes(), total, input.name());
    if sig.kind.is_unsupported_container() {
        if classify_name(input.name()).is_some() {
            let message = format!(
                "Detected {} compression in {}. Extract the original member locally and select it again.",
                sig.kind.label(),
                input.name()
            );
            return Err(CaptureError::Format(sig.diagnostic(&message)));
        }
        return Ok(Vec::new());
    }
    if !sig.kind.is_container() {
        let Some(kind) = kind_for(sig.kind, input.name(), input.peek(0, PROBE_BYTES), total) else { return Ok(Vec::new()) };
        let mut id = FileIdentity::new(path, kind, arrival);
        id.size = total;
        id.modified = input.modified();
        let head = input.peek(0, PROBE_BYTES);
        let tail_len = total.min(4096);
        file.seek(SeekFrom::Start(total - tail_len))?;
        let mut tail = Vec::new();
        (&mut file).take(tail_len).read_to_end(&mut tail)?;
        fill(&mut id, head, total, Some(&tail), None);
        if sig.kind == SigKind::ElfCore && id.pid.is_none() && id.external.is_some() {
            let pid = elf_pid_from(head, total, |at, width, le| {
                let mut number = [0; 8];
                let dest = &mut number[..width as usize];
                if let Some(bytes) = usize::try_from(at).ok().and_then(|i| head.get(i..i.checked_add(dest.len())?)) {
                    dest.copy_from_slice(bytes);
                } else {
                    file.seek(SeekFrom::Start(at)).ok()?;
                    file.read_exact(dest).ok()?;
                }
                Some(crate::input::read_uint(dest, le))
            });
            id.pid = pid.filter(|v| id.external.is_some_and(|stamp| stamp.pid == *v));
        }
        return Ok(vec![id]);
    }

    let listing = containers::peek(path, &PeekOptions { head: PROBE_BYTES as usize, budget: PEEK_BUDGET })?;
    if !listing.complete {
        log::info!("{}: listing stopped after {} members; the rest is read when a run opens it", path.display(), listing.members.len());
    }
    let mut out = Vec::new();
    let mut problems = Vec::new();
    for m in &listing.members {
        let total = m.size.unwrap_or(m.head.len() as u64);
        let Some(kind) = kind_for(m.signature.kind, &m.name, &m.head, total) else {
            if let Some(p) = &m.problem {
                if classify_name(&m.name).is_some() {
                    problems.push(m.signature.diagnostic(p));
                }
            }
            continue;
        };
        let mut id = FileIdentity::new(m.virtual_path(), kind, arrival);
        id.external = Stamp::parse(&m.name).or(id.external);
        id.size = m.size.unwrap_or(meta.len());
        id.modified = input.modified();
        id.containers = m.containers.iter().map(|k| k.label().to_string()).collect();
        fill(&mut id, &m.head, total, m.tail.as_deref(), m.input.as_ref());
        if let Some(p) = &m.problem {
            id.completeness = Completeness::Truncated(p.clone());
        }
        out.push(id);
    }
    if out.is_empty() {
        if let Some(p) = problems.into_iter().next() {
            return Err(CaptureError::Format(p));
        }
    }
    Ok(out)
}

/// A name can select a text reader to try. Its contents must also match that reader.
fn kind_for(sig: SigKind, name: &str, head: &[u8], total: u64) -> Option<DumpKind> {
    if let Some(kind) = sig.dump_kind() {
        return Some(kind);
    }
    match (sig, DumpKind::from_name(name)) {
        (SigKind::Text | SigKind::Unknown, Some(DumpKind::Javacore)) if has_javacore_records(head, total) => Some(DumpKind::Javacore),
        (SigKind::Text | SigKind::Unknown, Some(DumpKind::Snap)) if snap_like(head, total) => Some(DumpKind::Snap),
        _ => None,
    }
}

/// `snapInput` would accept it: a UTTH header inside records, or formatted trace headings.
fn snap_like(head: &[u8], total: u64) -> bool {
    if header_in_head(head, total).is_some() {
        return true;
    }
    let text = java_text_encoding_of(head).decode(&head[..head.len().min(65_536)]).to_ascii_lowercase();
    text.contains("trace summary") || text.contains("trace formatted data")
}

/// Facts from the head (and tail, and the whole mapping when there is one).
fn fill(id: &mut FileIdentity, head: &[u8], total: u64, tail: Option<&[u8]>, full: Option<&Input>) {
    match id.kind {
        DumpKind::Phd => probe_phd(head, tail, id),
        DumpKind::Javacore => probe_javacore(head, total, tail, id),
        DumpKind::Hprof => probe_hprof(head, id),
        DumpKind::Core => probe_core(head, full, id),
        DumpKind::Snap => probe_snap(head, total, id),
    }
}

/// PHD header: UTF "portable heap dump", u32 version, u32 flags, tag 1, then header tags until 2.
fn probe_phd(head: &[u8], tail: Option<&[u8]>, id: &mut FileIdentity) {
    let input = Input::from_vec("", head.to_vec(), 0);
    let mut header = || -> Result<Option<String>> {
        let mut at = 2 + 18;
        let _version = input.u32(at, false)?;
        let flags = input.u32(at + 4, false)?;
        at += 8;
        id.pointer_bytes = Some(if flags & 1 != 0 { 8 } else { 4 });
        if input.u8(at)? != 1 {
            return Ok(None);
        }
        at += 1;
        let mut build = None;
        loop {
            let tag = input.u8(at)?;
            at += 1;
            match tag {
                2 => break,
                1 | 3 => at += 8,
                4 => {
                    let n = input.u16(at, false)? as u64;
                    build = Some(String::from_utf8_lossy(input.at(at + 2, n)?).into_owned());
                    at += 2 + n;
                }
                _ => return Ok(build),
            }
        }
        Ok(build)
    };
    if let Ok(Some(build)) = header() {
        id.build = Some(build);
    }
    // The record stream ends with tag 3.
    id.completeness = match tail {
        Some([.., 3]) => Completeness::Complete,
        Some(_) => Completeness::Truncated("The heap dump does not end with its end-of-dump record.".to_string()),
        None => Completeness::Unknown,
    };
}

/// The javacore's own account of itself, through the same line reader as the run, so RDW/BDW
/// and fixed-length transfers in any encoding are read too.
fn probe_javacore(head: &[u8], total: u64, tail: Option<&[u8]>, id: &mut FileIdentity) {
    let encoding = java_text_encoding_of(head);
    let _ = each_java_line_in_head(head, total, encoding, |s| {
        let value = |tag: &str| tagged(s, tag).map(|r| js_trim(r).to_string());
        if let Some(v) = value("1CIJAVAVERSION") {
            id.build = Some(v);
        } else if tagged(s, "1CIPROCESSID").is_some() {
            // "Process ID: 3576 (0xDF8)"
            id.pid = u32::try_from(process_id(s)).ok().filter(|&p| p != 0);
        } else if tagged(s, "1TIFILENAME").is_some() {
            // "Javacore filename:    /opt/.../javacore.20200804.025944.3576.0004.txt"
            id.internal = Stamp::parse(strip_through(s, "filename:", true));
        } else if tagged(s, "1TIDATETIME").is_some() {
            id.capture_text = Some(strip_through(s, "Date:", false).to_string());
        } else if let Some(v) = value("1TISIGINFO") {
            id.event = Some(v);
        }
    });
    id.completeness = match tail {
        Some(tail) if encoding.decode(tail).contains("END OF DUMP") => Completeness::Complete,
        Some(_) => Completeness::Truncated("The javacore has no END OF DUMP line.".to_string()),
        None => Completeness::Unknown,
    };
}

fn probe_hprof(head: &[u8], id: &mut FileIdentity) {
    // "JAVA PROFILE 1.0.x\0", u32 identifier size, u64 timestamp.
    let head = &head[..head.len().min(40)];
    if let Some(nul) = head.iter().position(|&b| b == 0) {
        if let Some(w) = head.get(nul + 1..nul + 5) {
            let width = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
            if width == 4 || width == 8 {
                id.pointer_bytes = Some(width as u8);
            }
        }
    }
}

/// Service level and pointer width from the UTTH header.
fn probe_snap(head: &[u8], total: u64, id: &mut FileIdentity) {
    if let Some(h) = header_in_head(head, total) {
        if !h.build.is_empty() {
            id.build = Some(h.build);
        }
        if h.width == 4 || h.width == 8 {
            id.pointer_bytes = Some(h.width as u8);
        }
    }
}

fn probe_core(head: &[u8], full: Option<&Input>, id: &mut FileIdentity) {
    if head.starts_with(&[0x7f, b'E', b'L', b'F']) && head.len() >= 5 {
        id.pointer_bytes = match head[4] {
            1 => Some(4),
            2 => Some(8),
            _ => None,
        };
        let owned;
        let input = match full {
            Some(input) => input,
            None => {
                owned = Input::from_vec("", head.to_vec(), 0);
                &owned
            }
        };
        // The process note names the process that was dumped. A JVM that forks before
        // dumping writes another PID there, so it may only confirm the file's own stamp; a
        // differing PID is left to the run, which asks the user (as the workbench did).
        if let Some(pid) = elf_process_id(input) {
            if id.external.is_some_and(|s| s.pid == pid) {
                id.pid = Some(pid);
            }
        }
    } else if head.len() >= 8 && (head[4..8] == [0x0f, 0xee, 0xdd, 0xb1] || head[4..8] == [0x0f, 0xee, 0xdd, 0xb2]) {
        // aixCore: 64-bit when the header says so (version 0x0feeddb2 or flag bit at 0x420).
        let flag = head.get(0x420..0x424).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) & 1 == 1).unwrap_or(false);
        id.pointer_bytes = Some(if head[7] == 0xb2 || flag { 8 } else { 4 });
    }
    // The JVM PID inside the core (J9RAS) is found during the run.
}

/// The process id in an ELF core's `NT_PRPSINFO` note, as `readCore` reads it: 64-bit cores of
/// x86-64, AArch64, PowerPC and s390 only, last note wins. Reads the program headers and at
/// most 16 MiB of notes.
pub fn elf_process_id(input: &Input) -> Option<u32> {
    elf_pid_from(input.peek(0, 64), input.len(), |at, width, le| input.uint(at, width, le).ok())
}

fn elf_pid_from(b: &[u8], length: u64, mut number: impl FnMut(u64, u8, bool) -> Option<u64>) -> Option<u32> {
    if b.len() < 20 || b[..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }
    let (cls, order) = (b[4], b[5]);
    if !(1..=2).contains(&cls) || !(1..=2).contains(&order) {
        return None;
    }
    let (is64, le) = (cls == 2, order == 1);
    let width = if is64 { 8 } else { 4 };
    let mut n = |at: u64, w: u8| number(at, w, le);
    if n(16, 2)? != 4 {
        return None; // not ET_CORE
    }
    let ph = n(if is64 { 32 } else { 28 }, width)?;
    let stride = n(if is64 { 54 } else { 42 }, 2)?;
    let mut count = n(if is64 { 56 } else { 44 }, 2)?;
    if count == 65_535 {
        let section = n(if is64 { 40 } else { 32 }, width)?;
        count = n(section.checked_add(if is64 { 44 } else { 28 })?, 4)?;
    }
    if stride < if is64 { 56 } else { 32 } || ph.checked_add(count.checked_mul(stride)?)? > length || count > NOTE_BYTES / stride {
        return None;
    }
    let machine = n(18, 2)?;
    if !is64 || ![62, 183, 21, 22].contains(&machine) {
        return None;
    }
    let mut pid = None;
    let mut budget = NOTE_BYTES;
    for i in 0..count {
        let p = ph + i * stride;
        if n(p, 4)? != 4 {
            continue;
        }
        let (off, len) = (n(p + 8, 8)?, n(p + 32, 8)?);
        let end = off.saturating_add(len.min(budget)).min(length);
        budget = budget.saturating_sub(len);
        let mut j = off;
        while end.saturating_sub(j) >= 12 {
            let (namesz, descsz, kind) = (n(j, 4)?, n(j + 4, 4)?, n(j + 8, 4)?);
            let desc = j + 12 + namesz.div_ceil(4) * 4;
            let next = desc + descsz.div_ceil(4) * 4;
            if next > end {
                break;
            }
            if kind == 3 && namesz == 5 && descsz >= 32 && n(j + 12, 4)? == crate::input::read_uint(b"CORE", le) {
                pid = n(desc + 24, 4).map(|v| v as u32);
            }
            j = next;
        }
        if budget == 0 {
            break;
        }
    }
    pid
}

#[cfg(test)]
#[path = "../../../test-support/fixtures.rs"]
mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().write_all(bytes).unwrap();
        path
    }

    const JAVACORE: &str = "0SECTION       TITLE subcomponent dump routine\n\
        1TISIGINFO     Dump Event \"systhrow\" (00040000) Detail \"java/lang/OutOfMemoryError\" received\n\
        1TIDATETIME    Date: 2020/08/04 at 02:59:44:123\n\
        1TIFILENAME    Javacore filename:    /opt/was/javacore.20200804.025944.3576.0004.txt\n\
        1CIJAVAVERSION JRE 1.8.0 Linux amd64-64 (build 8.0.6.11)\n\
        1CIPROCESSID   Process ID: 3576 (0xDF8)\n\
        NULL           ------- END OF DUMP -------\n";

    #[test]
    fn javacore_identity_comes_from_inside_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "server1.txt", JAVACORE.as_bytes());
        let id = probe(&path, Arrival::Existing).unwrap().unwrap();
        assert_eq!(id.kind, DumpKind::Javacore);
        assert_eq!(id.external, None);
        assert_eq!(id.internal.unwrap().pid, 3576);
        assert_eq!(id.pid, Some(3576));
        assert_eq!(id.build.as_deref(), Some("JRE 1.8.0 Linux amd64-64 (build 8.0.6.11)"));
        assert!(id.event.unwrap().contains("OutOfMemoryError"));
        assert_eq!(id.capture_text.as_deref(), Some("2020/08/04 at 02:59:44:123"));
        assert_eq!(id.completeness, Completeness::Complete);
    }

    #[test]
    fn record_oriented_javacore() {
        // EBCDIC in RDW records: no line ends anywhere.
        let ebcdic = |c: char| (0..=255u8).find(|&b| crate::text::ebcdic_to_string(&[b]).starts_with(c)).unwrap();
        let mut bytes = Vec::new();
        for line in JAVACORE.lines() {
            let rec: Vec<u8> = line.chars().map(ebcdic).collect();
            bytes.extend([((rec.len() + 4) >> 8) as u8, (rec.len() + 4) as u8, 0, 0]);
            bytes.extend(rec);
        }
        let dir = tempfile::tempdir().unwrap();
        let id = probe(&write(dir.path(), "javacore.20200804.025944.3576.0004.txt", &bytes), Arrival::Existing).unwrap().unwrap();
        assert_eq!(id.kind, DumpKind::Javacore);
        assert_eq!(id.pid, Some(3576));
        assert_eq!(id.internal.unwrap().pid, 3576);
        assert_eq!(id.completeness, Completeness::Complete);
    }

    #[test]
    fn unrelated_files_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        assert!(probe(&write(dir.path(), "notes.txt", b"shopping list\n"), Arrival::Existing).unwrap().is_none());
        assert!(probe(&write(dir.path(), "photo.jpg", &[0xff, 0xd8, 0xff, 0xe0]), Arrival::Existing).unwrap().is_none());
        assert!(probe(&write(dir.path(), "empty.phd", b""), Arrival::Existing).unwrap().is_none());
        assert!(probe(&write(dir.path(), "backup.xz", &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0, 0]), Arrival::Existing).unwrap().is_none());
    }

    fn elf_header(class: u8, order: u8, file_type: u16) -> [u8; 64] {
        let mut header = [0; 64];
        header[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', class, order, 1]);
        header[16..18].copy_from_slice(&if order == 2 { file_type.to_be_bytes() } else { file_type.to_le_bytes() });
        header
    }

    #[test]
    fn discovery_requires_elf_core_type_in_the_declared_byte_order() {
        let dir = tempfile::tempdir().unwrap();
        for class in [1, 2] {
            for order in [1, 2] {
                for file_type in [1, 2, 3, 4] {
                    let path = write(dir.path(), "renamed.bin", &elf_header(class, order, file_type));
                    let kind = probe(&path, Arrival::Existing).unwrap().map(|id| id.kind);
                    assert_eq!(kind, (file_type == 4).then_some(DumpKind::Core), "class {class}, order {order}, type {file_type}");
                }
            }
        }
        for header in [&elf_header(0, 1, 4)[..], &elf_header(2, 0, 4)[..], &elf_header(2, 1, 4)[..17]] {
            assert!(probe(&write(dir.path(), "core.dmp", header), Arrival::Existing).unwrap().is_none());
        }
    }

    #[test]
    fn mixed_archive_only_emits_recognized_dump_members() {
        let dir = tempfile::tempdir().unwrap();
        let bom_text = b"\xef\xbb\xbfPackage information\r\n";
        let duplicate_tag = b"1TIDATETIME Date: first\n1TIDATETIME Date: second\n";
        let dump = phd_bytes();
        let entries: &[(&str, &[u8])] = &[
            ("package/info.txt", bom_text),
            ("package/notes.txt", duplicate_tag),
            ("package/Snap.trc", bom_text),
            ("package/classic-level.armv8.node", &elf_header(2, 1, 3)),
            ("tools/vhusbdarmpi4", &elf_header(1, 1, 2)),
            ("incident/info.txt", JAVACORE.as_bytes()),
            ("incident/renamed.bin", &dump),
            ("incident/headerless.txt", b"1CIPROCESSID Process ID: 4242\n1CIJAVAVERSION JRE 8\n"),
        ];
        let path = write(dir.path(), "download.zip", &zip(entries));
        let ids = probe_all(&path, Arrival::Existing).unwrap();
        let members: Vec<_> = ids.iter().map(|id| (id.path.strip_prefix(&path).unwrap(), id.kind)).collect();
        assert_eq!(members, [(Path::new("incident/info.txt"), DumpKind::Javacore),
                             (Path::new("incident/renamed.bin"), DumpKind::Phd),
                             (Path::new("incident/headerless.txt"), DumpKind::Javacore)]);
    }

    #[test]
    fn compressed_dumps_that_cannot_be_opened_say_so() {
        let dir = tempfile::tempdir().unwrap();
        let err = probe(&write(dir.path(), "heapdump.20200804.025944.3576.0002.phd.7z", &[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0, 4]), Arrival::Existing).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Detected 7z compression in heapdump.20200804.025944.3576.0002.phd.7z. Extract the original member locally and select it again. \
             Detected 7z · 8 bytes · first bytes 37 7a bc af 27 1c 00 04."
        );
    }

    fn phd_bytes() -> Vec<u8> {
        let mut b = vec![0, 18];
        b.extend_from_slice(b"portable heap dump");
        b.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 5, 1, 4, 0, 7]);
        b.extend_from_slice(b"JRE 1.8");
        b.extend_from_slice(&[2, 2, 3]);
        b
    }

    /// A stored ZIP, written by hand: local headers, central directory, end record.
    fn zip(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in members {
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let off = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend(crc.sum().to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend([0, 0]);
            out.extend(name.as_bytes());
            out.extend(*data);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend(crc.sum().to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0; 12]);
            central.extend(off.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let dir_at = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0, 0, 0, 0]);
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(dir_at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn an_archive_yields_one_identity_per_dump() {
        let dir = tempfile::tempdir().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(JAVACORE.as_bytes()).unwrap();
        let archive = zip(&[
            ("event/heapdump.20200804.025944.3576.0002.phd", &phd_bytes()),
            ("event/javacore.20200804.025944.3576.0004.txt.gz", &gz.finish().unwrap()),
            ("event/readme.md", b"notes"),
        ]);
        let path = write(dir.path(), "incident.zip", &archive);
        let ids = probe_all(&path, Arrival::Existing).unwrap();
        assert_eq!(ids.len(), 2, "the readme is not a dump");
        let phd = &ids[0];
        assert_eq!((phd.kind, phd.containers.clone()), (DumpKind::Phd, vec!["ZIP".to_string()]));
        assert_eq!(phd.path, path.join("event").join("heapdump.20200804.025944.3576.0002.phd"));
        assert_eq!(phd.external.unwrap().pid, 3576);
        assert_eq!(phd.build.as_deref(), Some("JRE 1.8"));
        assert_eq!(phd.completeness, Completeness::Complete);
        let jc = &ids[1];
        assert_eq!((jc.kind, jc.containers.clone()), (DumpKind::Javacore, vec!["ZIP".to_string(), "gzip".to_string()]));
        assert_eq!(jc.pid, Some(3576));
        assert_eq!(jc.size, JAVACORE.len() as u64);
        assert_eq!(jc.completeness, Completeness::Complete, "small members are read to the end");
        assert_eq!(probe(&path, Arrival::Existing).unwrap().unwrap().kind, DumpKind::Phd);
        assert_eq!(containers::locate(&jc.path).unwrap().virtual_path(), jc.path);
    }

    #[test]
    fn a_gzip_file_keeps_its_own_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&phd_bytes()).unwrap();
        let path = write(dir.path(), "heapdump.20200804.025944.3576.0002.phd.gz", &gz.finish().unwrap());
        let ids = probe_all(&path, Arrival::Existing).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].path, path);
        assert_eq!(ids[0].containers, ["gzip"]);
        assert_eq!(ids[0].pointer_bytes, Some(8), "flags 5 has the 64-bit bit");
    }

    #[test]
    fn elf_process_note() {
        // 64-bit little-endian x86-64 core with one PT_NOTE holding NT_PRPSINFO (pid 4242).
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(b"\x7fELF");
        b[4] = 2;
        b[5] = 1;
        b[16..18].copy_from_slice(&4u16.to_le_bytes());
        b[18..20].copy_from_slice(&62u16.to_le_bytes());
        b[32..40].copy_from_slice(&64u64.to_le_bytes());
        b[54..56].copy_from_slice(&56u16.to_le_bytes());
        b[56..58].copy_from_slice(&1u16.to_le_bytes());
        let mut ph = vec![0u8; 56];
        ph[..4].copy_from_slice(&4u32.to_le_bytes());
        ph[8..16].copy_from_slice(&120u64.to_le_bytes());
        let mut note = Vec::new();
        note.extend(5u32.to_le_bytes());
        note.extend(136u32.to_le_bytes());
        note.extend(3u32.to_le_bytes());
        note.extend(b"CORE\0\0\0\0");
        let mut desc = vec![0u8; 136];
        desc[24..28].copy_from_slice(&4242u32.to_le_bytes());
        note.extend(desc);
        ph[32..40].copy_from_slice(&(note.len() as u64).to_le_bytes());
        b.extend(ph);
        b.extend(note);
        assert_eq!(elf_process_id(&Input::from_vec("core", b.clone(), 0)), Some(4242));
        let dir = tempfile::tempdir().unwrap();
        let id = probe(&write(dir.path(), "core.20200804.025942.4242.0001.dmp", &b), Arrival::Existing).unwrap().unwrap();
        assert_eq!((id.kind, id.pointer_bytes, id.pid), (DumpKind::Core, Some(8), Some(4242)));
        let forked = probe(&write(dir.path(), "core.20200804.025942.3576.0001.dmp", &b), Arrival::Existing).unwrap().unwrap();
        assert_eq!(forked.pid, None, "a forked process's PID is not the JVM's");
    }

    #[test]
    #[ignore = "requires the external workbench capture corpus"]
    fn probe_workbench_captures() {
        let work = super::fixtures::root();
        let root = work.join("browser-test/capture");
        let phd = root.join("heapdump.20261204.101333.82225.0001.phd");
        let id = probe(&phd, Arrival::Existing).unwrap().unwrap();
        assert_eq!(id.kind, DumpKind::Phd);
        assert_eq!(id.external.unwrap().pid, 82225);
        assert_eq!(id.completeness, Completeness::Complete);
        assert!(id.build.is_some());
        let jc = probe(&root.join("javacore.20261204.101333.82225.0002.txt"), Arrival::Existing).unwrap().unwrap();
        assert_eq!(jc.kind, DumpKind::Javacore);
        assert_eq!(jc.pid, Some(82225));
        assert_eq!(jc.build, id.build, "PHD and javacore record the same build string");
        let snap = probe(&root.join("Snap.20261204.101333.82225.0003.trc"), Arrival::Existing).unwrap().unwrap();
        assert_eq!(snap.kind, DumpKind::Snap);
        assert_eq!(snap.build, id.build, "and so does the Snap's service level");
        assert_eq!(snap.pointer_bytes, Some(8));

        let fixtures = work.join("revision-test/fixtures");
        for (dir, encoding_note) in [("RDW", "RDW"), ("VB", "VB"), ("FB", "FB"), ("UTF16LE", "UTF-16LE"), ("UTF16BE", "UTF-16BE")] {
            let p = fixtures.join(dir).join("javacore.20261204.101333.82225.0002.txt");
            let jc = probe(&p, Arrival::Existing).unwrap().unwrap();
            assert_eq!((jc.kind, jc.pid), (DumpKind::Javacore, Some(82225)), "{encoding_note}");
            assert_eq!(jc.build, id.build, "{encoding_note}");
        }
        for dir in ["RDW", "formatted", "gzip-hidden"] {
            let p = fixtures.join(dir).join("Snap.20261204.101333.82225.0003.trc");
            assert_eq!(probe(&p, Arrival::Existing).unwrap().unwrap().kind, DumpKind::Snap, "{dir}");
        }
        for archive in ["capture.zip", "capture.tar.gz"] {
            let p = fixtures.join(archive);
            let ids = probe_all(&p, Arrival::Existing).unwrap();
            let kinds: Vec<_> = ids.iter().map(|i| i.kind).collect();
            assert_eq!(kinds, [DumpKind::Javacore, DumpKind::Snap, DumpKind::Phd], "{archive}");
            assert!(ids.iter().all(|i| i.external.unwrap().pid == 82225 && i.path.starts_with(&p)), "{archive}");
            assert_eq!(ids[1].build, id.build, "{archive}");
        }
        let wrong = fixtures.join("wrong.trc");
        let err = probe(&wrong, Arrival::Existing).unwrap_err().to_string();
        assert!(err.contains("XZ") && err.contains("first bytes"), "{err}");
        for (dir, width) in [("AIX", Some(8)), ("zOS", None)] {
            let p = fixtures.join(dir).join("core.20200101.120000.123.0002.dmp");
            let core = probe(&p, Arrival::Existing).unwrap().unwrap();
            assert_eq!((core.kind, core.pointer_bytes), (DumpKind::Core, width), "{dir}");
        }
    }
}
