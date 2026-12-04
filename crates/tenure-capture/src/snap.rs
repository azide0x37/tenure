//! The Snap trace reader. Port of `snapInput` (formats.js) and `readSnap` (companions.js).
//!
//! A Snap gives context only: the JVM build, the pointer width, and the name of every thread
//! that owned a trace buffer. It arrives as a binary UTTH file (ASCII or EBCDIC headers, either
//! byte order), as the same file wrapped in z/OS RDW/BDW records, or already formatted to text
//! by the trace formatter. Trace points are not decoded (DESIGN.md §9).

use std::borrow::Cow;

use tenure_core::report::SnapSummary;

use crate::error::{CaptureError, Result};
use crate::input::{read_uint, Input};
use crate::javacore::{each_java_line, OrderedMap};
use crate::sniff::{magic, SigKind};
use crate::text::{ebcdic_to_string, java_text_encoding, js_space, js_trim, utf8, Records};

/// What `readSnap` / `snapInput` returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Snap {
    pub name: String,
    /// Text from the trace formatter rather than a binary trace.
    pub formatted: bool,
    /// UTTH header version; `None` for a formatted trace (the workbench showed "formatted").
    pub version: Option<u32>,
    /// Service level from the UTSS section, e.g. `JRE 1.8.0 Linux amd64-64 (build 8.0.6.11 …)`.
    pub build: String,
    /// Pointer width in bytes from the UTTS section; `None` for a formatted trace.
    pub width: Option<u32>,
    /// Whole trace buffers after the header.
    pub buffers: u64,
    /// Bytes of a final partial buffer, which is ignored; `None` for a formatted trace.
    pub trailing: Option<u64>,
    /// VM thread id (`0x…`, lower case) → thread name, in first-seen order.
    pub names: OrderedMap<String, String>,
    /// First 100 non-empty lines of formatted trace data.
    pub lines: Vec<String>,
}

/// UTTH header facts, enough for the probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapHeader {
    pub version: u32,
    pub build: String,
    pub width: u32,
    /// Header length; trace buffers follow.
    pub size: u64,
    pub block: u64,
    pub ebcdic: bool,
    pub little_endian: bool,
}

impl Snap {
    /// Read a Snap in any of its forms. Port of `snapInput`.
    pub fn read(input: &Input) -> Result<Snap> {
        if magic(input.peek(0, 512)) == Some(SigKind::Snap) {
            return read_binary(&View::Plain(input), input.name());
        }
        if let Some(records) = Records::of(input.bytes()) {
            let joined = View::joined(input, records.collect::<std::result::Result<Vec<_>, _>>().map_err(CaptureError::Format)?);
            if magic(&joined.read(0, joined.len().min(512))?) == Some(SigKind::Snap) {
                return read_binary(&joined, input.name());
            }
        }
        let encoding = java_text_encoding(input);
        let peek = encoding.decode(input.peek(0, 65_536));
        if contains_ci(&peek, "Trace Summary") || contains_ci(&peek, "Trace Formatted Data") {
            let mut names = OrderedMap::default();
            let mut lines = Vec::new();
            let (mut thread_list, mut formatted) = (false, false);
            each_java_line(input, encoding, |s| {
                if starts_ci(s, "Active threads") {
                    thread_list = true;
                    return;
                }
                if starts_ci(s, "Trace Formatted Data") {
                    thread_list = false;
                    formatted = true;
                    return;
                }
                if thread_list {
                    if let Some((id, name)) = thread_line(s) {
                        names.insert(id, name.to_string());
                    }
                }
                if formatted && lines.len() < 100 && !s.is_empty() {
                    lines.push(s.to_string());
                }
            })?;
            return Ok(Snap {
                name: input.name().to_string(),
                formatted: true,
                version: None,
                build: String::new(),
                width: None,
                buffers: 0,
                trailing: None,
                names,
                lines,
            });
        }
        Err(CaptureError::format("No UTTH binary trace header or formatted JVM Snap summary."))
    }

