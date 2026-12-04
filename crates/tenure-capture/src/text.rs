//! Text decoding shared by the sniffer, the probe, the javacore and the Snap readers.
//!
//! Port of `EBCDIC1047`, `decoded`, `javaTextEncoding` and `variableRecords` in the workbench's
//! `formats.js` and `companions.js`. The line/record iterator (`eachJavaLine`) lives with the
//! javacore reader.
//!
//! The workbench's regular expressions use JavaScript's idea of whitespace (`\s`, `trim`), which
//! differs from Rust's in two places that matter here: U+0085 (the EBCDIC newline) is not
//! JavaScript whitespace, and U+FEFF (a byte-order mark) is. [`js_space`] and [`js_trim`] keep
//! the port faithful.

use crate::input::Input;

/// IBM-1047 (z/OS Open Systems Latin-1) to Unicode, one code unit per byte.
const EBCDIC1047: [u16; 256] = [
    0x00, 0x01, 0x02, 0x03, 0x9c, 0x09, 0x86, 0x7f, 0x97, 0x8d, 0x8e, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x9d, 0x85, 0x08, 0x87, 0x18, 0x19, 0x92, 0x8f, 0x1c, 0x1d, 0x1e, 0x1f,
    0x80, 0x81, 0x82, 0x83, 0x84, 0x0a, 0x17, 0x1b, 0x88, 0x89, 0x8a, 0x8b, 0x8c, 0x05, 0x06, 0x07,
    0x90, 0x91, 0x16, 0x93, 0x94, 0x95, 0x96, 0x04, 0x98, 0x99, 0x9a, 0x9b, 0x14, 0x15, 0x9e, 0x1a,
    0x20, 0xa0, 0xe2, 0xe4, 0xe0, 0xe1, 0xe3, 0xe5, 0xe7, 0xf1, 0xa2, 0x2e, 0x3c, 0x28, 0x2b, 0x7c,
    0x26, 0xe9, 0xea, 0xeb, 0xe8, 0xed, 0xee, 0xef, 0xec, 0xdf, 0x21, 0x24, 0x2a, 0x29, 0x3b, 0x5e,
    0x2d, 0x2f, 0xc2, 0xc4, 0xc0, 0xc1, 0xc3, 0xc5, 0xc7, 0xd1, 0xa6, 0x2c, 0x25, 0x5f, 0x3e, 0x3f,
    0xf8, 0xc9, 0xca, 0xcb, 0xc8, 0xcd, 0xce, 0xcf, 0xcc, 0x60, 0x3a, 0x23, 0x40, 0x27, 0x3d, 0x22,
    0xd8, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0xab, 0xbb, 0xf0, 0xfd, 0xfe, 0xb1,
    0xb0, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72, 0xaa, 0xba, 0xe6, 0xb8, 0xc6, 0xa4,
    0xb5, 0x7e, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0xa1, 0xbf, 0xd0, 0x5b, 0xde, 0xae,
    0xac, 0xa3, 0xa5, 0xb7, 0xa9, 0xa7, 0xb6, 0xbc, 0xbd, 0xbe, 0xdd, 0xa8, 0xaf, 0x5d, 0xb4, 0xd7,
    0x7b, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0xad, 0xf4, 0xf6, 0xf2, 0xf3, 0xf5,
    0x7d, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f, 0x50, 0x51, 0x52, 0xb9, 0xfb, 0xfc, 0xf9, 0xfa, 0xff,
    0x5c, 0xf7, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0xb2, 0xd4, 0xd6, 0xd2, 0xd3, 0xd5,
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0xb3, 0xdb, 0xdc, 0xd9, 0xda, 0x9f,
];

pub fn ebcdic_to_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from_u32(EBCDIC1047[b as usize] as u32).unwrap_or('\u{fffd}')).collect()
}

/// UTF-8 as the workbench's shared `TextDecoder` reads it: malformed sequences become U+FFFD
/// and a leading byte-order mark is dropped.
pub fn utf8(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(bytes));
    s.into_owned()
}

