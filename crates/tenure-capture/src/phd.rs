//! The PHD reader: header and records. Port of `Input.text`, `Phd` and `Phd.records` in
//! `work/browser-src/phd.js`.
//!
//! A PHD is read twice per run (catalogue, then HPROF writer), straight from the mapping. A
//! record is decoded into a caller-owned [`Record`] so the passes allocate nothing per object;
//! reference lists stay in the file and are read on demand through [`Phd::reference`].

use crate::error::{CaptureError, Result};
use crate::input::{read_uint, sign_extend, Input};

/// Java primitive types in PHD order (the 3-bit type code of a primitive array record).
pub const PRIMITIVE: [&str; 8] = ["boolean", "char", "float", "double", "byte", "short", "int", "long"];
/// Field descriptors in the same order.
pub const DESCRIPTOR: [&str; 8] = ["Z", "C", "F", "D", "B", "S", "I", "J"];
/// Element width in bytes, same order.
pub const WIDTH: [u64; 8] = [1, 2, 4, 8, 1, 2, 4, 8];

/// Descriptor of a primitive type name, including `void`, as the workbench's
/// `primitiveDescriptor` map.
pub fn primitive_descriptor(name: &str) -> Option<&'static str> {
    if name == "void" {
        return Some("V");
    }
    PRIMITIVE.iter().position(|p| *p == name).map(|i| DESCRIPTOR[i])
}

/// `0x…` in lower case, as the workbench prints addresses.
pub fn hex(v: u64) -> String {
    format!("0x{v:x}")
}

/// A parsed PHD header over a mapped file.
pub struct Phd {
    input: Input,
    pub version: u32,
    /// Pointer width in bytes, 4 or 8.
    pub width: u8,
    /// Written by an OpenJ9 / IBM J9 VM (flag 4).
    pub j9: bool,
    /// Hash codes are 2 bytes (J9 flag 2).
    pub short_hash: bool,
    /// Left shift applied to address gaps: 2 for J9 and v5, 3 otherwise.
    shift: u32,
    /// The JVM build string from header tag 4, or empty.
    pub build: String,
    /// Old J9 builds (`…0917`) wrote 8-byte primitive array headers as 4 bytes.
    pub old_primitive: bool,
    /// v4 J9 object arrays list their element class as the first reference.
    pub legacy_array: bool,
    body: u64,
}

impl std::fmt::Debug for Phd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Phd")
            .field("name", &self.input.name())
            .field("version", &self.version)
            .field("width", &self.width)
            .field("j9", &self.j9)
            .field("build", &self.build)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Class,
    Instance,
    ObjectArray,
    PrimitiveArray,
}

/// A reference list still in the file. Read entries with [`Phd::reference`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Refs {
    at: u64,
    n: u32,
    width: u8,
    skip: u8,
    reverse: bool,
    base: u64,
}

impl Refs {
    /// Number of references, after dropping a J9 self-type entry.
    pub fn count(&self) -> u32 {
        self.n - self.skip as u32
    }
}

/// One PHD record. Fields that do not apply to the kind are left at their defaults.
#[derive(Debug, Clone)]
pub struct Record {
    pub kind: RecordKind,
    pub id: u64,
    /// Class ID for instances and object arrays; primitive type code 0..=7 for primitive arrays.
    pub type_id: u64,
    pub refs: Refs,
    /// Array length.
    pub length: u32,
    /// Array footprint in bytes (v6 and later).
    pub size: Option<u64>,
    /// Class records: superclass ID, name and instance size.
    pub parent: u64,
    pub name: String,
    pub instance_size: u32,
}

impl Default for Record {
    fn default() -> Self {
        Record {
            kind: RecordKind::Instance,
            id: 0,
            type_id: 0,
            refs: Refs::default(),
            length: 0,
            size: None,
            parent: 0,
            name: String::new(),
            instance_size: 0,
        }
    }
}

impl Phd {
    /// Read the header. Fails on anything that is not a v4, v5 or v6 PHD.
    pub fn open(input: Input) -> Result<Phd> {
        let mut c = Cursor { input: &input, pos: 0 };
        if c.text()? != "portable heap dump" {
            crate::bail!("The heap input has no portable heap dump header");
        }
        let version = c.read(4)? as u32;
        if ![4, 5, 6].contains(&version) {
            crate::bail!("Unsupported PHD version {version}");
        }
        let flags = c.read(4)?;
        let width: u8 = if flags & 1 != 0 { 8 } else { 4 };
        let j9 = flags & 4 != 0;
        let short_hash = j9 && flags & 2 != 0;
        let shift = if j9 || version == 5 { 2 } else { 3 };
        let mut build = String::new();
        if c.read(1)? != 1 {
            crate::bail!("Invalid PHD header start");
        }
        loop {
            let tag = c.read(1)?;
            if tag == 2 {
                break;
            }
            match tag {
                1 | 3 => c.skip(8)?,
                4 => build = c.text()?,
                _ => crate::bail!("Unknown PHD header tag {tag}"),
            }
        }
        if c.read(1)? != 2 {
            crate::bail!("Invalid PHD dump start");
        }
        let body = c.pos;
        Ok(Phd {
            old_primitive: build.ends_with("0917"),
            legacy_array: version == 4 && j9,
            input,
            version,
            width,
            j9,
            short_hash,
            shift,
            build,
            body,
        })
    }

