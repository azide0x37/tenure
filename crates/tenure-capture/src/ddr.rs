//! Finding the JVM inside a core: J9RAS, the DDR blob, structure layouts, array payloads.
//! Port of `work/browser-src/ddr.js` (`readDDR`, `compatibleLayout`, `arrayRecovery`).
//!
//! OpenJ9 keeps a description of its own native structures (the DDR blob) in process memory and
//! points to it from the `J9RAS` eyecatcher block. Discovery scans at most 64 MiB of file-backed
//! memory, in file order, for the eyecatcher; a candidate is accepted only when the blob parses,
//! `J9RAS` has the size the blob says, and the `J9JavaVM` it names points back at itself and at
//! that `J9RAS`. Object layout facts for array recovery are derived from the same blob and are
//! optional: a JVM can be identified without them.

use std::collections::HashMap;

use crate::catalog::Catalog;
use crate::hprof::{ArrayCheck, WINDOW};
use crate::input::read_uint;
use crate::phd::{Phd, Record, RecordKind, DESCRIPTOR, WIDTH};
use crate::syscore::Core;

/// One structure from the DDR blob: its size, field offsets and constants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeInfo {
    pub size: u32,
    pub fields: HashMap<String, u32>,
    pub constants: HashMap<String, u64>,
}

/// Object layout facts needed to read arrays and instances (`layout` in `readDDR`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Size of `J9IndexableObjectContiguous`: bytes before an array's first element.
    pub header: u64,
    /// Size of `J9Object`: bytes before an instance's first field.
    pub object_header: u64,
    /// Offset of the 32-bit array length.
    pub length_offset: u64,
    /// `objectAlignmentInBytes`.
    pub alignment: u64,
    /// Compressed-reference shift (0 without compressed references).
    pub shift: u32,
    /// Width of a reference field or array element.
    pub ref_width: u8,
    /// Width of the class word at the start of every object.
    pub class_width: u8,
    /// Clears the flag bits of a class word.
    pub class_mask: u64,
    /// Offset of `J9Class.classObject`.
    mirror_offset: u64,
}

impl Layout {
    /// The `java/lang/Class` object of the RAM class a class word points to (`mirror`).
    pub fn mirror(&self, core: &Core, raw: u64) -> Option<u64> {
        let ram = raw & self.class_mask;
        core.value(ram.checked_add(self.mirror_offset)?, core.width)
    }
}

/// The JVM found in a core.
#[derive(Debug, Clone)]
pub struct Ddr {
    /// `J9RAS.pid`.
    pub pid: u64,
    /// Address of the `J9JavaVM`.
    pub vm: u64,
    /// Address of `J9RAS`.
    pub ras: u64,
    /// The structures this reader uses, by name.
    pub types: HashMap<String, TypeInfo>,
    pub layout: Option<Layout>,
}

impl Ddr {
    /// Offset of `name.key`, checked to leave `w` bytes inside the structure (`field`).
    pub fn field(&self, name: &str, key: &str, w: u64) -> Option<u64> {
        field_in(&self.types, name, key, w)
    }

    pub fn constant(&self, name: &str, key: &str) -> Option<u64> {
        self.types.get(name)?.constants.get(key).copied()
    }
}

fn field_in(types: &HashMap<String, TypeInfo>, name: &str, key: &str, w: u64) -> Option<u64> {
    let t = types.get(name)?;
    let off = *t.fields.get(key)? as u64;
    (off + w <= t.size as u64).then_some(off)
}

const WANT: [&str; 20] = [
    "J9RAS",
    "J9JavaVM",
    "J9Class",
    "J9IndexableObjectContiguous",
    "J9BuildFlags",
    "J9Consts",
    "J9Object",
    "J9ROMClass",
    "J9ROMFieldShape",
    "J9ROMNameAndSignature",
    "J9FieldFlags",
    "J9JavaAccessFlags",
    "J9HiddenInstanceField",
    "J9MemorySegment",
    "J9MemorySegmentList",
    "J9ClassLoader",
    "J9VMThread",
    "J9Pool",
    "J9PoolPuddle",
    "J9PoolPuddleList",
];

/// `J9VMRAS\0` in ASCII and in EBCDIC.
const EYES: [[u8; 8]; 2] = [[74, 57, 86, 77, 82, 65, 83, 0], [209, 249, 229, 212, 217, 193, 226, 0]];