/// JavaScript's `\s`: WhiteSpace and LineTerminator.
pub fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// Encodings a javacore or formatted trace can arrive in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Ibm1047,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    /// The workbench's labels, shown in the Evidence view.
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Ibm1047 => "IBM-1047",
            Encoding::Utf16Le => "utf-16le",
            Encoding::Utf16Be => "utf-16be",
        }
    }

    pub fn is_utf16(self) -> bool {
        matches!(self, Encoding::Utf16Le | Encoding::Utf16Be)
    }

    /// One complete decode, as `new TextDecoder(enc).decode(bytes)`: malformed sequences and a
    /// dangling odd byte become U+FFFD, and a leading byte-order mark is dropped.
    pub fn decode(self, bytes: &[u8]) -> String {
        match self {
            Encoding::Utf8 => utf8(bytes),
            Encoding::Ibm1047 => ebcdic_to_string(bytes),
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let le = self == Encoding::Utf16Le;
                let units = bytes.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) });
                let mut s: String = char::decode_utf16(units).map(|r| r.unwrap_or('\u{fffd}')).collect();
                if bytes.len() % 2 == 1 {
                    s.push('\u{fffd}');
                }
                match s.strip_prefix('\u{feff}') {
                    Some(rest) => rest.to_string(),
                    None => s,
                }
            }
        }
    }
}

/// Pick the encoding under which the first 128 KiB shows the most javacore tags.
/// Port of `javaTextEncoding`.
pub fn java_text_encoding(input: &Input) -> Encoding {
    java_text_encoding_of(input.peek(0, 131_072))
}

/// [`java_text_encoding`] over bytes already in hand (the head of a container member).
pub fn java_text_encoding_of(head: &[u8]) -> Encoding {
    let bytes = &head[..head.len().min(131_072)];
    if bytes.starts_with(&[0xff, 0xfe]) {
        return Encoding::Utf16Le;
    }
    if bytes.starts_with(&[0xfe, 0xff]) {
        return Encoding::Utf16Be;
    }
    let mut best = (Encoding::Utf8, 0usize);
    for enc in [Encoding::Utf8, Encoding::Ibm1047, Encoding::Utf16Le, Encoding::Utf16Be] {
        let score = count_markers(&enc.decode(bytes));
        if score > best.1 {
            best = (enc, score);
        }
    }
    best.0
}

const TAGS: [&str; 5] = ["0SECTION", "1TISIGINFO", "1TIDATETIME", "1CIJAVAVERSION", "3XMTHREADINFO"];
const HEADINGS: [&str; 2] = ["Trace Summary", "Trace Formatted Data"];

/// `/0SECTION\s|1TISIGINFO\s|1TIDATETIME\s|1CIJAVAVERSION\s|3XMTHREADINFO\s|Trace Summary|Trace Formatted Data/g`
fn count_markers(text: &str) -> usize {
    let mut n = 0;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let hit = TAGS
            .iter()
            .find(|t| rest.starts_with(**t) && rest[t.len()..].starts_with(js_space))
            .map(|t| t.len() + rest[t.len()..].chars().next().map_or(0, char::len_utf8))
            .or_else(|| HEADINGS.iter().find(|h| rest.starts_with(**h)).map(|h| h.len()));
        match hit {
            Some(len) => {
                n += 1;
                at += len;
            }
            None => at += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    n
}

/// One logical record of a z/OS variable-length transfer: (offset of data, length of data).
pub type Record = (u64, u64);

/// z/OS transfers may keep record descriptor words (RDW) or block descriptor words (BDW).
///
/// Port of `variableRecords`. Detection looks only at the first record or block, as the
/// workbench's generator did; iteration is lazy and reports the first bad descriptor.
#[derive(Debug, Clone)]
pub struct Records<'a> {
    bytes: &'a [u8],
    /// Stop quietly at the end of `bytes` instead of reporting a cut record: used when `bytes`
    /// is only the head of a longer file.
    prefix: bool,
    blocked: bool,
    p: u64,
    /// Inside a block: next record offset and the block's end.
    inner: Option<(u64, u64)>,
    failed: bool,
}

