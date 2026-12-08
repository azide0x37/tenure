//! Opening what a dump arrived in: gzip, ZIP and tar, nested. Port of `unwrapCapture`,
//! `zipEntries` and `tarEntries` in `work/browser-src/formats.js`.
//!
//! Three entry points:
//!
//! - [`peek`] lists what a container holds — every member, through nested containers, with
//!   enough leading bytes to sniff and probe it — without writing anything. Uncompressed
//!   members (tar, stored ZIP) are sub-ranges of the archive's mapping and cost nothing;
//!   compressed ones are inflated only as far as their head, within a byte budget.
//! - [`extract`] writes one member to a directory, streaming through a fixed buffer, under a
//!   temporary name that is renamed when the bytes are complete and checked.
//! - [`unwrap_capture`] is the workbench's `unwrapCapture`: from a file and the role it was
//!   chosen for, descend through containers to the one member that plays the role, collecting
//!   the workbench's notes, and extract it.
//!
//! A member is addressed by a [`Location`]: the archive on disk plus the steps taken inside it.
//! [`Location::virtual_path`] turns that into a path such as `capture.zip/folder/javacore.txt`,
//! which the watcher reports as the member's identity and [`locate`] turns back.
//!
//! Hostile archives: member names never become output paths (extraction writes a sanitised
//! base name into the caller's directory; virtual paths drop `..`, roots and drive prefixes),
//! nesting stops at the workbench's depth of four, ZIP members may not exceed their declared
//! size and must match their CRC, and a deflate stream that expands beyond what deflate can
//! encode is stopped.

use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use flate2::read::{DeflateDecoder, MultiGzDecoder};
use flate2::Crc;
use tenure_core::{DumpKind, Progress, Stage};

use crate::convert::Observer;
use crate::error::{CaptureError, Result};
use crate::input::Input;
use crate::sniff::{classify_name, magic, role_word, signature, signature_of_head, SigKind, Signature};
use crate::text::{js_trim, utf8};

/// `unwrapCapture` refuses a fifth level of nesting.
pub const MAX_DEPTH: usize = 4;

/// One move inside an archive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Step {
    /// Inflate the gzip stream at this point.
    Gzip,
    /// Open the ZIP or tar member with exactly this recorded name.
    Member(String),
}

/// Where a member lives: an archive on disk and the steps taken inside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Location {
    pub archive: PathBuf,
    pub steps: Vec<Step>,
}

impl Location {
    pub fn file(path: impl Into<PathBuf>) -> Location {
        Location { archive: path.into(), steps: Vec::new() }
    }

    pub fn join(&self, step: Step) -> Location {
        let mut steps = self.steps.clone();
        steps.push(step);
        Location { archive: self.archive.clone(), steps }
    }

    /// `archive/member/path`, with every member name reduced to safe components. Gzip steps
    /// add nothing, so a `.gz` file's content has the file's own path.
    pub fn virtual_path(&self) -> PathBuf {
        let mut path = self.archive.clone();
        for step in &self.steps {
            if let Step::Member(name) = step {
                for part in safe_components(name) {
                    path.push(part);
                }
            }
        }
        path
    }

    /// The name the workbench gives the content: the member's base name, or the archive's
    /// name with each gzip layer's `.gz` removed.
    pub fn display_name(&self) -> String {
        let mut name = self.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for step in &self.steps {
            name = match step {
                Step::Gzip => strip_gz(&name).to_string(),
                Step::Member(m) => short_name(m).to_string(),
            };
        }
        name
    }
}

/// `p.split(/[\\/]/).pop()`
pub fn short_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

/// `name.replace(/\.(gz|gzip)$/i, "")`
pub fn strip_gz(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".gzip", ".gz"] {
        if lower.ends_with(ext) && name.is_char_boundary(name.len() - ext.len()) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// Path components of a recorded member name that cannot climb out of where they are put.
fn safe_components(name: &str) -> Vec<String> {
    name.split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(|p| sanitize(p))
        .filter(|p| Path::new(p).components().all(|c| matches!(c, Component::Normal(_))))
        .collect()
}

/// A file name that is valid and harmless on Windows and elsewhere.
pub fn sanitize(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    if s.len() > 200 {
        let mut cut = 200;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    if s.is_empty() || s == "." || s == ".." {
        s = "member".to_string();
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Error plumbing. Readers deep inside a decoder chain report through `io::Error`; a sentence
// meant for the user travels inside as `Plain`, everything else is reworded at the top.

#[derive(Debug)]
struct Plain(String);
impl std::fmt::Display for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Plain {}

fn plain(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Plain(message.into()))
}

fn from_io(e: io::Error, name: &str) -> CaptureError {
    if let Some(p) = e.get_ref().and_then(|r| r.downcast_ref::<Plain>()) {
        return CaptureError::Format(p.0.clone());
    }
    match e.kind() {
        io::ErrorKind::UnexpectedEof => CaptureError::format(format!(
            "{name} ends before its compressed data does. Check that the transfer finished, then copy the file again."
        )),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::Other => CaptureError::format(format!(
            "The compressed data in {name} is damaged ({e}). Copy the original file again; if it is damaged at the source, extract what you can locally."
        )),
        _ => CaptureError::Io(e),
    }
}

// ---------------------------------------------------------------------------------------------
// Readers

/// Sequential reads over a mapped [`Input`], counting what the base file has given up.
struct InputReader {
    input: Input,
    pos: u64,
    meter: Option<Rc<Cell<u64>>>,
}

impl InputReader {
    fn new(input: Input, meter: Option<Rc<Cell<u64>>>) -> InputReader {
        InputReader { input, pos: 0, meter }
    }
}

impl Read for InputReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let chunk = self.input.peek(self.pos, buf.len() as u64);
        let n = chunk.len();
        buf[..n].copy_from_slice(chunk);
        self.pos += n as u64;
        if let Some(m) = &self.meter {
            m.set(m.get() + n as u64);
        }
        Ok(n)
    }
}

/// Counts bytes passing through.
struct Counting<R> {
    inner: R,
    count: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.set(self.count.get() + n as u64);
        Ok(n)
    }
}

/// Shared by every decoder, spill and extracted member in one conversion.
#[derive(Clone)]
pub struct Expansion {
    limit: u64,
    used: Rc<Cell<u64>>,
    exhausted: Rc<Cell<bool>>,
}