/// `readDDR`: find and verify the JVM in the first 64 MiB of file-backed memory, in file order.
pub fn read_ddr(core: &Core) -> Option<Ddr> {
    let integrity: [u8; 8] =
        if core.little_endian { [85, 170, 85, 170, 85, 170, 85, 170] } else { [170, 85, 170, 85, 170, 85, 170, 85] };
    let mut segments = core.spans().to_vec();
    segments.sort_by_key(|s| s.off);
    let file = core.file_len();
    let window = WINDOW as u64;
    let mut budget: i64 = 64 * WINDOW as i64;
    for seg in segments {
        let length = (seg.end - seg.addr).min(budget.max(0) as u64);
        let mut at = 0u64;
        while at < length {
            let start = seg.off.saturating_add(at);
            let n = (window + 15).min(length - at).min(file.saturating_sub(start));
            let data = core.raw(start, n).unwrap_or(&[]);
            for eye in &EYES {
                let mut i = 0usize;
                while i + 16 <= data.len() {
                    if data[i] == eye[0] && data[i..i + 8] == eye[..] && data[i + 8..i + 16] == integrity {
                        if let Some(found) = schema(core, seg.addr.wrapping_add(at + i as u64)) {
                            return Some(found);
                        }
                    }
                    i += 1;
                }
            }
            at += window;
        }
        budget -= length as i64;
        if budget <= 0 {
            break;
        }
    }
    None
}

/// Parse and verify the DDR blob that the `J9RAS` at `ra` points to (`schema`).
fn schema(core: &Core, ra: u64) -> Option<Ddr> {
    let w = core.width;
    let le = core.little_endian;
    let word = |addr: Option<u64>, size: u8| addr.and_then(|a| core.value(a, size));
    let ptr = word(ra.checked_add(24), w).filter(|&p| p != 0)?;
    let ras_size = word(ra.checked_add(20), 4).filter(|&s| s != 0)?;
    let (_, hdr) = core.lookup(ptr, 20)?;
    if hdr.len() != 20 {
        return None;
    }
    let u32_at = |b: &[u8], p: usize| read_uint(&b[p..p + 4], le);
    let version = u32_at(&hdr, 0);
    if !(version == 1 || version == 2) || hdr[5] != w {
        return None;
    }
    let hsize: u64 = if version == 2 && hdr[7] == 1 { 60 } else { 20 };
    let (structs, strings, count) = (u32_at(&hdr, 8), u32_at(&hdr, 12), u32_at(&hdr, 16));
    let total = hsize + structs + strings;
    if count == 0 || count > 100_000 || total > 32 * WINDOW as u64 || count * 20 > structs {
        return None;
    }
    let (_, mem) = core.lookup(ptr, total)?;
    if mem.len() as u64 != total {
        return None;
    }
    let mem: &[u8] = &mem;
    let u = |p: u64| read_uint(&mem[p as usize..p as usize + 4], le);
    let table = hsize + structs;
    // A bad string offset or length rejects the candidate, as the workbench's throw did.
    let text = |i: u64| -> Option<String> {
        if i == 0xffff_ffff {
            return Some(String::new());
        }
        if i + 2 > strings {
            return None;
        }
        let p = table + i;
        let n = read_uint(&mem[p as usize..p as usize + 2], le);
        if n > 512 || i + 2 + n > strings {
            return None;
        }
        Some(String::from_utf8_lossy(&mem[(p + 2) as usize..(p + 2 + n) as usize]).into_owned())
    };
    let mut types: HashMap<String, TypeInfo> = HashMap::new();
    let mut p = hsize;
    for _ in 0..count {
        if p + 20 > table {
            return None;
        }
        let name = text(u(p))?;
        let (size, nf, nc) = (u(p + 8), u(p + 12), u(p + 16));
        p += 20;
        if p + 12 * (nf + nc) > table {
            return None;
        }
        if WANT.contains(&name.as_str()) {
            let mut t = TypeInfo { size: size as u32, ..TypeInfo::default() };
            for j in 0..nf {
                let k = p + j * 12;
                t.fields.insert(text(u(k))?, u(k + 8) as u32);
            }
            for j in 0..nc {
                let k = p + (nf + j) * 12;
                t.constants.insert(text(u(k))?, read_uint(&mem[(k + 4) as usize..(k + 12) as usize], le));
            }
            types.insert(name, t);
        }
        p += 12 * (nf + nc);
    }
    if p != table {
        return None;
    }
    let wl = w as u64;
    let field = |name: &str, key: &str, width: u64| field_in(&types, name, key, width);
    let ras = types.get("J9RAS")?;
    if ras.size as u64 != ras_size || field("J9RAS", "ddrData", wl)? != 24 {
        return None;
    }
    let vm = word(ra.checked_add(field("J9RAS", "vm", wl)?), w).filter(|&v| v != 0)?;
    if word(vm.checked_add(field("J9JavaVM", "javaVM", wl)?), w) != Some(vm)
        || word(vm.checked_add(field("J9JavaVM", "j9ras", wl)?), w) != Some(ra)
    {
        return None;
    }
    let pid = word(ra.checked_add(field("J9RAS", "pid", wl)?), w).unwrap_or(0);
    // Number.isSafeInteger
    if pid == 0 || pid > (1u64 << 53) - 1 {
        return None;
    }
    let layout = object_layout(core, &types, vm);
    Some(Ddr { pid, vm, ras: ra, types, layout })
}