    pub fn open(path: &std::path::Path) -> Result<Snap> {
        Snap::read(&Input::open(path)?)
    }

    pub fn summary(&self) -> SnapSummary {
        SnapSummary {
            name: self.name.clone(),
            build: self.build.clone(),
            formatted: self.formatted,
            buffers: self.buffers,
            threads: self.names.iter().map(|(id, name)| (id.clone(), name.clone())).collect(),
            lines: self.lines.clone(),
        }
    }
}

/// The UTTH header from the first bytes of a file of `total` bytes, plain or RDW-wrapped.
/// `None` when the bytes are not a binary Snap or the header lies beyond `head`.
pub fn header_in_head(head: &[u8], total: u64) -> Option<SnapHeader> {
    let input = Input::from_vec("", head.to_vec(), 0);
    if magic(head) == Some(SigKind::Snap) {
        return header(&View::Plain(&input), total).ok();
    }
    let records: Vec<_> = Records::of_prefix(head, total)?.map_while(|r| r.ok()).collect();
    let joined = View::joined(&input, records);
    // The joined length of the whole file is unknown; the header check needs only its own size.
    header(&joined, u64::MAX).ok().filter(|_| magic(&joined.read(0, joined.len().min(512)).unwrap_or_default()) == Some(SigKind::Snap))
}