impl Expansion {
    pub fn new(limit: u64) -> Self {
        Self { limit, used: Rc::new(Cell::new(0)), exhausted: Rc::new(Cell::new(false)) }
    }

    pub fn for_cache(dir: &Path) -> Self {
        // Leave 10% free for other users of the volume and subsequent analysis.
        // If the OS cannot report capacity, apply a conservative 512 MiB bound.
        Self::new(crate::space::free_bytes(dir).map_or(512 << 20, |free| free - free.div_ceil(10)))
    }

    fn check(&self, bytes: u64) -> io::Result<()> {
        if bytes > self.limit.saturating_sub(self.used.get()) {
            self.exhausted.set(true);
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, format!(
                "Archive expansion exceeds the {} byte allowance for this operation (including nested decoding and temporary files). Free cache space or extract the selected dump separately.",
                self.limit)));
        }
        Ok(())
    }

    fn charge(&self, bytes: u64) -> io::Result<()> {
        self.check(bytes)?;
        self.used.set(self.used.get() + bytes);
        Ok(())
    }
}

struct Expanded<R> {
    inner: R,
    budget: Expansion,
}

impl<R: Read> Read for Expanded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // One byte past the allowance distinguishes exact EOF from excess data.
        let max = self.budget.limit.saturating_sub(self.budget.used.get()).saturating_add(1);
        let len = buf.len().min(usize::try_from(max).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..len])?;
        self.budget.charge(n as u64)?;
        Ok(n)
    }
}

/// Deflate cannot expand data by more than about 1032:1. A stream that does is not a genuine
/// compressed file, and continuing would only fill the disk.
struct RatioGuard<R> {
    inner: R,
    input: Rc<Cell<u64>>,
    output: u64,
    name: String,
}

impl<R: Read> Read for RatioGuard<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.output += n as u64;
        if self.output > self.input.get().saturating_mul(1100).saturating_add(1 << 20) {
            return Err(plain(format!(
                "{} expands far beyond what its compression allows. It is damaged or not a genuine capture archive.",
                self.name
            )));
        }
        Ok(n)
    }
}

/// A ZIP member's bytes, checked against its declared size and CRC as `open` did.
struct ZipCheck<R> {
    inner: R,
    size: u64,
    crc: u32,
    seen: u64,
    sum: Crc,
}

impl<R: Read> Read for ZipCheck<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.seen += n as u64;
        if self.seen > self.size {
            return Err(plain("ZIP member exceeds its declared size."));
        }
        self.sum.update(&buf[..n]);
        if n == 0 && !buf.is_empty() && (self.seen != self.size || self.sum.sum() != self.crc) {
            return Err(plain("ZIP member size or CRC mismatch."));
        }
        Ok(n)
    }
}

/// Exactly `remaining` bytes of a tar stream; ending early is a truncated entry.
struct Exact<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(plain("Truncated tar entry."));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// A reader whose first bytes can be looked at before they are consumed.
struct Peekable<'a> {
    buf: Vec<u8>,
    pos: usize,
    inner: Box<dyn Read + 'a>,
    eof: bool,
}

impl<'a> Peekable<'a> {
    fn new(inner: impl Read + 'a) -> Peekable<'a> {
        Peekable { buf: Vec::new(), pos: 0, inner: Box::new(inner), eof: false }
    }

    /// Up to `n` bytes from the current position; fewer only at the end of the stream.
    fn peek(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.pos > 0 && self.buf.len() - self.pos < n {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        while self.buf.len() - self.pos < n && !self.eof {
            let have = self.buf.len();
            let want = (n - (have - self.pos)).max(8192);
            self.buf.resize(have + want, 0);
            let got = match self.inner.read(&mut self.buf[have..]) {
                Ok(got) => got,
                Err(e) => {
                    self.buf.truncate(have);
                    return Err(e);
                }
            };
            self.buf.truncate(have + got);
            if got == 0 {
                self.eof = true;
            }
        }
        let end = (self.pos + n).min(self.buf.len());
        Ok(&self.buf[self.pos..end])
    }
}

impl Read for Peekable<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.buf.len() {
            let n = out.len().min(self.buf.len() - self.pos);
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
            return Ok(n);
        }
        if self.eof {
            return Ok(0);
        }
        self.inner.read(out)
    }
}

/// The content at some point of a chain of containers.
enum Src<'a> {
    /// Random access: the file itself, a tar member or a stored ZIP member. A stored ZIP member
    /// carries its declared size and CRC, checked whenever it is read as a stream.
    Slice { input: Input, check: Option<(u64, u32)> },
    /// Only sequential reads: anything that had to be inflated. `size` when it is declared.
    Stream { reader: Peekable<'a>, size: Option<u64> },
}

impl<'a> Src<'a> {
    fn head(&mut self, n: usize) -> io::Result<Vec<u8>> {
        match self {
            Src::Slice { input, .. } => Ok(input.peek(0, n as u64).to_vec()),
            Src::Stream { reader, .. } => Ok(reader.peek(n)?.to_vec()),
        }
    }

    fn size(&self) -> Option<u64> {
        match self {
            Src::Slice { input, .. } => Some(input.len()),
            Src::Stream { size, .. } => *size,
        }
    }

    fn into_reader(self, meter: Option<Rc<Cell<u64>>>) -> Box<dyn Read + 'a> {
        match self {
            Src::Slice { input, check: None } => Box::new(InputReader::new(input, meter)),
            Src::Slice { input, check: Some((size, crc)) } => {
                Box::new(ZipCheck { inner: InputReader::new(input, meter), size, crc, seen: 0, sum: Crc::new() })
            }
            Src::Stream { reader, .. } => Box::new(reader),
        }
    }
}

/// Wrap a source in a gzip decoder, counting what it produces against `budget`.
fn gunzip<'a>(src: Src<'a>, name: &str, budget: &Expansion, meter: Option<Rc<Cell<u64>>>) -> Src<'a> {
    let consumed = Rc::new(Cell::new(0));
    let raw = Counting { inner: src.into_reader(meter), count: consumed.clone() };
    let guarded = RatioGuard { inner: MultiGzDecoder::new(raw), input: consumed, output: 0, name: name.to_string() };
    let reader = Expanded { inner: guarded, budget: budget.clone() };
    Src::Stream { reader: Peekable::new(reader), size: None }
}

// ---------------------------------------------------------------------------------------------
// ZIP