/// Object layout facts, when the blob has them and they are within the bounds the workbench
/// verified. `None` leaves the JVM identified but its objects unread.
fn object_layout(core: &Core, types: &HashMap<String, TypeInfo>, vm: u64) -> Option<Layout> {
    let w = core.width;
    let wl = w as u64;
    let field = |name: &str, key: &str, width: u64| field_in(types, name, key, width);
    let word = |addr: Option<u64>| addr.and_then(|a| core.value(a, w));
    let flags = &types.get("J9BuildFlags")?.constants;
    let align = types.get("J9Consts")?.constants.get("J9_REQUIRED_CLASS_ALIGNMENT").copied();
    let header = types.get("J9IndexableObjectContiguous");
    let compressed = flags.get("gc_compressedPointers") == Some(&1);
    let ref_width = if compressed { 4 } else { w };
    let class_width: u8 = if flags.get("interp_compressedObjectHeader") == Some(&1) { 4 } else { w };
    let shift = if compressed { word(vm.checked_add(field("J9JavaVM", "compressedPointersShift", wl)?)) } else { Some(0) };
    let alignment = word(vm.checked_add(field("J9JavaVM", "objectAlignmentInBytes", wl)?));
    let class_offset = field("J9IndexableObjectContiguous", "clazz", class_width as u64)?;
    let length_offset = field("J9IndexableObjectContiguous", "size", 4)?;
    let header = header?;
    let shift = shift.filter(|&s| s <= 16)?;
    let alignment = alignment.filter(|&a| a != 0 && a <= 256)?;
    let align = align.filter(|&a| a != 0 && a <= 4096 && a & (a - 1) == 0)?;
    if class_offset != 0
        || length_offset < class_width as u64
        || header.size > 32
        || header.fields.contains_key("dataAddr")
        || header.fields.contains_key("dataPointer")
    {
        return None;
    }
    let mirror_offset = field("J9Class", "classObject", wl)?;
    let object_header = types.get("J9Object")?.size as u64;
    Some(Layout {
        header: header.size as u64,
        object_header,
        length_offset,
        alignment,
        shift: shift as u32,
        ref_width,
        class_width,
        class_mask: !(align - 1),
        mirror_offset,
    })
}

/// `compatibleLayout`: typed recovery only for what was verified, an IBM Java 8 object layout
/// with a v6 J9 PHD from Linux, AIX or z/OS.
pub fn compatible_layout(core: &Core, phd: &Phd) -> bool {
    core.ddr.as_ref().is_some_and(|d| d.layout.is_some()) && phd.j9 && phd.version == 6 && java8_build(&phd.build)
}

/// `/^JRE (?:1\.)?8(?:\.0)?\s+(?:Linux|AIX|z\/?OS)\b/i`
fn java8_build(build: &str) -> bool {
    let b = build.as_bytes();
    let lower = |i: usize, s: &str| b.len() >= i + s.len() && b[i..i + s.len()].eq_ignore_ascii_case(s.as_bytes());
    if !lower(0, "JRE ") {
        return false;
    }
    let mut i = 4;
    if lower(i, "1.") {
        i += 2;
    }
    if !lower(i, "8") {
        return false;
    }
    i += 1;
    // `(?:\.0)?` then `\s+`: try both, as a backtracking regex would.
    let rest = |mut i: usize| -> bool {
        let start = i;
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i == start {
            return false;
        }
        for os in ["Linux", "AIX", "z/OS", "zOS"] {
            if lower(i, os) {
                let end = i + os.len();
                let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                if end == b.len() || !word(b[end]) {
                    return true;
                }
            }
        }
        false
    };
    (lower(i, ".0") && rest(i + 2)) || rest(i)
}

