//! The javacore reader: sections, threads, class loaders. Port of `eachJavaLine` (formats.js)
//! and `readJavacore` (companions.js).
//!
//! A javacore reaches Tenure in one of four encodings and three framings: ordinary lines,
//! fixed-length records (z/OS FB, no line ends at all), or RDW/BDW variable records. Everything
//! downstream sees the same cleaned logical lines. The file is read through its mapping one line
//! at a time; only the parsed threads and loaders are kept.
//!
//! The workbench parsed lines with regular expressions; each is reproduced by hand below with
//! its original pattern quoted, including the backtracking choices that decide which `.` or
//! quote a group ends at, so the result is the same object the workbench built. The joins
//! against the PHD (`joinThreads`, `joinLoaders`) live in [`crate::join`].

use std::collections::HashMap;
use std::hash::Hash;

use tenure_core::report::{JavacoreSummary, ThreadRow};

use crate::error::{CaptureError, Result};
use crate::input::Input;
use crate::text::{java_text_encoding, java_text_encoding_of, js_space, js_trim, Encoding, Records};

/// A map that iterates in first-insertion order and keeps an entry's position when its value
/// is replaced, like a JavaScript `Map`. The joins iterate these in the workbench's order.
#[derive(Debug, Clone)]
pub struct OrderedMap<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

impl<K: PartialEq, V: PartialEq> PartialEq for OrderedMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl<K: Hash + Eq + Clone, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        OrderedMap { entries: Vec::new(), index: HashMap::new() }
    }
}

impl<K: Hash + Eq + Clone, V> OrderedMap<K, V> {
    pub fn insert(&mut self, key: K, value: V) {
        match self.index.get(&key) {
            Some(&i) => self.entries[i].1 = value,
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, value));
            }
        }
    }
    pub fn get(&self, key: &K) -> Option<&V> {
        self.index.get(key).map(|&i| &self.entries[i].1)
    }
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.index.get(key).map(|&i| &mut self.entries[i].1)
    }
    pub fn contains_key(&self, key: &K) -> bool {
        self.index.contains_key(key)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }
}

/// One `4XESTACKTRACE` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The line after the tag and `at`, trimmed: `java/lang/Object.wait(Native Method)`.
    pub raw: String,
    /// Declaring class in internal form (`java/lang/Object`).
    pub cls: String,
    pub method: String,
    /// `App.java`, or empty.
    pub file: String,
    /// Source line; `-3` for a native method and `-1` when unknown, as in HPROF stack frames.
    pub line: i64,
}

/// One `3XMTHREADINFO` record and the stack that follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// `(unnamed)` when the line carries no quoted name.
    pub name: String,
    /// `J9VMThread` address as lower-case hex (`0x1234500`), or empty.
    pub vm: String,
    /// `java/lang/Thread` object address; 0 when the javacore records none.
    pub id: u64,
    /// `R`, `CW`, `P`, … or empty.
    pub state: String,
    pub frames: Vec<Frame>,
}

/// Everything `readJavacore` returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Javacore {
    pub name: String,
    pub encoding: Encoding,
    /// `1CIPROCESSID`, 0 when absent.
    pub pid: u64,
    /// `1CIJAVAVERSION`.
    pub build: String,
    /// The file name the JVM wrote (`1TIFILENAME`), with its directory.
    pub internal: String,
    /// `1TIDATETIME` after `Date:`.
    pub date: String,
    /// `1TISIGINFO`.
    pub event: String,
    /// One record per thread after de-duplication (a thread listed twice keeps its longer
    /// stack), in the workbench's order.
    pub threads: Vec<Thread>,
    /// `java/lang/Thread` address → index into `threads`. Iteration order is the workbench's
    /// `byObject` order, which `joinThreads` follows when it numbers thread roots.
    pub by_object: OrderedMap<u64, usize>,
    /// Class loader object address → loader class name (`2CLTEXTCLLOAD`).
    pub loaders: OrderedMap<u64, String>,
    /// Class name → loader addresses that list it (`3CLTEXTCLASS`), in first-seen order.
    pub class_loaders: OrderedMap<String, Vec<u64>>,
}

impl Javacore {
    /// Read a whole javacore. Port of `readJavacore`.
    pub fn read(input: &Input) -> Result<Javacore> {
        let encoding = java_text_encoding(input);
        let mut parser = Parser::new(input.name(), encoding);
        each_java_line(input, encoding, |s| parser.line(s))?;
        parser.finish()
    }