/// A central-directory entry. Port of the objects `zipEntries` returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    /// Uncompressed size as declared.
    pub size: u64,
    pub packed: u64,
    /// Offset of the local header.
    pub off: u64,
    pub method: u16,
    pub crc: u32,
    pub flags: u16,
}

/// Read the central directory. Port of `zipEntries`, with its messages.
pub fn zip_entries(input: &Input) -> Result<Vec<ZipEntry>> {
    let size = input.len();
    let n = |p: u64, w: u8| input.uint(p, w, true);
    let start = size.saturating_sub(65_557);
    let mut end = None;
    if size >= 22 {
        let mut e = size - 22;
        loop {
            if n(e, 4)? == 0x0605_4b50 && e + 22 + n(e + 20, 2)? == size {
                end = Some(e);
                break;
            }
            if e == start {
                break;
            }
            e -= 1;
        }
    }
    let Some(end) = end else {
        return Err(CaptureError::format("The ZIP end-of-directory is missing. Check that the transfer finished."));
    };
    if n(end + 4, 2)? != 0 || n(end + 6, 2)? != 0 {
        return Err(CaptureError::format("Multi-volume ZIP requires its assembled archive."));
    }
    let (mut count, mut p, mut dir_size) = (n(end + 10, 2)?, n(end + 16, 4)?, n(end + 12, 4)?);
    if count == 65_535 || p == 0xffff_ffff || dir_size == 0xffff_ffff {
        if end < 20 || n(end - 20, 4)? != 0x0706_4b50 {
            return Err(CaptureError::format("ZIP64 locator is missing."));
        }
        let e = n(end - 12, 8)?;
        if n(e, 4)? != 0x0606_4b50 || n(e + 16, 4)? != 0 || n(e + 20, 4)? != 0 {
            return Err(CaptureError::format("Invalid or multi-volume ZIP64 archive."));
        }
        count = n(e + 32, 8)?;
        dir_size = n(e + 40, 8)?;
        p = n(e + 48, 8)?;
    }
    if p.checked_add(dir_size).is_none_or(|x| x > end) || count > dir_size / 46 {
        return Err(CaptureError::format("Invalid ZIP directory bounds."));
    }
    let mut entries = Vec::new();
    for _ in 0..count {
        if n(p, 4)? != 0x0201_4b50 {
            return Err(CaptureError::format("Invalid ZIP central-directory header."));
        }
        let (flags, method, crc) = (n(p + 8, 2)? as u16, n(p + 10, 2)? as u16, n(p + 16, 4)? as u32);
        let (nl, xl, cl) = (n(p + 28, 2)?, n(p + 30, 2)?, n(p + 32, 2)?);
        let name = utf8(input.at(p + 46, nl)?);
        let (mut size, mut packed, mut off) = (n(p + 24, 4)?, n(p + 20, 4)?, n(p + 42, 4)?);
        let extra_end = p + 46 + nl + xl;
        let mut q = p + 46 + nl;
        while q < extra_end {
            let (key, len) = (n(q, 2)?, n(q + 2, 2)?);
            let stop = q + 4 + len;
            if stop > extra_end {
                return Err(CaptureError::format("Invalid ZIP extra field."));
            }
            if key == 1 {
                let mut a = q + 4;
                let mut big = || -> Result<u64> {
                    if a + 8 > stop {
                        return Err(CaptureError::format("Truncated ZIP64 sizes."));
                    }
                    let v = n(a, 8)?;
                    a += 8;
                    Ok(v)
                };
                if size == 0xffff_ffff {
                    size = big()?;
                }
                if packed == 0xffff_ffff {
                    packed = big()?;
                }
                if off == 0xffff_ffff {
                    off = big()?;
                }
            }
            q = stop;
        }
        let mac = name.starts_with("__MACOSX/") || name.contains("/__MACOSX/");
        if !name.ends_with('/') && !mac {
            entries.push(ZipEntry { name, size, packed, off, method, crc, flags });
        }
        p += 46 + nl + xl + cl;
    }
    Ok(entries)
}

/// Open one member. Port of `open` inside `zipEntries`: the checks run here, the size and CRC
/// are checked as the bytes are read.
fn zip_open(input: &Input, e: &ZipEntry, budget: &Expansion) -> Result<Src<'static>> {
    if e.flags & 1 != 0 {
        return Err(CaptureError::format("Encrypted ZIP member. Select its decrypted local file."));
    }
    if input.u32(e.off, true)? != 0x0403_4b50 {
        return Err(CaptureError::format("Invalid local ZIP header."));
    }
    let from = e.off + 30 + input.u16(e.off + 26, true)? as u64 + input.u16(e.off + 28, true)? as u64;
    if from.checked_add(e.packed).is_none_or(|x| x > input.len()) {
        return Err(CaptureError::format("Truncated ZIP member."));
    }
    let data = input.slice(e.name.as_str(), from, e.packed)?;
    match e.method {
        0 => Ok(Src::Slice { input: data, check: Some((e.size, e.crc)) }),
        8 => {
            let consumed = Rc::new(Cell::new(0));
            let raw = Counting { inner: InputReader::new(data, None), count: consumed.clone() };
            let guarded = RatioGuard { inner: DeflateDecoder::new(raw), input: consumed, output: 0, name: short_name(&e.name).to_string() };
            let checked = ZipCheck { inner: guarded, size: e.size, crc: e.crc, seen: 0, sum: Crc::new() };
            Ok(Src::Stream { reader: Peekable::new(Expanded { inner: checked, budget: budget.clone() }), size: Some(e.size) })
        }
        m => Err(CaptureError::format(format!("ZIP compression method {m} requires extracting the selected member first."))),
    }
}

// ---------------------------------------------------------------------------------------------
// tar

/// A regular-file entry. Port of the objects `tarEntries` returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarEntry {
    pub name: String,
    pub size: u64,
    /// Offset of the data within the tar.
    pub from: u64,
}