/// Array contents in core memory (`arrayRecovery`): per-array checks against the PHD before any
/// byte is used.
pub struct ArrayRecovery<'a> {
    pub core: &'a Core,
    pub layout: &'a Layout,
    /// Class ID of each primitive array class (`[Z` … `[J`) when the PHD names exactly one.
    prim_ids: [Option<u64>; 8],
}

impl<'a> ArrayRecovery<'a> {
    /// `None` unless the core's layout is one the workbench verified.
    pub fn new(core: &'a Core, phd: &Phd, cat: &Catalog) -> Option<ArrayRecovery<'a>> {
        if !compatible_layout(core, phd) {
            return None;
        }
        let layout = core.ddr.as_ref()?.layout.as_ref()?;
        let mut prim_ids = [None; 8];
        for (i, d) in DESCRIPTOR.iter().enumerate() {
            let mut it = cat.by_name(&format!("[{d}"));
            if let (Some(t), None) = (it.next(), it.next()) {
                prim_ids[i] = Some(t.id);
            }
        }
        Some(ArrayRecovery { core, layout, prim_ids })
    }

    /// `check`: whether the core holds the contents of the array record `r`.
    pub fn check(&self, phd: &Phd, cat: &Catalog, r: &Record) -> ArrayCheck {
        let (core, layout) = (self.core, self.layout);
        if r.length == 0 {
            return ArrayCheck::Empty;
        }
        let primitive = r.kind == RecordKind::PrimitiveArray;
        let element = if primitive { WIDTH[(r.type_id & 7) as usize] } else { layout.ref_width as u64 };
        let header = match core.lookup(r.id, layout.header) {
            Some((_, h)) if h.len() as u64 == layout.header => h,
            _ => return ArrayCheck::Fallback("missing header"),
        };
        let le = core.little_endian;
        let raw = read_uint(&header[..layout.class_width as usize], le);
        let mirror = layout.mirror(core, raw);
        let expected = if primitive { self.prim_ids[(r.type_id & 7) as usize] } else { cat.array_class(r.type_id) };
        match expected {
            Some(e) if e != 0 && mirror == Some(e) => {}
            _ => return ArrayCheck::Fallback("class mirror mismatch"),
        }
        let lo = layout.length_offset as usize;
        if read_uint(&header[lo..lo + 4], le) != r.length as u64 {
            return ArrayCheck::Fallback("length mismatch or arraylet");
        }
        let payload = r.length as u64 * element;
        let total = layout.header + payload;
        match r.size {
            Some(size) if size >= total && size - total <= 16u64.max(layout.alignment * 2) => {}
            _ => return ArrayCheck::Fallback("incompatible PHD footprint"),
        }
        if !core.contains(r.id, total) {
            return ArrayCheck::Fallback("payload outside file-backed memory");
        }
        let off = r.id + layout.header;
        if !primitive {
            let count = r.refs.count();
            let mut idx = 0u32;
            let mut start = 0u64;
            while start < r.length as u64 {
                let n = 16384u64.min(r.length as u64 - start);
                let Some(bytes) = core.read(off + start * element, n * element) else {
                    return ArrayCheck::Fallback("payload outside file-backed memory");
                };
                for tok in bytes.chunks_exact(element as usize) {
                    let tok = read_uint(tok, le);
                    if tok == 0 {
                        continue;
                    }
                    if idx >= count || (tok as u128) << layout.shift != phd.reference(&r.refs, idx) as u128 {
                        return ArrayCheck::Fallback("reference sequence differs");
                    }
                    idx += 1;
                }
                start += n;
            }
            if idx != count {
                return ArrayCheck::Fallback("missing PHD references");
            }
        }
        ArrayCheck::Core { off, element: element as u8, payload }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java8_builds() {
        for ok in [
            "JRE 1.8.0 Linux amd64-64 (build 8.0.6.11 - pxa6480sr6fp11-20200602_01(SR6 FP11))",
            "JRE 8 AIX ppc64-64",
            "jre 1.8.0 z/OS s390x-64",
            "JRE 8.0 zOS",
            "JRE 1.8 Linux",
        ] {
            assert!(java8_build(ok), "{ok}");
        }
        for bad in ["JRE 21 Mac OS X aarch64-64", "JRE 1.8.0 Windows 10", "JRE 1.8.0 Linuxish", "JRE 18 Linux", "JRE 1.8.0Linux"] {
            assert!(!java8_build(bad), "{bad}");
        }
    }
}