    pub fn input(&self) -> &Input {
        &self.input
    }

    pub fn name(&self) -> &str {
        self.input.name()
    }

    /// Size of the PHD in bytes, for progress fractions.
    pub fn len(&self) -> u64 {
        self.input.len()
    }

    pub fn is_empty(&self) -> bool {
        self.input.is_empty()
    }

    /// Start a pass over the records.
    pub fn records(&self) -> Records<'_> {
        Records {
            phd: self,
            c: Cursor { input: &self.input, pos: self.body },
            last: 0,
            cache: [0; 4],
            slot: 0,
            done: false,
        }
    }

    /// Reference `i` of `refs` (`i < refs.count()`).
    pub fn reference(&self, refs: &Refs, i: u32) -> u64 {
        debug_assert!(i < refs.count());
        let index = if refs.reverse { refs.n - i - 1 } else { i + refs.skip as u32 };
        self.target(refs, index)
    }

    fn target(&self, refs: &Refs, index: u32) -> u64 {
        let at = (refs.at + index as u64 * refs.width as u64) as usize;
        // Bounds were checked when the record was read.
        let raw = read_uint(&self.input.bytes()[at..at + refs.width as usize], false);
        self.relative(refs.base, sign_extend(raw, refs.width))
    }

    /// `base + (gap << shift)`, wrapped to the pointer width.
    fn relative(&self, base: u64, gap: i64) -> u64 {
        let v = base.wrapping_add((gap as u64) << self.shift);
        if self.width == 4 {
            v & 0xffff_ffff
        } else {
            v
        }
    }
}

/// A sequential reader with the workbench's truncation errors.
struct Cursor<'a> {
    input: &'a Input,
    pos: u64,
}

impl Cursor<'_> {
    fn read(&mut self, w: u8) -> Result<u64> {
        let v = self.input.uint(self.pos, w, false)?;
        self.pos += w as u64;
        Ok(v)
    }

    fn read_signed(&mut self, w: u8) -> Result<i64> {
        Ok(sign_extend(self.read(w)?, w))
    }

    fn skip(&mut self, n: u64) -> Result<()> {
        match self.pos.checked_add(n) {
            Some(end) if end <= self.input.len() => {
                self.pos = end;
                Ok(())
            }
            _ => Err(CaptureError::Truncated { offset: self.pos }),
        }
    }

    /// A u16-prefixed name: UTF-8, or the modified UTF-8 of `DataOutput.writeUTF`.
    fn text(&mut self) -> Result<String> {
        let n = self.read(2)?;
        let b = self.input.at(self.pos, n)?;
        self.pos += n;
        decode_name(b)
    }
}

/// UTF-8 first (like a fatal `TextDecoder`, which also drops a leading byte-order mark), then
/// modified UTF-8. Lone surrogates become U+FFFD, as they do when the workbench re-encodes them.
pub fn decode_name(b: &[u8]) -> Result<String> {
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(s.strip_prefix('\u{feff}').unwrap_or(s).to_string());
    }
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let a = b[i];
        i += 1;
        if a < 128 {
            units.push(a as u16);
            continue;
        }
        let len = if a & 224 == 192 {
            2
        } else if a & 240 == 224 {
            3
        } else {
            0
        };
        if len == 0 || i + len - 1 > b.len() {
            crate::bail!("Invalid modified UTF-8 in PHD name");
        }
        let mut c: u32 = (a & if len == 2 { 31 } else { 15 }) as u32;
        for _ in 1..len {
            let v = b.get(i).copied();
            i += 1;
            match v {
                Some(v) if v & 192 == 128 => c = (c << 6) | (v & 63) as u32,
                _ => crate::bail!("Invalid PHD name"),
            }
        }
        units.push(c as u16);
    }
    Ok(String::from_utf16_lossy(&units))
}

/// One pass over the records. Call [`Records::next`] with the same [`Record`] each time.
pub struct Records<'a> {
    phd: &'a Phd,
    c: Cursor<'a>,
    last: u64,
    cache: [u64; 4],
    slot: usize,
    done: bool,
}