    pub fn open(path: &std::path::Path) -> Result<Javacore> {
        Javacore::read(&Input::open(path)?)
    }

    pub fn thread_by_object(&self, id: u64) -> Option<&Thread> {
        self.by_object.get(&id).map(|&i| &self.threads[i])
    }

    /// The thread table as the interface shows it before any join: no row is joined yet.
    pub fn summary(&self) -> JavacoreSummary {
        JavacoreSummary {
            name: self.name.clone(),
            date: self.date.clone(),
            event: self.event.clone(),
            build: self.build.clone(),
            encoding: self.encoding.label().to_string(),
            threads: self
                .threads
                .iter()
                .map(|t| ThreadRow {
                    name: t.name.clone(),
                    state: t.state.clone(),
                    object_id: (t.id != 0).then_some(t.id),
                    joined: false,
                    frames: t.frames.iter().map(|f| f.raw.clone()).collect(),
                    snap_name: None,
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// eachJavaLine

/// `pending.length > 4*WINDOW`: a "line" this long means the transfer lost its line ends.
const MAX_LINE_UNITS: usize = 4 << 20;

/// Visit every logical line of a javacore or formatted trace, cleaned of carriage control and
/// trailing blanks. Port of `eachJavaLine`.
pub fn each_java_line(input: &Input, encoding: Encoding, visit: impl FnMut(&str)) -> Result<()> {
    lines(input.bytes(), input.len(), false, encoding, visit)
}

/// [`each_java_line`] over the first bytes of a longer file, for the probe. A record or line
/// cut by the end of `head` is dropped or passed as it stands; nothing past it is read.
pub fn each_java_line_in_head(head: &[u8], total: u64, encoding: Encoding, visit: impl FnMut(&str)) -> Result<()> {
    lines(head, total, true, encoding, visit)
}

fn lines(bytes: &[u8], total: u64, prefix: bool, enc: Encoding, mut visit: impl FnMut(&str)) -> Result<()> {
    let records = if prefix { Records::of_prefix(bytes, total) } else { Records::of(bytes) };
    if let Some(records) = records {
        for record in records {
            let (at, n) = record.map_err(CaptureError::Format)?;
            let (at, n) = (at as usize, n as usize);
            visit(clean(&enc.decode(&bytes[at..(at + n).min(bytes.len())])));
        }
        return Ok(());
    }
    // Infer a fixed logical record length only when the same width explains repeated tags.
    let peek = enc.decode(&bytes[..bytes.len().min(131_072)]);
    if !peek.contains(['\r', '\n', '\u{85}']) {
        let starts = fixed_tag_offsets(&peek);
        let unit = starts.windows(2).fold(0, |g, w| gcd(g, w[1] - w[0]));
        if starts.len() >= 4 && (64..=8192).contains(&unit) {
            let stride = unit * if enc.is_utf16() { 2 } else { 1 };
            for chunk in bytes.chunks(stride) {
                visit(clean(&enc.decode(chunk)));
            }
            return Ok(());
        }
    }
    split_lines(bytes, enc, &mut visit)
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// UTF-16 offsets of `/(?:[0-9]SECTION|[1-9](?:TI|CI|XM|ST|XE|CL|LK)[A-Z0-9_]{2,}|NULL)\s/g`.
fn fixed_tag_offsets(text: &str) -> Vec<usize> {
    let chars: Vec<char> = text.chars().collect();
    let mut units = Vec::with_capacity(chars.len() + 1);
    let mut u = 0;
    for c in &chars {
        units.push(u);
        u += c.len_utf16();
    }
    let at = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| chars.get(i + k) == Some(&c));
    let space = |i: usize| chars.get(i).is_some_and(|&c| js_space(c));
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut len = 0;
        if c.is_ascii_digit() && at(i + 1, "SECTION") && space(i + 8) {
            len = 9;
        } else if ('1'..='9').contains(&c) && ["TI", "CI", "XM", "ST", "XE", "CL", "LK"].iter().any(|p| at(i + 1, p)) {
            let mut j = i + 3;
            while chars.get(j).is_some_and(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
                j += 1;
            }
            if j - (i + 3) >= 2 && space(j) {
                len = j + 1 - i;
            }
        }
        if len == 0 && at(i, "NULL") && space(i + 4) {
            len = 5;
        }
        if len > 0 {
            out.push(units[i]);
            i += len;
        } else {
            i += 1;
        }
    }
    out
}

/// `split(/\r\n|[\r\n\u0085]/)` over the whole file, without decoding it in one piece. The
/// separators are single code units in every supported encoding, so splitting before decoding
/// gives the same lines.
fn split_lines(bytes: &[u8], enc: Encoding, visit: &mut impl FnMut(&str)) -> Result<()> {
    let too_long = || CaptureError::format("Text has no supported line or record boundaries. Preserve line endings or logical records in the transfer.");
    let unit = if enc.is_utf16() { 2 } else { 1 };
    let le = enc == Encoding::Utf16Le;
    let code = |i: usize| -> u32 {
        match enc {
            Encoding::Utf8 | Encoding::Ibm1047 => bytes[i] as u32,
            _ if le => u16::from_le_bytes([bytes[i], bytes[i + 1]]) as u32,
            _ => u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32,
        }
    };
    let (cr, lf, nel) = match enc {
        Encoding::Ibm1047 => (0x0d, 0x25, 0x15),
        _ => (0x0d, 0x0a, 0x85),
    };
    let even = bytes.len() - bytes.len() % unit;
    let mut start = 0;
    let mut i = 0;
    while i < even {
        let c = code(i);
        // UTF-8 writes NEL as C2 85.
        let sep = if c == cr && i + unit < even && code(i + unit) == lf {
            2 * unit
        } else if c == cr || c == lf || (c == nel && enc != Encoding::Utf8) {
            unit
        } else if enc == Encoding::Utf8 && c == 0xc2 && bytes.get(i + 1) == Some(&0x85) {
            2
        } else {
            0
        };
        if sep > 0 {
            if (i - start) / unit > MAX_LINE_UNITS {
                return Err(too_long());
            }
            visit(clean(&enc.decode(&bytes[start..i])));
            i += sep;
            start = i;
        } else {
            i += unit;
        }
    }
    if start < bytes.len() {
        if (bytes.len() - start) / unit > MAX_LINE_UNITS {
            return Err(too_long());
        }
        visit(clean(&enc.decode(&bytes[start..])));
    }
    Ok(())
}

/// `s.replace(/^[\s\u0000﻿]*(?:[+01-](?=[0-9](?:SECTION|[A-Z]{2})))?/,"").trimEnd()`:
/// leading blanks, NULs and BOMs, then an ASA carriage-control character in front of a tag.
fn clean(s: &str) -> &str {
    let s = s.trim_start_matches(|c: char| js_space(c) || c == '\0');
    let mut chars = s.chars();
    let s = match chars.next() {
        Some('+' | '0' | '1' | '-') => {
            let rest = chars.as_str();
            let mut r = rest.chars();
            let tagged = r.next().is_some_and(|c| c.is_ascii_digit()) && {
                let after = r.as_str();
                after.starts_with("SECTION") || {
                    let mut t = after.chars();
                    t.next().is_some_and(|c| c.is_ascii_uppercase()) && t.next().is_some_and(|c| c.is_ascii_uppercase())
                }
            };
            if tagged {
                rest
            } else {
                s
            }
        }
        _ => s,
    };
    s.trim_end_matches(js_space)
}

// ---------------------------------------------------------------------------------------------
// readJavacore

struct Parser {
    jc: Javacore,
    /// Every `3XMTHREADINFO` record before de-duplication.
    all: Vec<Thread>,
    evidence: JavacoreEvidence,
    in_threads: bool,
    /// Index into `all` of the thread whose stack is being read.
    thread: Option<usize>,
    loader: Option<u64>,
}

const SEEN: [&str; 5] = ["1TISIGINFO", "1TIDATETIME", "1CIPROCESSID", "1CIJAVAVERSION", "3XMTHREADINFO"];

#[derive(Default)]
struct JavacoreEvidence {
    section: bool,
    tags: [bool; SEEN.len()],
}

impl JavacoreEvidence {
    fn observe(&mut self, line: &str) {
        self.section |= tagged(line, "0SECTION").is_some();
        for (seen, tag) in self.tags.iter_mut().zip(SEEN) {
            if tagged(line, tag).is_some() {
                *seen = true;
            }
        }
    }

    fn recognized(&self) -> bool {
        self.section || self.tags.iter().filter(|&&seen| seen).count() >= 2
    }
}

/// Apply the reader's record rules before registering an ambiguously named text file.
pub(crate) fn has_javacore_records(head: &[u8], total: u64) -> bool {
    let mut evidence = JavacoreEvidence::default();
    each_java_line_in_head(head, total, java_text_encoding_of(head), |line| evidence.observe(line)).is_ok()
        && evidence.recognized()
}

/// `^TAG\s`
pub(crate) fn tagged<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    s.strip_prefix(tag).filter(|r| r.starts_with(js_space))
}

/// `.` in a JavaScript regular expression (no `s` flag).
fn dot(c: char) -> bool {
    !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Byte offsets of case-insensitive (ASCII) occurrences of `pat` in `s`, in order.
fn find_ci<'a>(s: &'a str, pat: &'a str) -> impl Iterator<Item = usize> + 'a {
    let (hay, needle) = (s.as_bytes(), pat.as_bytes());
    (0..hay.len().saturating_sub(needle.len() - 1)).filter(move |&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// `(0x[0-9a-f]+)` with the `i` flag at the start of `s`: the hex digits after the prefix.
fn hex_literal(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() < 3 || b[0] != b'0' || !(b[1] == b'x' || b[1] == b'X') {
        return None;
    }
    let n = b[2..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
    (n > 0).then(|| &s[2..2 + n])
}

/// `BigInt("0x…")` as a u64. Values beyond 64 bits do not occur in a javacore; they read as 0.
fn hex_value(digits: &str) -> u64 {
    u64::from_str_radix(digits.trim_start_matches('0'), 16).unwrap_or(0)
}

/// `hex(BigInt("0x…"))`: lower case, no leading zeros.
fn hex_string(digits: &str) -> String {
    let d = digits.trim_start_matches('0').to_ascii_lowercase();
    if d.is_empty() {
        "0x0".to_string()
    } else {
        format!("0x{d}")
    }
}

/// `Number("123")` for the digit strings the patterns capture.
fn number(digits: &str) -> u64 {
    digits.parse().unwrap_or(u64::MAX)
}

fn skip_space(s: &str) -> &str {
    s.trim_start_matches(js_space)
}

impl Parser {
    fn new(name: &str, encoding: Encoding) -> Parser {
        Parser {
            jc: Javacore {
                name: name.to_string(),
                encoding,
                pid: 0,
                build: String::new(),
                internal: String::new(),
                date: String::new(),
                event: String::new(),
                threads: Vec::new(),
                by_object: OrderedMap::default(),
                loaders: OrderedMap::default(),
                class_loaders: OrderedMap::default(),
            },
            all: Vec::new(),
            evidence: JavacoreEvidence::default(),
            in_threads: false,
            thread: None,
            loader: None,
        }
    }

    fn line(&mut self, s: &str) {
        self.evidence.observe(s);
        if s.starts_with("0SECTION") {
            // /^0SECTION\s+THREADS\b/
            self.in_threads = tagged(s, "0SECTION")
                .map(skip_space)
                .and_then(|r| r.strip_prefix("THREADS"))
                .is_some_and(|r| !r.starts_with(word_char));
            self.thread = None;
            self.loader = None;
        }
        let value = |prefix: &str| js_trim(&s[prefix.len()..]).to_string();
        if tagged(s, "1CIJAVAVERSION").is_some() {
            self.jc.build = value("1CIJAVAVERSION");
        } else if tagged(s, "1CIPROCESSID").is_some() {
            self.jc.pid = process_id(s);
        } else if tagged(s, "1TIFILENAME").is_some() {
            self.jc.internal = strip_through(s, "filename:", true).to_string();
        } else if tagged(s, "1TIDATETIME").is_some() {
            self.jc.date = strip_through(s, "Date:", false).to_string();
        } else if tagged(s, "1TISIGINFO").is_some() {
            self.jc.event = value("1TISIGINFO");
        } else if tagged(s, "2CLTEXTCLLOAD").is_some() {
            self.loader = None;
            if let Some((name, addr)) = loader_of(s) {
                let id = hex_value(addr);
                if !name.starts_with('*') && id != 0 {
                    self.loader = Some(id);
                    self.jc.loaders.insert(id, name.to_string());
                }
            }
        } else if self.loader.is_some() && tagged(s, "3CLTEXTCLASS").is_some() {
            if let Some(class) = loaded_class(s) {
                let loader = self.loader.unwrap();
                let class = class.to_string();
                match self.jc.class_loaders.get_mut(&class) {
                    Some(ids) => {
                        if !ids.contains(&loader) {
                            ids.push(loader);
                        }
                    }
                    None => self.jc.class_loaders.insert(class, vec![loader]),
                }
            }
        } else if tagged(s, "3XMTHREADINFO").is_some() {
            self.in_threads = true;
            let name = thread_name(s).or_else(|| quoted_after_tag(s)).filter(|n| !n.is_empty()).unwrap_or("(unnamed)");
            let vm = find_ci(s, "J9VMThread:")
                .filter(|&i| i == 0 || !s[..i].ends_with(word_char))
                .find_map(|i| hex_literal(skip_space(&s[i + 11..])))
                .map(hex_string)
                .unwrap_or_default();
            let id = find_ci(s, "java/lang/Thread:").find_map(|i| hex_literal(skip_space(&s[i + 17..]))).map(hex_value).unwrap_or(0);
            let state = s
                .match_indices("state:")
                .filter(|&(i, _)| i == 0 || !s[..i].ends_with(word_char))
                .find_map(|(i, _)| {
                    let r = skip_space(&s[i + 6..]);
                    let n = r.find(|c: char| c == ',' || js_space(c)).unwrap_or(r.len());
                    (n > 0).then(|| r[..n].to_string())
                })
                .unwrap_or_default();
            self.all.push(Thread { name: name.to_string(), vm, id, state, frames: Vec::new() });
            self.thread = Some(self.all.len() - 1);
        } else if self.in_threads && self.thread.is_some() && tagged(s, "4XESTACKTRACE").is_some() {
            if let Some(frame) = frame(s) {
                let t = self.thread.unwrap();
                self.all[t].frames.push(frame);
            }
        }
    }

    fn finish(mut self) -> Result<Javacore> {
        if !self.evidence.recognized() {
            return Err(CaptureError::format(format!(
                "No recognized javacore sections or thread/environment tags in {} text.",
                self.jc.encoding.label()
            )));
        }
        // A thread listed more than once keeps its longest stack. The final order follows the
        // workbench exactly: Map.set keeps a key's first position when its value is replaced.
        let all = std::mem::take(&mut self.all);
        let mut by_object: OrderedMap<u64, usize> = OrderedMap::default();
        let mut by_vm: OrderedMap<String, usize> = OrderedMap::default();
        for (i, t) in all.iter().enumerate() {
            let prior = if t.id != 0 {
                by_object.get(&t.id)
            } else if !t.vm.is_empty() {
                by_vm.get(&t.vm)
            } else {
                None
            };
            if prior.is_some_and(|&p| all[p].frames.len() >= t.frames.len()) {
                continue;
            }
            if t.id != 0 {
                by_object.insert(t.id, i);
            }
            if !t.vm.is_empty() {
                by_vm.insert(t.vm.clone(), i);
            }
        }
        let unnamed = all.iter().enumerate().filter(|(_, t)| t.id == 0 && t.vm.is_empty()).map(|(i, _)| i);
        let mut order: Vec<usize> = Vec::new();
        let mut taken = vec![false; all.len()];
        for i in by_object.values().copied().chain(by_vm.values().copied()).chain(unnamed) {
            let t = &all[i];
            if (t.id == 0 || by_object.get(&t.id) == Some(&i)) && !taken[i] {
                taken[i] = true;
                order.push(i);
            }
        }
        let mut position = vec![usize::MAX; all.len()];
        for (k, &i) in order.iter().enumerate() {
            position[i] = k;
        }
        for (id, i) in by_object.iter() {
            self.jc.by_object.insert(*id, position[*i]);
        }
        let mut all: Vec<Option<Thread>> = all.into_iter().map(Some).collect();
        self.jc.threads = order.iter().map(|&i| all[i].take().unwrap()).collect();
        Ok(self.jc)
    }
}

/// `Number(/Process ID:\s*(\d+)/i.exec(s)?.[1] || 0)`
pub(crate) fn process_id(s: &str) -> u64 {
    find_ci(s, "Process ID:")
        .find_map(|i| {
            let r = skip_space(&s[i + 11..]);
            let n = r.bytes().take_while(u8::is_ascii_digit).count();
            (n > 0).then(|| number(&r[..n]))
        })
        .unwrap_or(0)
}

/// `s.replace(/^.*?KEY\s*/, "")`, case-insensitive when asked.
pub(crate) fn strip_through<'a>(s: &'a str, key: &str, ci: bool) -> &'a str {
    let first = if ci { find_ci(s, key).next() } else { s.find(key) };
    match first {
        Some(i) if s[..i].chars().all(dot) => skip_space(&s[i + key.len()..]),
        _ => s,
    }
}

/// `/\bLoader\s+(.+?)\((0x[0-9a-f]+)\)/i` → (name, hex digits).
fn loader_of(s: &str) -> Option<(&str, &str)> {
    for i in find_ci(s, "Loader") {
        if i > 0 && s[..i].ends_with(word_char) {
            continue;
        }
        let after = &s[i + 6..];
        let blanks = after.len() - skip_space(after).len();
        if blanks == 0 {
            continue;
        }
        // \s+ is greedy, but gives blanks back to the lazy group when that is the only way
        // to match (a name that is itself blank).
        let starts: Vec<usize> = after[..blanks].char_indices().map(|(k, c)| k + c.len_utf8()).rev().collect();
        for q in starts {
            let group = &after[q..];
            let mut chars = group.char_indices();
            // .+? takes at least one character, and never a line terminator.
            match chars.next() {
                Some((_, c)) if dot(c) => {}
                _ => continue,
            }
            let ends = chars.map(|(k, c)| (k, Some(c))).chain(std::iter::once((group.len(), None)));
            for (e, next) in ends {
                if let Some(tail) = group[e..].strip_prefix('(') {
                    if let Some(digits) = hex_literal(tail) {
                        if tail[2 + digits.len()..].starts_with(')') {
                            return Some((&group[..e], digits));
                        }
                    }
                }
                if next.is_some_and(|c| !dot(c)) {
                    break;
                }
            }
        }
    }
    None
}

/// `/^3CLTEXTCLASS\s+([^\s(]+)\(0x[0-9a-f]+(?:\s+[^)]*)?\)/i` → the class name.
fn loaded_class(s: &str) -> Option<&str> {
    let r = skip_space(tagged(s, "3CLTEXTCLASS")?);
    let n = r.find(|c: char| js_space(c) || c == '(').unwrap_or(r.len());
    if n == 0 {
        return None;
    }
    let tail = r[n..].strip_prefix('(')?;
    let digits = hex_literal(tail)?;
    let after = &tail[2 + digits.len()..];
    let ok = after.starts_with(')') || (after.starts_with(js_space) && skip_space(after).contains(')'));
    ok.then(|| &r[..n])
}

/// `/"(.+?)"\s+(?:J9VMThread|sys_thread|Thread ID):/i`
fn thread_name(s: &str) -> Option<&str> {
    let quotes: Vec<usize> = s.match_indices('"').map(|(i, _)| i).collect();
    for (k, &a) in quotes.iter().enumerate() {
        for &e in &quotes[k + 1..] {
            if e == a + 1 {
                continue; // .+? needs at least one character
            }
            if !s[a + 1..e].chars().all(dot) {
                break;
            }
            let after = &s[e + 1..];
            let r = skip_space(after);
            if r.len() < after.len() && ["J9VMThread:", "sys_thread:", "Thread ID:"].iter().any(|k| r.len() >= k.len() && r.as_bytes()[..k.len()].eq_ignore_ascii_case(k.as_bytes())) {
                return Some(&s[a + 1..e]);
            }
        }
    }
    None
}

/// `/^3XMTHREADINFO\s+"(.*?)"/`
fn quoted_after_tag(s: &str) -> Option<&str> {
    let r = skip_space(tagged(s, "3XMTHREADINFO")?).strip_prefix('"')?;
    let e = r.find('"')?;
    r[..e].chars().all(dot).then(|| &r[..e])
}

/// One `4XESTACKTRACE` line, or `None` when it is not `Class.method(detail)`.
fn frame(s: &str) -> Option<Frame> {
    // s.replace(/^4XESTACKTRACE\s+(?:at\s+)?/,"").trim()
    let mut r = skip_space(&s["4XESTACKTRACE".len()..]);
    if let Some(after) = r.strip_prefix("at").filter(|a| a.starts_with(js_space)) {
        r = skip_space(after);
    }
    let raw = js_trim(r);
    // /^(.+)\.([^.(]+)\((.*)\)(?:\s.*)?$/ — the greedy class part ends at the last '.' that
    // leaves a method name, a '(' and a closing ')' at the end (or before a blank).
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let len = raw.len();
    let close = |from: usize| -> Option<usize> {
        // Largest r ≥ from with raw[r] == ')' followed by the end or by \s; .* cannot cross a
        // line terminator.
        let mut best = None;
        for &(i, c) in chars.iter().rev() {
            if i < from {
                break;
            }
            if c == ')' {
                let next = raw[i + 1..].chars().next();
                if (next.is_none() || next.is_some_and(js_space)) && raw[i + 1..].chars().all(dot) && raw[from..i].chars().all(dot) {
                    best = Some(i);
                    break;
                }
            }
        }
        best
    };
    for &(d, c) in chars.iter().rev() {
        if c != '.' || d == 0 || !raw[..d].chars().all(dot) {
            continue;
        }
        let method_from = d + 1;
        let method_len = raw[method_from..].find(['.', '(']).unwrap_or(len - method_from);
        if method_len == 0 || !raw[method_from + method_len..].starts_with('(') {
            continue;
        }
        let detail_from = method_from + method_len + 1;
        let Some(end) = close(detail_from) else { continue };
        let detail = &raw[detail_from..end];
        let detail = detail.strip_suffix("(Compiled Code)").unwrap_or(detail);
        let source = java_source(detail);
        let file = source.map(|(f, _)| f.to_string()).unwrap_or_default();
        let line = match source.and_then(|(_, l)| l) {
            Some(digits) => digits.parse::<i64>().unwrap_or(i64::MAX),
            None if detail.contains("Native Method") => -3,
            None => -1,
        };
        return Some(Frame {
            raw: raw.to_string(),
            cls: raw[..d].replace('.', "/"),
            method: raw[method_from..method_from + method_len].to_string(),
            file,
            line,
        });
    }
    None
}

/// `/^(.*?\.java)(?::(\d+))?$/` → (file, line digits).
fn java_source(detail: &str) -> Option<(&str, Option<&str>)> {
    for (i, _) in detail.match_indices(".java") {
        let end = i + 5;
        if !detail[..end].chars().all(dot) {
            return None;
        }
        let rest = &detail[end..];
        if rest.is_empty() {
            return Some((&detail[..end], None));
        }
        if let Some(digits) = rest.strip_prefix(':') {
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return Some((&detail[..end], Some(digits)));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Javacore {
        Javacore::read(&Input::from_vec("javacore.txt", text.as_bytes().to_vec(), 0)).unwrap()
    }

    const SAMPLE: &str = "0SECTION       TITLE subcomponent dump routine\n\
        1TISIGINFO     Dump Event \"systhrow\" (00040000) Detail \"java/lang/OutOfMemoryError\" received\n\
        1TIDATETIME    Date: 2020/08/04 at 02:59:44:123\n\
        1TIFILENAME    Javacore filename:    /opt/was/javacore.20200804.025944.3576.0004.txt\n\
        1CIJAVAVERSION JRE 1.8.0 Linux amd64-64 (build 8.0.6.11)\n\
        1CIPROCESSID   Process ID: 3576 (0xDF8)\n\
        0SECTION       THREADS subcomponent dump routine\n\
        3XMTHREADINFO      \"main\" J9VMThread:0x0000000001234500, java/lang/Thread:0x00000000FFF00010, state:R, prio=5\n\
        4XESTACKTRACE                at java/lang/Object.wait(Native Method)\n\
        4XESTACKTRACE                at com/example/App.run(App.java:42(Compiled Code))\n\
        4XESTACKTRACE                at com.example.Outer$Inner.go(Outer.java)\n\
        3XMTHREADINFO      \"main\" J9VMThread:0x0000000001234500, java/lang/Thread:0x00000000FFF00010, state:R, prio=5\n\
        3XMTHREADINFO      \"GC Slave\" J9VMThread:0x0000000001234600, java/lang/Thread:0x0, state:CW, prio=5\n\
        3XMTHREADINFO      Anonymous native thread\n\
        0SECTION       CLASSES subcomponent dump routine\n\
        2CLTEXTCLLOAD  \tLoader *System*(0x0000000000ABC000)\n\
        3CLTEXTCLASS   \t\tjava/lang/Object(0x0000000000001000)\n\
        2CLTEXTCLLOAD  \tLoader sun/misc/Launcher$AppClassLoader(0x00000000FFF00100), Parent sun/misc/Launcher$ExtClassLoader(0x0)\n\
        3CLTEXTCLASS   \t\tcom/example/App(0x0000000000ABC000 shared)\n\
        NULL           ------- END OF DUMP -------\n";

    #[test]
    fn header_threads_and_loaders() {
        let jc = read(SAMPLE);
        assert_eq!(jc.pid, 3576);
        assert_eq!(jc.build, "JRE 1.8.0 Linux amd64-64 (build 8.0.6.11)");
        assert_eq!(jc.internal, "/opt/was/javacore.20200804.025944.3576.0004.txt");
        assert_eq!(jc.date, "2020/08/04 at 02:59:44:123");
        assert!(jc.event.starts_with("Dump Event \"systhrow\""));
        assert_eq!(jc.threads.len(), 3, "the repeated main thread is folded into the first");
        let main = &jc.threads[0];
        assert_eq!((main.name.as_str(), main.vm.as_str(), main.id, main.state.as_str()), ("main", "0x1234500", 0xfff00010, "R"));
        assert_eq!(main.frames.len(), 3);
        assert_eq!(main.frames[0].line, -3);
        // The workbench's greedy class pattern splits "(Compiled Code)" frames at the last
        // dot, inside the parentheses. Kept as it was: the joins then omit such frames.
        assert_eq!((main.frames[1].cls.as_str(), main.frames[1].method.as_str()), ("com/example/App/run(App", "java:42"));
        assert_eq!(main.frames[2].cls, "com/example/Outer$Inner");
        assert_eq!(jc.threads[1].id, 0, "0x0 is no address");
        assert_eq!(jc.threads[2].name, "(unnamed)");
        assert_eq!(jc.thread_by_object(0xfff00010).unwrap().name, "main");
        assert_eq!(jc.loaders.len(), 1, "*System* is not an object");
        assert_eq!(jc.class_loaders.get(&"com/example/App".to_string()), Some(&vec![0xfff00100]));
        assert!(!jc.class_loaders.contains_key(&"java/lang/Object".to_string()));
        let summary = jc.summary();
        assert_eq!(summary.threads[0].object_id, Some(0xfff00010));
        assert!(!summary.threads[0].joined);
    }

    #[test]
    fn rejects_text_that_is_not_a_javacore() {
        let err = Javacore::read(&Input::from_vec("x.txt", b"hello\nworld\n".to_vec(), 0)).unwrap_err();
        assert_eq!(err.to_string(), "No recognized javacore sections or thread/environment tags in utf-8 text.");
    }

    #[test]
    fn framings_give_the_same_lines() {
        let plain: Vec<&str> = SAMPLE.lines().collect();
        // RDW records in EBCDIC, with ASA carriage control in column one.
        let mut rdw = Vec::new();
        for line in &plain {
            let mut rec: Vec<u8> = format!(" {line}").chars().map(|c| ebcdic(c)).collect();
            rec.splice(0..0, [((rec.len() + 4) >> 8) as u8, (rec.len() + 4) as u8, 0, 0]);
            rdw.extend(rec);
        }
        let a = read(SAMPLE);
        let b = Javacore::read(&Input::from_vec("javacore.txt", rdw, 0)).unwrap();
        assert_eq!(b.encoding, Encoding::Ibm1047);
        assert_eq!((a.threads, a.loaders, a.pid), (b.threads, b.loaders, b.pid));
        // Fixed-length 128-byte records, no line ends.
        let mut fb = Vec::new();
        for line in &plain {
            let mut rec = line.as_bytes().to_vec();
            rec.resize(128, b' ');
            fb.extend(rec);
        }
        let c = Javacore::read(&Input::from_vec("javacore.txt", fb, 0)).unwrap();
        assert_eq!(read(SAMPLE).threads, c.threads);
    }

    fn ebcdic(c: char) -> u8 {
        (0..=255u8).find(|&b| crate::text::ebcdic_to_string(&[b]).starts_with(c)).unwrap()
    }

    #[test]
    fn clean_strips_carriage_control_only_before_tags() {
        assert_eq!(clean("\u{feff}  10SECTION x  "), "0SECTION x");
        assert_eq!(clean("-1TISIGINFO y"), "1TISIGINFO y");
        assert_eq!(clean("1 hello"), "1 hello");
        assert_eq!(clean("\0\0NULL"), "NULL");
    }
}