/// `txt(p, n)`: decoded, cut at the first NUL.
fn tar_text(b: &[u8]) -> String {
    let s = utf8(b);
    match s.find('\0') {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// `parseInt(s.replace(/\0/g,"").trim(), 8)`
fn octal(s: &str) -> Option<i64> {
    let s = js_trim(&s.replace('\0', "")).to_string();
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let n = digits.bytes().take_while(|b| (b'0'..=b'7').contains(b)).count();
    if n == 0 {
        return None;
    }
    let v = digits[..n].bytes().fold(0i64, |v, b| v.saturating_mul(8).saturating_add((b - b'0') as i64));
    Some(if neg { -v } else { v })
}

struct TarHeader {
    name: String,
    size: u64,
    kind: u8,
}

/// Check one 512-byte header and read what the workbench used from it. `None` at the end
/// marker (a block of zeros).
fn tar_header(h: &[u8], long_name: &str) -> Result<Option<TarHeader>> {
    if h.iter().all(|&x| x == 0) {
        return Ok(None);
    }
    let sum: i64 = h.iter().enumerate().map(|(i, &x)| if (148..156).contains(&i) { 32 } else { x as i64 }).sum();
    if octal(&tar_text(&h[148..156])) != Some(sum) {
        return Err(CaptureError::format("Invalid tar header checksum."));
    }
    let size = if h[124] & 128 != 0 {
        h[124..136].iter().enumerate().fold(0u128, |v, (i, &x)| (v << 8) | if i == 0 { (x & 127) as u128 } else { x as u128 })
    } else {
        match octal(&tar_text(&h[124..136])) {
            Some(v) if v >= 0 => v as u128,
            _ => return Err(CaptureError::format("Truncated tar entry.")),
        }
    };
    let size = u64::try_from(size).map_err(|_| CaptureError::format("Truncated tar entry."))?;
    let name = if !long_name.is_empty() {
        long_name.to_string()
    } else {
        let prefix = tar_text(&h[345..500]);
        let base = tar_text(&h[..100]);
        if prefix.is_empty() {
            base
        } else {
            format!("{prefix}/{base}")
        }
    };
    Ok(Some(TarHeader { name, size, kind: h[156] }))
}

/// What a header means for the long-name state: `Some(name)` for a GNU `L` or pax `x` record.
fn long_name_record(kind: u8, size: u64, data: &[u8]) -> Option<String> {
    match kind {
        b'L' if size <= 65_536 => Some(tar_text(data)),
        b'x' if size <= 65_536 => {
            let text = tar_text(data);
            // /(?:^|\n)\d+ path=([^\n]+)/
            Some(
                text.split('\n')
                    .find_map(|line| {
                        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
                        let rest = line[digits..].strip_prefix(" path=")?;
                        (digits > 0 && !rest.is_empty()).then(|| rest.to_string())
                    })
                    .unwrap_or_default(),
            )
        }
        _ => None,
    }
}

fn is_file_kind(kind: u8) -> bool {
    kind == 0 || kind == b'0'
}

/// Regular files of a tar held in a mapping. Port of `tarEntries`.
pub fn tar_entries(input: &Input) -> Result<Vec<TarEntry>> {
    let size = input.len();
    let mut entries = Vec::new();
    let mut long_name = String::new();
    let mut p = 0u64;
    while p + 512 <= size {
        let h = input.at(p, 512)?;
        let Some(header) = tar_header(h, &long_name)? else { break };
        if (p + 512).checked_add(header.size).is_none_or(|end| end > size) {
            return Err(CaptureError::format("Truncated tar entry."));
        }
        let from = p + 512;
        long_name.clear();
        if let Some(name) = long_name_record(header.kind, header.size, input.at(from, header.size.min(65_536))?) {
            long_name = name;
        } else if is_file_kind(header.kind) {
            entries.push(TarEntry { name: header.name, size: header.size, from });
        }
        p = from + header.size.div_ceil(512) * 512;
    }
    Ok(entries)
}

/// Read exactly `n` bytes, or fewer at the end of the stream.
fn read_up_to(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        let n = r.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// Discard `n` bytes of a stream; ending early is a truncated entry.
fn skip(r: &mut dyn Read, mut n: u64, cancelled: &mut dyn FnMut() -> bool) -> Result<()> {
    let mut buf = vec![0u8; 1 << 16];
    while n > 0 {
        if cancelled() {
            return Err(CaptureError::Cancelled);
        }
        let want = buf.len().min(n.min(usize::MAX as u64) as usize);
        let got = r.read(&mut buf[..want]).map_err(|e| from_io(e, "the archive"))?;
        if got == 0 {
            return Err(CaptureError::format("Truncated tar entry."));
        }
        n -= got as u64;
    }
    Ok(())
}

/// Forward-only reading of a tar stream: headers, long names, and the data that follows.
#[derive(Default)]
struct TarCursor {
    long_name: String,
    /// Padding after the current file's data.
    padding: u64,
}

impl TarCursor {
    /// The next regular file's name and size, leaving `r` at its data. Before calling again,
    /// the caller passes whatever data it did not read to [`TarCursor::skip_data`].
    fn next(&mut self, r: &mut dyn Read, cancelled: &mut dyn FnMut() -> bool) -> Result<Option<(String, u64)>> {
        let mut h = [0u8; 512];
        loop {
            if cancelled() {
                return Err(CaptureError::Cancelled);
            }
            let got = read_up_to(r, &mut h).map_err(|e| from_io(e, "the archive"))?;
            if got < 512 {
                return Ok(None);
            }
            let Some(header) = tar_header(&h, &self.long_name)? else { return Ok(None) };
            self.long_name.clear();
            let padded = header.size.div_ceil(512) * 512;
            if matches!(header.kind, b'L' | b'x') && header.size <= 65_536 {
                let mut data = vec![0u8; header.size as usize];
                if read_up_to(r, &mut data).map_err(|e| from_io(e, "the archive"))? < data.len() {
                    return Err(CaptureError::format("Truncated tar entry."));
                }
                self.long_name = long_name_record(header.kind, header.size, &data).unwrap_or_default();
                skip(r, padded - header.size, cancelled)?;
            } else if is_file_kind(header.kind) {
                self.padding = padded - header.size;
                return Ok(Some((header.name, header.size)));
            } else {
                skip(r, padded, cancelled)?;
            }
        }
    }

    fn skip_data(&mut self, r: &mut dyn Read, unread: u64, cancelled: &mut dyn FnMut() -> bool) -> Result<()> {
        let n = unread + std::mem::take(&mut self.padding);
        skip(r, n, cancelled)
    }
}

/// Walk a tar stream. `visit` gets each regular file's name, size and a reader limited to its
/// data, and returns whether to keep going; whatever it leaves unread is skipped.
fn tar_stream(
    r: &mut dyn Read,
    cancelled: &mut dyn FnMut() -> bool,
    mut visit: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let mut cursor = TarCursor::default();
    while let Some((name, size)) = cursor.next(r, cancelled)? {
        let mut data = Exact { inner: &mut *r, remaining: size };
        let more = visit(&name, size, &mut data)?;
        let unread = data.remaining;
        if !more {
            return Ok(());
        }
        cursor.skip_data(r, unread, cancelled)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Peek

/// Bounds for [`peek`].
#[derive(Debug, Clone)]
pub struct PeekOptions {
    /// Leading bytes kept per member, for sniffing and probing.
    pub head: usize,
    /// Most bytes to inflate across the whole listing. Members beyond it are not listed and
    /// [`Listing::complete`] is false.
    pub budget: u64,
}

impl Default for PeekOptions {
    fn default() -> Self {
        PeekOptions { head: 256 * 1024, budget: crate::probe::PEEK_BUDGET }
    }
}

/// One member found by [`peek`].
#[derive(Debug, Clone)]
pub struct Member {
    pub location: Location,
    /// The member's recorded path through every archive, `/`-separated:
    /// `folder/javacore.txt`, `inner.zip/heapdump.phd`. Empty for a gzip file's own content.
    pub path: String,
    /// The name the workbench gives it (base name, `.gz` removed for gzip content).
    pub name: String,
    /// Wrappers peeked through, outermost first.
    pub containers: Vec<SigKind>,
    /// Full size, when declared or known.
    pub size: Option<u64>,
    /// Judged from `head` (and the whole member when it is mapped).
    pub signature: Signature,
    /// Up to [`PeekOptions::head`] leading bytes.
    pub head: Vec<u8>,
    /// The last 4 KiB, when the member is mapped or was read to its end within the budget.
    pub tail: Option<Vec<u8>>,
    /// Random access to the whole member, when it is stored uncompressed.
    pub input: Option<Input>,
    /// Why the member could not be read in full, in plain words (unsupported compression, a
    /// CRC mismatch, a truncated stream, nesting too deep).
    pub problem: Option<String>,
}

impl Member {
    pub fn virtual_path(&self) -> PathBuf {
        self.location.virtual_path()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub members: Vec<Member>,
    /// Every member was reached. False when the inflate budget ran out.
    pub complete: bool,
}

const TAIL: usize = 4096;
/// A ZIP nested inside a compressed stream is held in memory to list it, up to this size.
const NESTED_ZIP_IN_MEMORY: u64 = 64 << 20;

/// List what a file holds. A plain file lists as itself; containers are opened recursively.
pub fn peek(path: &Path, options: &PeekOptions) -> Result<Listing> {
    let input = Input::open(path)?;
    let mut walker = Walker { options: options.clone(), inflated: Expansion::new(options.budget), members: Vec::new(), complete: true };
    let at = Ctx { location: Location::file(path), path: String::new(), name: input.name().to_string(), containers: Vec::new(), depth: 0 };
    let result = walker.walk(Src::Slice { input, check: None }, at, true);
    if walker.over_budget() {
        walker.complete = false;
    } else {
        result?;
    }
    Ok(Listing { members: walker.members, complete: walker.complete })
}

#[derive(Clone)]
struct Ctx {
    location: Location,
    path: String,
    name: String,
    containers: Vec<SigKind>,
    depth: usize,
}

impl Ctx {
    fn member(&self, kind: SigKind, name: &str) -> Ctx {
        let mut containers = self.containers.clone();
        containers.push(kind);
        let path = if self.path.is_empty() { name.to_string() } else { format!("{}/{}", self.path, name) };
        Ctx {
            location: self.location.join(Step::Member(name.to_string())),
            path,
            name: short_name(name).to_string(),
            containers,
            depth: self.depth + 1,
        }
    }
}

struct Walker {
    options: PeekOptions,
    inflated: Expansion,
    members: Vec<Member>,
    complete: bool,
}

impl Walker {
    fn over_budget(&self) -> bool {
        self.inflated.exhausted.get()
    }

    fn leaf(&mut self, at: &Ctx, signature: Signature, head: Vec<u8>, size: Option<u64>, problem: Option<String>) {
        self.members.push(Member {
            location: at.location.clone(),
            path: at.path.clone(),
            name: at.name.clone(),
            containers: at.containers.clone(),
            size,
            signature,
            head,
            tail: None,
            input: None,
            problem,
        });
    }

    /// `top` errors propagate (the archive itself is unreadable); deeper ones are recorded on
    /// the member they concern, so one bad member does not hide its siblings.
    fn walk(&mut self, mut src: Src<'_>, at: Ctx, top: bool) -> Result<()> {
        let head = match src.head(self.options.head) {
            Ok(h) => h,
            Err(e) => {
                let e = from_io(e, &at.name);
                if top {
                    return Err(e);
                }
                self.leaf(&at, signature_of_head(&[], 0, &at.name), Vec::new(), src.size(), Some(e.to_string()));
                return Ok(());
            }
        };
        let sig = match &src {
            Src::Slice { input, .. } => {
                let mut s = signature(input);
                s.name = at.name.clone();
                s
            }
            Src::Stream { size, .. } => {
                let total = size.unwrap_or(if head.len() < self.options.head { head.len() as u64 } else { u64::MAX });
                signature_of_head(&head, total, &at.name)
            }
        };
        if at.depth > MAX_DEPTH {
            let size = src.size();
            self.leaf(&at, sig, head, size, Some("Too many nested capture containers.".to_string()));
            return Ok(());
        }
        match sig.kind {
            SigKind::Gzip => {
                let inner = gunzip(src, &at.name, &self.inflated, None);
                let mut next = at.clone();
                next.location = at.location.join(Step::Gzip);
                next.name = strip_gz(&at.name).to_string();
                next.containers.push(SigKind::Gzip);
                next.depth += 1;
                self.walk(inner, next, false)
            }
            SigKind::Zip => {
                let input = match src {
                    Src::Slice { input, .. } => input,
                    Src::Stream { reader, size } => {
                        let mut bytes = Vec::new();
                        let read = reader.take(NESTED_ZIP_IN_MEMORY + 1).read_to_end(&mut bytes);
                        if let Err(e) = read {
                            self.leaf(&at, sig, head, size, Some(from_io(e, &at.name).to_string()));
                            return Ok(());
                        }
                        if bytes.len() as u64 > NESTED_ZIP_IN_MEMORY {
                            self.complete = false;
                            let problem = format!("{} is a large ZIP inside a compressed file; its members are listed when a run extracts it.", at.name);
                            self.leaf(&at, sig, head, size, Some(problem));
                            return Ok(());
                        }
                        Input::from_vec(at.name.as_str(), bytes, 0)
                    }
                };
                let entries = match zip_entries(&input) {
                    Ok(entries) => entries,
                    Err(e) if top => return Err(e),
                    Err(e) => {
                        self.leaf(&at, sig, head, Some(input.len()), Some(e.to_string()));
                        return Ok(());
                    }
                };
                for e in entries {
                    let next = at.member(SigKind::Zip, &e.name);
                    match zip_open(&input, &e, &self.inflated) {
                        Ok(member) => self.walk(member, next, false)?,
                        Err(err) => {
                            let sig = signature_of_head(&[], e.size, &next.name);
                            self.leaf(&next, sig, Vec::new(), Some(e.size), Some(err.to_string()));
                        }
                    }
                    if self.over_budget() {
                        self.complete = false;
                        break;
                    }
                }
                Ok(())
            }
            SigKind::Tar => match src {
                Src::Slice { input, .. } => {
                    let entries = match tar_entries(&input) {
                        Ok(entries) => entries,
                        Err(e) if top => return Err(e),
                        Err(e) => {
                            self.leaf(&at, sig, head, Some(input.len()), Some(e.to_string()));
                            return Ok(());
                        }
                    };
                    for e in entries {
                        let next = at.member(SigKind::Tar, &e.name);
                        let member = input.slice(short_name(&e.name), e.from, e.size)?;
                        self.walk(Src::Slice { input: member, check: None }, next, false)?;
                        if self.over_budget() {
                            self.complete = false;
                            break;
                        }
                    }
                    Ok(())
                }
                Src::Stream { mut reader, .. } => {
                    let mut never = || false;
                    let result = tar_stream(&mut reader, &mut never, |name, size, data| {
                        let next = at.member(SigKind::Tar, name);
                        self.walk(Src::Stream { reader: Peekable::new(data), size: Some(size) }, next, false)?;
                        if self.over_budget() {
                            self.complete = false;
                            return Ok(false);
                        }
                        Ok(true)
                    });
                    if let Err(e) = result {
                        if top {
                            return Err(e);
                        }
                        let size = None;
                        self.leaf(&at, sig, head, size, Some(e.to_string()));
                    }
                    Ok(())
                }
            },
            kind if kind.is_unsupported_container() => {
                let problem = format!("Detected {} compression in {}. Extract the original member locally and select it again.", kind.label(), at.name);
                let size = src.size();
                self.leaf(&at, sig, head, size, Some(problem));
                Ok(())
            }
            _ => {
                let mut member = Member {
                    location: at.location.clone(),
                    path: at.path.clone(),
                    name: at.name.clone(),
                    containers: at.containers.clone(),
                    size: src.size(),
                    signature: sig,
                    head,
                    tail: None,
                    input: None,
                    problem: None,
                };
                match src {
                    Src::Slice { input, .. } => {
                        member.tail = Some(input.tail(TAIL as u64).to_vec());
                        member.input = Some(input);
                    }
                    Src::Stream { mut reader, .. } => {
                        // Read on to the end while the budget allows: it gives the size, the
                        // tail for completeness checks, and verifies the compressed data.
                        let mut tail: Vec<u8> = Vec::new();
                        let mut total = 0u64;
                        let mut buf = vec![0u8; 1 << 16];
                        loop {
                            if self.over_budget() {
                                self.complete = false;
                                break;
                            }
                            match reader.read(&mut buf) {
                                Ok(0) => {
                                    member.size = Some(total);
                                    member.tail = Some(tail);
                                    break;
                                }
                                Ok(n) => {
                                    total += n as u64;
                                    tail.extend_from_slice(&buf[..n]);
                                    if tail.len() > TAIL {
                                        tail.drain(..tail.len() - TAIL);
                                    }
                                }
                                Err(e) => {
                                    if !self.over_budget() { member.problem = Some(from_io(e, &at.name).to_string()); }
                                    break;
                                }
                            }
                        }
                    }
                }
                self.members.push(member);
                Ok(())
            }
        }
    }
}

/// The member that a virtual path names (see [`Location::virtual_path`]). A plain file is its
/// own location.
pub fn locate(virtual_path: &Path) -> Result<Location> {
    if virtual_path.is_file() && !matches!(crate::sniff::sniff(virtual_path)?.kind, SigKind::Gzip) {
        return Ok(Location::file(virtual_path));
    }
    let archive = virtual_path
        .ancestors()
        .find(|p| p.is_file())
        .ok_or_else(|| CaptureError::format(format!("{} is no longer there.", virtual_path.display())))?;
    let listing = peek(archive, &PeekOptions { head: 512, budget: crate::probe::PEEK_BUDGET })?;
    let complete = listing.complete;
    listing
        .members
        .into_iter()
        .find(|m| m.virtual_path() == virtual_path)
        .map(|m| m.location)
        .ok_or_else(|| {
            if !complete {
                return CaptureError::format(format!("The archive listing reached its preview limit before {}. Extract the member locally and select it again.", virtual_path.display()));
            }
            CaptureError::format(format!(
                "{} no longer holds {}. The archive may have been replaced; drop it again.",
                archive.display(),
                virtual_path.strip_prefix(archive).unwrap_or(virtual_path).display()
            ))
        })
}

// ---------------------------------------------------------------------------------------------
// Opening a location, extraction

/// Opens a location's chain. Holds temporary files made for ZIPs that sit inside compressed
/// streams; they are removed when the opener is dropped.
struct Opener<'o> {
    dir: &'o Path,
    spills: Vec<PathBuf>,
    budget: Expansion,
    meter: Rc<Cell<u64>>,
}

impl Drop for Opener<'_> {
    fn drop(&mut self) {
        for p in &self.spills {
            let _ = fs::remove_file(p);
        }
    }
}

impl<'o> Opener<'o> {
    fn new(dir: &'o Path, budget: &Expansion) -> Opener<'o> {
        Opener { dir, budget: budget.clone(), spills: Vec::new(), meter: Rc::new(Cell::new(0)) }
    }

    /// The source at `location`, its display name and its archive's size.
    fn open(&mut self, location: &Location, observer: &mut dyn Observer) -> Result<(Src<'static>, String, u64)> {
        let input = Input::open_cancellable(&location.archive, &|| observer.cancelled())?;
        let total = input.len();
        let mut name = input.name().to_string();
        let mut src = Src::Slice { input, check: None };
        for step in &location.steps {
            if observer.cancelled() {
                return Err(CaptureError::Cancelled);
            }
            match step {
                Step::Gzip => {
                    src = gunzip(src, &name, &self.budget, Some(self.meter.clone()));
                    name = strip_gz(&name).to_string();
                }
                Step::Member(member) => {
                    let head = src.head(512).map_err(|e| from_io(e, &name))?;
                    src = match magic(&head) {
                        Some(SigKind::Zip) => {
                            let input = self.random_access(src, &name, observer)?;
                            let entries = zip_entries(&input)?;
                            let e = entries.iter().find(|e| &e.name == member).ok_or_else(|| missing(&name, member))?;
                            self.budget.check(e.size)?;
                            zip_open(&input, e, &self.budget)?
                        }
                        Some(SigKind::Tar) => match src {
                            Src::Slice { input, .. } => {
                                let e = tar_entries(&input)?.into_iter().find(|e| &e.name == member).ok_or_else(|| missing(&name, member))?;
                                Src::Slice { input: input.slice(short_name(&e.name), e.from, e.size)?, check: None }
                            }
                            Src::Stream { reader, .. } => self.tar_member(reader, &name, member, observer)?,
                        },
                        _ => return Err(missing(&name, member)),
                    };
                    name = short_name(member).to_string();
                }
            }
        }
        Ok((src, name, total))
    }

    /// Forward-only tar: read headers until `member`, then hand out a reader of its data that
    /// owns the stream.
    fn tar_member(&mut self, mut reader: Peekable<'static>, name: &str, member: &str, observer: &mut dyn Observer) -> Result<Src<'static>> {
        let mut cursor = TarCursor::default();
        let mut cancelled = || observer.cancelled();
        while let Some((n, size)) = cursor.next(&mut reader, &mut cancelled)? {
            if n == member {
                return Ok(Src::Stream { reader: Peekable::new(Exact { inner: reader, remaining: size }), size: Some(size) });
            }
            cursor.skip_data(&mut reader, size, &mut cancelled)?;
        }
        Err(missing(name, member))
    }

    /// A ZIP needs random access. One inside a compressed stream is first written to a
    /// temporary file in the output directory.
    fn random_access(&mut self, src: Src<'static>, name: &str, observer: &mut dyn Observer) -> Result<Input> {
        match src {
            Src::Slice { input, .. } => Ok(input),
            Src::Stream { reader, .. } => {
                fs::create_dir_all(self.dir)?;
                let path = self.dir.join(format!(".{}.{}.spill", sanitize(name), std::process::id()));
                self.spills.push(path.clone());
                copy_to(reader, &path, name, None, &self.meter, 0, &self.budget, observer)?;
                Input::open_cancellable(&path, &|| observer.cancelled())
            }
        }
    }
}

fn missing(archive: &str, member: &str) -> CaptureError {
    CaptureError::format(format!("{archive} has no member named {member}. The archive may have been replaced; drop it again."))
}

/// Stream `reader` into `path` through a fixed buffer, reporting progress and polling for
/// cancellation; the partial file is removed on any failure.
fn copy_to(
    mut reader: impl Read,
    path: &Path,
    name: &str,
    expected: Option<u64>,
    meter: &Rc<Cell<u64>>,
    archive_size: u64,
    budget: &Expansion,
    observer: &mut dyn Observer,
) -> Result<u64> {
    let result = (|| -> Result<u64> {
        budget.check(expected.unwrap_or(0))?;
        let mut out = File::create(path)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut written = 0u64;
        let mut reported = 0u64;
        loop {
            if observer.cancelled() {
                return Err(CaptureError::Cancelled);
            }
            let n = reader.read(&mut buf).map_err(|e| from_io(e, name))?;
            if n == 0 {
                break;
            }
            budget.charge(n as u64)?;
            out.write_all(&buf[..n])?;
            written += n as u64;
            if written - reported >= 8 << 20 {
                reported = written;
                let fraction = match expected {
                    Some(total) if total > 0 => Some(written as f32 / total as f32),
                    _ if archive_size > 0 => Some(meter.get() as f32 / archive_size as f32),
                    _ => None,
                };
                observer.progress(Progress::new(Stage::Unwrap, fraction, format!("Opening {name}")));
            }
        }
        out.sync_all()?;
        Ok(written)
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

/// Write the member at `location` into `dir` under its sanitised base name and return the
/// path. Written to a temporary name first; nothing is left behind on failure or cancel.
pub fn extract(location: &Location, dir: &Path, observer: &mut dyn Observer) -> Result<PathBuf> {
    extract_with_budget(location, dir, &Expansion::for_cache(dir), observer)
}

pub fn extract_with_budget(location: &Location, dir: &Path, budget: &Expansion, observer: &mut dyn Observer) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let mut opener = Opener::new(dir, budget);
    let (src, name, archive_size) = opener.open(location, observer)?;
    let expected = src.size();
    let target = dir.join(sanitize(&name));
    let part = dir.join(format!(".{}.{}.part", sanitize(&name), std::process::id()));
    observer.progress(Progress::new(Stage::Unwrap, Some(0.0), format!("Opening {name}")));
    let meter = opener.meter.clone();
    copy_to(src.into_reader(Some(meter.clone())), &part, &name, expected, &meter, archive_size, budget, observer)?;
    if let Err(e) = fs::rename(&part, &target) {
        let _ = fs::remove_file(&part);
        return Err(e.into());
    }
    observer.progress(Progress::new(Stage::Unwrap, Some(1.0), format!("Opening {name}")));
    Ok(target)
}

// ---------------------------------------------------------------------------------------------
// unwrapCapture

/// The result of [`unwrap_capture`].
#[derive(Debug, Clone)]
pub struct Unwrapped {
    /// A plain file to read: the input itself, or the member extracted into the directory.
    pub path: PathBuf,
    /// The name the workbench gives the file (its base name, `.gz` removed).
    pub name: String,
    pub location: Location,
    /// Companions that sat beside the heap dump in the same archive (one of each role at most).
    pub extra: Vec<Extra>,
}

/// A companion found next to the chosen member, not yet extracted. Pass `location` to
/// [`unwrap_capture`] with its `role` to use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub role: DumpKind,
    pub location: Location,
    pub name: String,
}

/// Descend from `start` to the single member that plays `role`, extracting it into `dir`.
/// Port of `unwrapCapture`: the same choice of member, the same limits, the same messages, and
/// the same notes (appended to `notes`, which the workbench showed as "Capture containers").
pub fn unwrap_capture(
    start: &Location,
    role: DumpKind,
    dir: &Path,
    notes: &mut Vec<String>,
    observer: &mut dyn Observer,
) -> Result<Unwrapped> {
    unwrap_with_budget(start, role, dir, notes, &Expansion::for_cache(dir), observer)
}

pub(crate) fn unwrap_with_budget(start: &Location, role: DumpKind, dir: &Path, notes: &mut Vec<String>, budget: &Expansion, observer: &mut dyn Observer) -> Result<Unwrapped> {
    let mut location = start.clone();
    let mut name = start.display_name();
    let mut extra: Vec<Extra> = Vec::new();
    let mut known_head: Option<Vec<u8>> = None;
    for depth in 0.. {
        if depth > MAX_DEPTH {
            return Err(CaptureError::format("Too many nested capture containers."));
        }
        let head = match known_head.take() {
            Some(head) => head,
            None => {
                let mut opener = Opener::new(dir, budget);
                let (mut src, _, _) = opener.open(&location, observer)?;
                src.head(512).map_err(|e| from_io(e, &name))?
            }
        };
        match magic(&head) {
            Some(SigKind::Gzip) => {
                observer.progress(Progress::new(Stage::Unwrap, None, format!("Decompressing {name}")));
                notes.push(format!("{name} · gzip"));
                location = location.join(Step::Gzip);
                name = strip_gz(&name).to_string();
            }
            Some(kind @ (SigKind::Zip | SigKind::Tar)) => {
                let entries = list_level(&location, kind, dir, budget, observer)?;
                let mut candidates: Vec<&(String, Vec<u8>)> = entries.iter().filter(|(n, _)| classify_name(n) == Some(role)).collect();
                if candidates.is_empty() && entries.len() == 1 {
                    candidates = entries.iter().collect();
                }
                if candidates.len() != 1 {
                    return Err(CaptureError::format(format!(
                        "{name} contains {} candidate {} files. Select a single capture member locally.",
                        candidates.len(),
                        role_word(role)
                    )));
                }
                if role == DumpKind::Phd {
                    for k in [DumpKind::Javacore, DumpKind::Snap, DumpKind::Core] {
                        let m: Vec<&(String, Vec<u8>)> = entries.iter().filter(|(n, _)| classify_name(n) == Some(k)).collect();
                        if m.len() == 1 && !extra.iter().any(|x| x.role == k) {
                            extra.push(Extra { role: k, location: location.join(Step::Member(m[0].0.clone())), name: short_name(&m[0].0).to_string() });
                        }
                        if m.len() > 1 {
                            notes.push(format!("Multiple {} members in {name} require an individual choice.", role_word(k)));
                        }
                    }
                }
                let (member, head) = candidates[0].clone();
                notes.push(format!("{name} · {member}"));
                observer.progress(Progress::new(Stage::Unwrap, None, format!("Opening {}", short_name(&member))));
                location = location.join(Step::Member(member.clone()));
                name = short_name(&member).to_string();
                known_head = Some(head);
            }
            Some(kind) if kind.is_unsupported_container() => {
                return Err(CaptureError::format(format!(
                    "Detected {} compression in {name}. Extract the original member locally and select it again.",
                    kind.label()
                )));
            }
            _ => break,
        }
    }
    let path = if location.steps.is_empty() { location.archive.clone() } else { extract_with_budget(&location, dir, budget, observer)? };
    Ok(Unwrapped { path, name, location, extra })
}

/// Names of the regular files at one ZIP or tar level, each with its first 512 bytes (errors
/// opening a member are raised when it is chosen, as the workbench did, so they are not here).
fn list_level(location: &Location, kind: SigKind, dir: &Path, budget: &Expansion, observer: &mut dyn Observer) -> Result<Vec<(String, Vec<u8>)>> {
    let mut opener = Opener::new(dir, budget);
    let (src, name, _) = opener.open(location, observer)?;
    match (kind, src) {
        (SigKind::Zip, src) => {
            let input = opener.random_access(src, &name, observer)?;
            Ok(zip_entries(&input)?
                .into_iter()
                .map(|e| {
                    // Encrypted or damaged members are reported when chosen, as the workbench did.
                    let head = zip_open(&input, &e, budget).ok().and_then(|mut s| s.head(512).ok()).unwrap_or_default();
                    (e.name, head)
                })
                .collect())
        }
        (_, Src::Slice { input, .. }) => {
            Ok(tar_entries(&input)?.into_iter().map(|e| (e.name.clone(), input.peek(e.from, e.size.min(512)).to_vec())).collect())
        }
        (_, Src::Stream { mut reader, .. }) => {
            let mut out = Vec::new();
            let mut cancelled = || observer.cancelled();
            tar_stream(&mut reader, &mut cancelled, |n, _, data| {
                let mut head = vec![0u8; 512];
                let got = read_up_to(data, &mut head).map_err(|e| from_io(e, n))?;
                head.truncate(got);
                out.push((n.to_string(), head));
                Ok(true)
            })?;
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(strip_gz("a.phd.GZ"), "a.phd");
        assert_eq!(strip_gz("a.tar.gzip"), "a.tar");
        assert_eq!(short_name("x/y\\z.txt"), "z.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("a:b?.phd. "), "a_b_.phd");
        assert_eq!(sanitize(".."), "member");
        assert_eq!(safe_components("../../evil/./x.txt"), ["evil", "x.txt"]);
        assert_eq!(safe_components("C:\\abs\\x"), ["C_", "abs", "x"]);
        let loc = Location::file("/d/a.tar.gz").join(Step::Gzip).join(Step::Member("../f/j.txt".into()));
        assert_eq!(loc.virtual_path(), PathBuf::from("/d/a.tar.gz/f/j.txt"));
        assert_eq!(loc.display_name(), "j.txt");
    }

    #[test]
    fn octal_fields() {
        assert_eq!(octal("0000644 "), Some(0o644));
        assert_eq!(octal(" 17x"), Some(0o17));
        assert_eq!(octal(""), None);
    }
}