impl Records<'_> {
    /// File offset of the next record, for progress.
    pub fn pos(&self) -> u64 {
        self.c.pos
    }

    fn address(&mut self, w: u8) -> Result<u64> {
        let gap = self.c.read_signed(w)?;
        Ok(self.phd.relative(self.last, gap))
    }

    fn word(&mut self) -> Result<u64> {
        self.c.read(self.phd.width)
    }

    fn remember(&mut self, t: u64) {
        self.cache[self.slot] = t;
        self.slot = (self.slot + 1) % 4;
    }

    fn hash(&mut self, explicit: bool) -> Result<()> {
        let n = if self.phd.short_hash {
            2
        } else if explicit {
            4
        } else {
            0
        };
        self.c.skip(n)
    }

    fn size(&mut self) -> Result<Option<u64>> {
        Ok(if self.phd.version >= 6 { Some(self.c.read(4)? * 4) } else { None })
    }

    /// `type_id` of `None` is the class-record case, which never drops an entry.
    fn refs(&mut self, addr: u64, type_id: Option<u64>, n: u64, width: u8, reverse: bool) -> Result<Refs> {
        let at = self.c.pos;
        self.c.skip(n * width as u64)?;
        let mut refs = Refs { at, n: n as u32, width, skip: 0, reverse, base: addr };
        if self.phd.j9 && n > 0 {
            if let Some(t) = type_id {
                if self.phd.target(&refs, 0) == t {
                    refs.skip = 1;
                }
            }
        }
        Ok(refs)
    }

    /// Read the next record into `r`. `Ok(false)` at the end-of-dump tag.
    pub fn next(&mut self, r: &mut Record) -> Result<bool> {
        if self.done {
            return Ok(false);
        }
        let tag = self.c.read(1)? as u8;
        if tag == 3 {
            self.done = true;
            return Ok(false);
        }
        r.size = None;
        r.length = 0;
        let mut length: Option<u64> = None;
        if tag >= 64 {
            r.kind = RecordKind::Instance;
            r.id = self.address(if tag & 4 != 0 { 2 } else { 1 })?;
            if tag >= 128 {
                r.type_id = self.cache[((tag >> 5) & 3) as usize];
            } else {
                r.type_id = self.word()?;
                self.remember(r.type_id);
            }
            self.hash(false)?;
            let n = (tag >> 3) & if tag >= 128 { 3 } else { 7 };
            r.refs = self.refs(r.id, Some(r.type_id), n as u64, 1 << (tag & 3), false)?;
        } else if tag >= 32 {
            let mut w = 1u8 << (tag & 3);
            if self.phd.old_primitive && w == 8 {
                w = 4;
            }
            r.kind = RecordKind::PrimitiveArray;
            r.id = self.address(w)?;
            length = Some(self.c.read(w)?);
            self.hash(false)?;
            r.type_id = ((tag >> 2) & 7) as u64;
            r.size = self.size()?;
            r.refs = Refs::default();
        } else {
            if !(4..=8).contains(&tag) {
                crate::bail!("Unknown PHD record {tag} at offset {}", self.c.pos - 1);
            }
            let f = self.c.read(1)? as u8;
            if tag == 7 {
                let w = if f & 16 != 0 { self.phd.width } else { 1 };
                r.kind = RecordKind::PrimitiveArray;
                r.id = self.address(w)?;
                length = Some(self.c.read(w)?);
                self.hash(f & 2 != 0)?;
                r.type_id = (f >> 5) as u64;
                r.size = self.size()?;
                r.refs = Refs::default();
            } else {
                r.id = self.address(1 << (f >> 6))?;
                let w = 1u8 << ((f >> 4) & 3);
                if tag == 6 {
                    r.kind = RecordKind::Class;
                    r.instance_size = self.c.read(4)? as u32;
                    self.hash(f & 8 != 0)?;
                    r.parent = self.word()?;
                    r.name = self.c.text()?;
                    let n = self.c.read(4)?;
                    r.refs = self.refs(r.id, None, n, w, false)?;
                } else {
                    r.type_id = self.word()?;
                    if tag == 4 {
                        self.remember(r.type_id);
                    }
                    self.hash(f & 2 != 0)?;
                    let n = self.c.read(4)?;
                    r.refs = self.refs(r.id, Some(r.type_id), n, w, tag != 4)?;
                    if tag == 4 {
                        r.kind = RecordKind::Instance;
                    } else {
                        r.kind = RecordKind::ObjectArray;
                        length = Some(if tag == 8 { self.c.read(4)? } else { n });
                        r.size = self.size()?;
                    }
                }
            }
        }
        // Checked once the whole record is read, as the workbench did.
        if r.id == 0 || length.is_some_and(|n| n > 0x7fff_ffff) {
            crate::bail!("Invalid object ID or Java array length at {}", hex(r.id));
        }
        if let Some(n) = length {
            r.length = n as u32;
        }
        self.last = r.id;
        Ok(true)
    }
}