/// Random access over the trace bytes: the file itself, or the data of its records laid end
/// to end (`new Blob(slices)` in the workbench, without copying).
enum View<'a> {
    Plain(&'a Input),
    Joined { input: &'a Input, records: Vec<(u64, u64)>, starts: Vec<u64>, len: u64 },
}

impl<'a> View<'a> {
    fn joined(input: &'a Input, records: Vec<(u64, u64)>) -> View<'a> {
        let mut starts = Vec::with_capacity(records.len());
        let mut len = 0;
        for &(_, n) in &records {
            starts.push(len);
            len += n;
        }
        View::Joined { input, records, starts, len }
    }

    fn len(&self) -> u64 {
        match self {
            View::Plain(input) => input.len(),
            View::Joined { len, .. } => *len,
        }
    }

    fn read(&self, at: u64, n: u64) -> Result<Cow<'a, [u8]>> {
        match self {
            View::Plain(input) => Ok(Cow::Borrowed(input.at(at, n)?)),
            View::Joined { input, records, starts, len } => {
                if at.checked_add(n).is_none_or(|end| end > *len) {
                    return Err(CaptureError::Truncated { offset: at });
                }
                let mut out = Vec::with_capacity(n as usize);
                let mut i = starts.partition_point(|&s| s <= at).saturating_sub(1);
                let mut pos = at;
                while (out.len() as u64) < n {
                    let (phys, rlen) = records[i];
                    let within = pos - starts[i];
                    let take = (rlen - within).min(n - out.len() as u64);
                    out.extend_from_slice(input.at(phys + within, take)?);
                    pos += take;
                    i += 1;
                }
                Ok(Cow::Owned(out))
            }
        }
    }

    fn uint(&self, at: u64, width: u8, le: bool) -> Result<u64> {
        Ok(read_uint(&self.read(at, width as u64)?, le))
    }
}

fn text(bytes: &[u8], ebcdic: bool) -> String {
    if ebcdic {
        ebcdic_to_string(bytes)
    } else {
        utf8(bytes)
    }
}

/// The header part of `readSnap`. `file_size` bounds the header length check.
fn header(b: &View<'_>, file_size: u64) -> Result<SnapHeader> {
    let sig = b.read(0, 4)?;
    let ebcdic = ebcdic_to_string(&sig) == "UTTH";
    if text(&sig, ebcdic) != "UTTH" {
        return Err(CaptureError::format("Unrecognized Snap trace header."));
    }
    let endian = b.uint(20, 4, false)?;
    let le = endian == 0x7856_3412;
    if !le && endian != 0x1234_5678 {
        return Err(CaptureError::format(
            "UTTH is present, but its byte-order signature is invalid. Check that the Snap was transferred in binary mode.",
        ));
    }
    let n = |at: u64| b.uint(at, 4, le);
    let (size, version, block, tr, svc) = (n(4)?, n(8)? as u32, n(16)?, n(24)?, n(28)?);
    if size < 44 || size > file_size || block < 64 {
        return Err(CaptureError::format("Invalid Snap header lengths."));
    }
    let section = |at: u64, name: &str, min: u64| -> Result<u64> {
        if at < 44 || at + min > size || text(&b.read(at, 4)?, ebcdic) != name {
            return Err(CaptureError::format(format!("Invalid Snap {name} section.")));
        }
        let len = n(at + 4)?;
        if len < min || at + len > size {
            return Err(CaptureError::format(format!("Truncated Snap {name} section.")));
        }
        Ok(len)
    };
    section(tr, "UTTS", 44)?;
    let service = section(svc, "UTSS", 16)?;
    let build = js_trim(text(&b.read(svc + 16, service - 16)?, ebcdic).split('\0').next().unwrap_or("")).to_string();
    let width = n(tr + 40)? as u32;
    Ok(SnapHeader { version, build, width, size, block, ebcdic, little_endian: le })
}

/// Port of `readSnap`.
fn read_binary(b: &View<'_>, name: &str) -> Result<Snap> {
    let file_size = b.len();
    let h = header(b, file_size)?;
    let le = h.little_endian;
    let count = (file_size - h.size) / h.block;
    let mut names = OrderedMap::default();
    for i in 0..count {
        let at = h.size + h.block * i;
        let first = b.uint(at + 56, 4, le)?;
        if first < 64 || first > h.block {
            return Err(CaptureError::format(format!("Invalid Snap buffer at {at}")));
        }
        let id = format!("0x{:x}", b.uint(at + 32, 8, le)?);
        let thread = text(&b.read(at + 64, first - 64)?, h.ebcdic).split('\0').next().unwrap_or("").to_string();
        names.insert(id, thread);
    }
    Ok(Snap {
        name: name.to_string(),
        formatted: false,
        version: Some(h.version),
        build: h.build,
        width: Some(h.width),
        buffers: count,
        trailing: Some((file_size - h.size) % h.block),
        names,
        lines: Vec::new(),
    })
}

fn starts_ci(s: &str, pat: &str) -> bool {
    s.len() >= pat.len() && s.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
}

fn contains_ci(s: &str, pat: &str) -> bool {
    s.as_bytes().windows(pat.len()).any(|w| w.eq_ignore_ascii_case(pat.as_bytes()))
}

/// `/^(0x[0-9a-f]+)\s+(.+)$/i` → (normalised id, name).
fn thread_line(s: &str) -> Option<(String, &str)> {
    let b = s.as_bytes();
    if b.len() < 3 || b[0] != b'0' || !(b[1] == b'x' || b[1] == b'X') {
        return None;
    }
    let n = b[2..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
    if n == 0 {
        return None;
    }
    let after = &s[2 + n..];
    let rest = after.trim_start_matches(js_space);
    if rest.len() == after.len() || rest.is_empty() || rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let digits = s[2..2 + n].trim_start_matches('0').to_ascii_lowercase();
    let id = if digits.is_empty() { "0x0".to_string() } else { format!("0x{digits}") };
    Some((id, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal little-endian UTTH file with two 128-byte buffers and a partial third.
    fn utth(ebcdic: bool) -> Vec<u8> {
        let enc = |s: &str| -> Vec<u8> {
            if ebcdic {
                s.chars().map(|c| (0..=255u8).find(|&b| ebcdic_to_string(&[b]).starts_with(c)).unwrap()).collect()
            } else {
                s.as_bytes().to_vec()
            }
        };
        let size = 0x80u32;
        let mut h = vec![0u8; size as usize];
        h[0..4].copy_from_slice(&enc("UTTH"));
        h[4..8].copy_from_slice(&size.to_le_bytes());
        h[8..12].copy_from_slice(&5u32.to_le_bytes());
        h[16..20].copy_from_slice(&128u32.to_le_bytes());
        h[20..24].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        h[24..28].copy_from_slice(&0x30u32.to_le_bytes());
        h[28..32].copy_from_slice(&0x60u32.to_le_bytes());
        h[0x30..0x34].copy_from_slice(&enc("UTTS"));
        h[0x34..0x38].copy_from_slice(&0x30u32.to_le_bytes());
        h[0x58..0x5c].copy_from_slice(&8u32.to_le_bytes());
        h[0x60..0x64].copy_from_slice(&enc("UTSS"));
        h[0x64..0x68].copy_from_slice(&0x20u32.to_le_bytes());
        h[0x70..0x77].copy_from_slice(&enc("JRE 1.8"));
        for (i, name) in ["main", "GC Slave"].iter().enumerate() {
            let mut buf = vec![0u8; 128];
            buf[32..40].copy_from_slice(&(0x1000u64 + i as u64).to_le_bytes());
            buf[56..60].copy_from_slice(&(64 + name.len() as u32 + 1).to_le_bytes());
            buf[64..64 + name.len()].copy_from_slice(&enc(name));
            h.extend(buf);
        }
        h.extend([0u8; 10]);
        h
    }

    #[test]
    fn binary_ascii_and_ebcdic() {
        for ebcdic in [false, true] {
            let snap = Snap::read(&Input::from_vec("Snap.trc", utth(ebcdic), 0)).unwrap();
            assert_eq!((snap.version, snap.width, snap.buffers, snap.trailing), (Some(5), Some(8), 2, Some(10)));
            assert_eq!(snap.build, "JRE 1.8");
            assert_eq!(snap.names.get(&"0x1001".to_string()).map(String::as_str), Some("GC Slave"));
            let head = header_in_head(&utth(ebcdic)[..200], 400).unwrap();
            assert_eq!((head.build.as_str(), head.width), ("JRE 1.8", 8));
        }
    }

    #[test]
    fn rdw_wrapped_binary() {
        let bytes = utth(false);
        let mut rdw = Vec::new();
        for chunk in bytes.chunks(100) {
            rdw.extend([0, (chunk.len() + 4) as u8, 0, 0]);
            rdw.extend(chunk);
        }
        let snap = Snap::read(&Input::from_vec("Snap.trc", rdw.clone(), 0)).unwrap();
        assert_eq!(snap.names.len(), 2);
        assert_eq!(header_in_head(&rdw[..300], rdw.len() as u64).unwrap().width, 8);
    }

    #[test]
    fn formatted_text() {
        let text = "Trace Summary\nActive threads\n0x00001234 main\n0x10   GC Slave\nTrace Formatted Data\n\n12:00:00 main text\n";
        let snap = Snap::read(&Input::from_vec("Snap.trc", text.as_bytes().to_vec(), 0)).unwrap();
        assert!(snap.formatted);
        assert_eq!(snap.names.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), [("0x1234", "main"), ("0x10", "GC Slave")]);
        assert_eq!(snap.lines, ["12:00:00 main text"]);
        let err = Snap::read(&Input::from_vec("Snap.trc", b"nothing here".to_vec(), 0)).unwrap_err();
        assert_eq!(err.to_string(), "No UTTH binary trace header or formatted JVM Snap summary.");
    }

    #[test]
    fn byte_order_is_checked() {
        let mut bytes = utth(false);
        bytes[20] = 0;
        let err = Snap::read(&Input::from_vec("Snap.trc", bytes, 0)).unwrap_err();
        assert!(err.to_string().contains("binary mode"));
    }
}