/// RDW word at `p` within `end`: its length, or 0 when it is not one.
fn word(bytes: &[u8], p: u64, end: u64) -> u64 {
    if p + 4 > end || p + 4 > bytes.len() as u64 {
        return 0;
    }
    let i = p as usize;
    let n = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u64;
    let zero = bytes[i + 2] == 0 && bytes[i + 3] == 0;
    if n >= 4 && p + n <= end && zero {
        n
    } else {
        0
    }
}

impl<'a> Records<'a> {
    /// Records of a whole file, or `None` when it does not start like a record transfer.
    pub fn of(bytes: &'a [u8]) -> Option<Records<'a>> {
        Self::detect(bytes, bytes.len() as u64, false)
    }

    /// Records within the first bytes of a file of `total` bytes. A record cut by the end of
    /// `head` ends the iteration without an error.
    pub fn of_prefix(head: &'a [u8], total: u64) -> Option<Records<'a>> {
        Self::detect(head, total, true)
    }

    fn detect(bytes: &'a [u8], total: u64, prefix: bool) -> Option<Records<'a>> {
        // In prefix mode a descriptor may point past the bytes we hold; bound by the file.
        let end = if prefix { total } else { bytes.len() as u64 };
        let first = word_within(bytes, 0, end, prefix);
        if first == 0 {
            return None;
        }
        if first != total {
            let second_visible = first + 4 <= bytes.len() as u64;
            if (second_visible || !prefix) && word_within(bytes, first, end, prefix) == 0 {
                return None;
            }
        }
        let blocked = word_within(bytes, 4, first, prefix) != 0 && {
            let mut p = 4;
            let mut ok = true;
            while p < first {
                if prefix && p + 4 > bytes.len() as u64 {
                    break; // the rest of the block is beyond the head; assume it continues
                }
                let n = word_within(bytes, p, first, prefix);
                if n == 0 {
                    ok = false;
                    break;
                }
                p += n;
            }
            ok && (p == first || (prefix && p < first))
        };
        Some(Records { bytes, prefix, blocked, p: 0, inner: None, failed: false })
    }

    /// The file is a sequence of blocks, each holding several records (VB / BDW).
    pub fn blocked(&self) -> bool {
        self.blocked
    }

    fn end(&self) -> u64 {
        self.bytes.len() as u64
    }
}

/// `word`, where in prefix mode a descriptor that reaches past the bytes held still counts.
fn word_within(bytes: &[u8], p: u64, end: u64, prefix: bool) -> u64 {
    if !prefix {
        return word(bytes, p, end);
    }
    if p + 4 > bytes.len() as u64 {
        return 0;
    }
    let i = p as usize;
    let n = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u64;
    if n >= 4 && p + n <= end && bytes[i + 2] == 0 && bytes[i + 3] == 0 {
        n
    } else {
        0
    }
}

impl Iterator for Records<'_> {
    type Item = Result<Record, String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let size = self.end();
        loop {
            if let Some((i, block_end)) = self.inner {
                if i < block_end {
                    if self.prefix && (i + 4 > size || block_end > size) {
                        // The block runs past the head: hand out what is complete.
                        let k = word_within(self.bytes, i, block_end, true);
                        if k == 0 || i + k > size {
                            self.failed = true;
                            return None;
                        }
                        self.inner = Some((i + k, block_end));
                        return Some(Ok((i + 4, k - 4)));
                    }
                    let k = word(self.bytes, i, block_end);
                    if k == 0 {
                        self.failed = true;
                        return Some(Err(format!("Invalid variable-blocked record at {i}")));
                    }
                    self.inner = Some((i + k, block_end));
                    return Some(Ok((i + 4, k - 4)));
                }
                self.inner = None;
            }
            let p = self.p;
            if p >= size {
                return None;
            }
            let n = if self.prefix { word_within(self.bytes, p, u64::MAX, true) } else { word(self.bytes, p, size) };
            if n == 0 {
                self.failed = true;
                if self.prefix {
                    return None;
                }
                return Some(Err(format!("Invalid mainframe record at file offset {p}")));
            }
            self.p = p + n;
            if self.blocked {
                self.inner = Some((p + 4, p + n));
                continue;
            }
            if self.prefix && p + n > size {
                self.failed = true;
                return None;
            }
            return Some(Ok((p + 4, n - 4)));
        }
    }
}

/// Every record of a variable-length transfer, validated eagerly, or `None` when the file is
/// not one. The error string names the first bad descriptor.
pub fn variable_records(input: &Input) -> Option<Result<Vec<Record>, String>> {
    Records::of(input.bytes()).map(|records| records.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebcdic_round_trip_of_a_tag() {
        // "0SECTION" in IBM-1047.
        let bytes = [0xf0, 0xe2, 0xc5, 0xc3, 0xe3, 0xc9, 0xd6, 0xd5];
        assert_eq!(ebcdic_to_string(&bytes), "0SECTION");
        assert_eq!(ebcdic_to_string(&[0xe4, 0xe3, 0xe3, 0xc8]), "UTTH");
    }

    #[test]
    fn encoding_is_scored_by_tags() {
        let text = "0SECTION       TITLE subcomponent dump routine\n1TISIGINFO     Dump Event\n1TIDATETIME    Date: 2020/08/04\n";
        assert_eq!(java_text_encoding(&Input::from_vec("a", text.as_bytes().to_vec(), 0)), Encoding::Utf8);
        let le: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(java_text_encoding(&Input::from_vec("a", le, 0)), Encoding::Utf16Le);
        let be: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        assert_eq!(java_text_encoding(&Input::from_vec("a", be, 0)), Encoding::Utf16Be);
    }

    #[test]
    fn decoding_follows_text_decoder() {
        assert_eq!(utf8(b"\xef\xbb\xbfabc"), "abc");
        assert_eq!(Encoding::Utf16Le.decode(&[0xff, 0xfe, b'a', 0, b'b']), "a\u{fffd}");
        assert_eq!(js_trim("\u{feff} x \u{a0}"), "x");
        assert_eq!(js_trim("\u{85}x"), "\u{85}x", "NEL is not JavaScript whitespace");
    }

    #[test]
    fn rdw_records() {
        // Two records: "AB" and "C".
        let bytes = vec![0, 6, 0, 0, b'A', b'B', 0, 5, 0, 0, b'C'];
        let records = variable_records(&Input::from_vec("r", bytes.clone(), 0)).unwrap().unwrap();
        assert_eq!(records, vec![(4, 2), (10, 1)]);
        assert!(variable_records(&Input::from_vec("r", b"plain text\n".to_vec(), 0)).is_none());
        // The head of a longer file: the cut second record ends the iteration quietly.
        let head = &bytes[..8];
        let records: Vec<_> = Records::of_prefix(head, 11).unwrap().collect();
        assert_eq!(records, vec![Ok((4, 2))]);
        // A bad descriptor after a good record is reported where it is.
        let mut bad = bytes.clone();
        bad.extend([0, 9, 0, 0]);
        let records: Vec<_> = Records::of(&bad).unwrap().collect();
        assert_eq!(records, vec![Ok((4, 2)), Ok((10, 1)), Err("Invalid mainframe record at file offset 11".to_string())]);
    }

    #[test]
    fn blocked_records() {
        // One block of 13 bytes holding "AB" and "C".
        let bytes = vec![0, 15, 0, 0, 0, 6, 0, 0, b'A', b'B', 0, 5, 0, 0, b'C'];
        let records: Vec<_> = Records::of(&bytes).unwrap().collect();
        assert_eq!(records, vec![Ok((8, 2)), Ok((14, 1))]);
    }
}
