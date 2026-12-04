//! An independent reader that checks a written HPROF. Port of `ObjectIDs` and `validateHprof` in
//! `work/browser-src/validate.js`.
//!
//! It shares no code with the writer beyond [`Input`]: record boundaries, object identity,
//! class definitions, inherited field payload widths, root targets and (for our own exports)
//! counts against the PHD are all re-derived from the bytes. Object payloads are skipped, never
//! retained; object IDs go into a page bitmap that stays small for sparse heaps.

use std::collections::HashMap;
use std::hash::Hash;

use tenure_core::report::Validation;

use crate::catalog::{IdMap, IdSet};
use crate::error::{CaptureError, Result};
use crate::input::Input;
use crate::phd::hex;

/// A set of object IDs. Each 64 KiB page of aligned addresses starts as a short list and becomes
/// a 2 KiB bitmap once it holds 64 IDs; unaligned IDs go in a plain set.
#[derive(Default)]
pub struct ObjectIds {
    pages: IdMap<Page>,
    unaligned: IdSet,
}

enum Page {
    Sparse(Vec<u16>),
    Dense(Box<[u8; 2048]>),
}

impl ObjectIds {
    /// Whether `id` was present; adds it when `add`.
    pub fn has_or_add(&mut self, id: u64, add: bool) -> bool {
        if id & 3 != 0 {
            let old = self.unaligned.contains(&id);
            if add {
                self.unaligned.insert(id);
            }
            return old;
        }
        let page = id >> 16;
        let bit = ((id >> 2) & 16383) as u16;
        let Some(data) = self.pages.get_mut(&page) else {
            if add {
                self.pages.insert(page, Page::Sparse(vec![bit]));
            }
            return false;
        };
        match data {
            Page::Sparse(bits) => {
                if bits.contains(&bit) {
                    return true;
                }
                if !add {
                    return false;
                }
                bits.push(bit);
                if bits.len() == 64 {
                    let mut dense = Box::new([0u8; 2048]);
                    for &i in bits.iter() {
                        dense[(i >> 3) as usize] |= 1 << (i & 7);
                    }
                    *data = Page::Dense(dense);
                }
                false
            }
            Page::Dense(bytes) => {
                let (byte, mask) = ((bit >> 3) as usize, 1u8 << (bit & 7));
                let old = bytes[byte] & mask != 0;
                if add {
                    bytes[byte] |= mask;
                }
                old
            }
        }
    }

    pub fn contains(&mut self, id: u64) -> bool {
        self.has_or_add(id, false)
    }
}

/// Counts an export must reproduce: the PHD's, adjusted for anchors and recovered roots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Expected {
    pub classes: u64,
    pub instances: u64,
    pub object_arrays: u64,
    pub primitive_arrays: u64,
    pub roots: u64,
}

/// A map that remembers insertion order, so the first problem reported is the one the
/// workbench reported.
struct Ordered<K, V> {
    index: HashMap<K, usize>,
    items: Vec<(K, V)>,
}

impl<K: Hash + Eq + Copy, V> Ordered<K, V> {
    fn new() -> Self {
        Ordered { index: HashMap::new(), items: Vec::new() }
    }
    fn get(&self, k: &K) -> Option<&V> {
        self.index.get(k).map(|&i| &self.items[i].1)
    }
    fn get_mut(&mut self, k: &K) -> Option<&mut V> {
        self.index.get(k).map(|&i| &mut self.items[i].1)
    }
    fn contains(&self, k: &K) -> bool {
        self.index.contains_key(k)
    }
    fn set(&mut self, k: K, v: V) {
        match self.index.get(&k) {
            Some(&i) => self.items[i].1 = v,
            None => {
                self.index.insert(k, self.items.len());
                self.items.push((k, v));
            }
        }
    }
}

struct ClassDef {
    parent: u64,
    bytes: u64,
    total: Option<u64>,
}

#[derive(Default)]
struct Stats {
    classes: u64,
    instances: u64,
    object_arrays: u64,
    primitive_arrays: u64,
    roots: u64,
    segments: u64,
}

struct Reader<'a> {
    input: &'a Input,
    pos: u64,
    w: u8,
}

impl Reader<'_> {
    fn read(&mut self, n: u8) -> Result<u64> {
        let v = self.input.uint(self.pos, n, false)?;
        self.pos += n as u64;
        Ok(v)
    }
    fn id(&mut self) -> Result<u64> {
        self.read(self.w)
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
    /// Width of a value of HPROF basic type `t`.
    fn width(&self, t: u64) -> Result<u64> {
        const WIDTHS: [u64; 12] = [0, 0, 0, 0, 1, 2, 4, 8, 1, 2, 4, 8];
        let n = if t == 2 { self.w as u64 } else { WIDTHS.get(t as usize).copied().unwrap_or(0) };
        if n == 0 {
            crate::bail!("Invalid HPROF field type {t}");
        }
        Ok(n)
    }
}

/// Bytes after the subrecord ID for each root tag.
fn root_extra(tag: u8, w: u64) -> Option<u64> {
    Some(match tag {
        0xff | 5 | 7 | 137 | 138 | 139 | 140 | 141 | 144 => 0,
        1 => w,
        2 | 3 | 8 | 142 => 8,
        4 | 6 => 4,
        _ => return None,
    })
}

/// Check `input` as a binary HPROF. With `expected`, it must also be complete and closed (every
/// class loaded and defined) and its counts must match. `progress` gets the fraction read.
pub fn validate_hprof(
    input: &Input,
    expected: Option<&Expected>,
    progress: &mut dyn FnMut(f64) -> Result<()>,
) -> Result<Validation> {
    let head = input.peek(0, 40);
    let start = String::from_utf8_lossy(head);
    let start = start.split('\0').next().unwrap_or("").to_string();
    let supported = start.len() == 18
        && start.starts_with("JAVA PROFILE 1.0.")
        && matches!(start.as_bytes()[17], b'1' | b'2' | b'3');
    if !supported {
        crate::bail!("The file has no supported binary HPROF header.");
    }
    let mut b = Reader { input, pos: start.len() as u64 + 1, w: 4 };
    let w = b.read(4)?;
    if w != 4 && w != 8 {
        crate::bail!("Invalid HPROF identifier width {w}.");
    }
    b.w = w as u8;
    b.skip(8)?;

    let mut state = State {
        ids: ObjectIds::default(),
        defs: Ordered::new(),
        loaded: Ordered::new(),
        sizes: Ordered::new(),
        root_ids: Ordered::new(),
        stats: Stats::default(),
        sub_count: 0,
    };
    let mut top_at = b.pos;
    let mut sub_at = b.pos;
    let result = check(&mut b, &mut state, expected, &mut top_at, &mut sub_at, progress);
    match result {
        Ok(missing_roots) => {
            let s = &state.stats;
            Ok(Validation {
                bytes: input.len(),
                id_bytes: w as u8,
                version: start,
                classes: s.classes,
                instances: s.instances,
                object_arrays: s.object_arrays,
                primitive_arrays: s.primitive_arrays,
                roots: s.roots,
                segments: s.segments,
                missing_roots,
            })
        }
        Err(CaptureError::Cancelled) => Err(CaptureError::Cancelled),
        Err(CaptureError::Io(e)) => Err(CaptureError::Io(e)),
        Err(e) => Err(CaptureError::format(format!(
            "{e} HPROF record offset {}, last heap subrecord {}.",
            hex(top_at),
            hex(sub_at)
        ))),
    }
}

struct State {
    ids: ObjectIds,
    defs: Ordered<u64, ClassDef>,
    loaded: Ordered<u64, bool>,
    sizes: Ordered<u64, u64>,
    root_ids: Ordered<u64, ()>,
    stats: Stats,
    sub_count: u64,
}

fn add(ids: &mut ObjectIds, k: u64) -> Result<()> {
    if k == 0 || ids.has_or_add(k, true) {
        crate::bail!("Zero or duplicate object ID {}", hex(k));
    }
    Ok(())
}

fn values(b: &mut Reader<'_>, entries: u64, with_name: bool) -> Result<()> {
    for _ in 0..entries {
        b.skip(if with_name { b.w as u64 } else { 2 })?;
        let t = b.read(1)?;
        let n = b.width(t)?;
        b.skip(n)?;
    }
    Ok(())
}

fn heap(
    b: &mut Reader<'_>,
    s: &mut State,
    end: u64,
    sub_at: &mut u64,
    progress: &mut dyn FnMut(f64) -> Result<()>,
) -> Result<()> {
    let w = b.w as u64;
    let size = b.input.len().max(1) as f64;
    while b.pos < end {
        *sub_at = b.pos;
        let tag = b.read(1)? as u8;
        if tag == 0xfe {
            b.skip(4 + w)?;
            continue;
        }
        let k = b.id()?;
        if (0x20..=0x23).contains(&tag) || tag == 0xc3 {
            add(&mut s.ids, k)?;
            b.skip(4)?;
            match tag {
                0x20 => {
                    let parent = b.id()?;
                    b.skip(5 * w + 4)?;
                    let n = b.read(2)?;
                    values(b, n, false)?;
                    let n = b.read(2)?;
                    values(b, n, true)?;
                    let count = b.read(2)?;
                    let mut bytes = 0;
                    for _ in 0..count {
                        b.skip(w)?;
                        let t = b.read(1)?;
                        bytes += b.width(t)?;
                    }
                    s.defs.set(k, ClassDef { parent, bytes, total: None });
                    s.stats.classes += 1;
                }
                0x21 => {
                    let cls = b.id()?;
                    let n = b.read(4)?;
                    if let Some(&prior) = s.sizes.get(&cls) {
                        if prior != n {
                            crate::bail!("Inconsistent instance body sizes for class {}", hex(cls));
                        }
                    }
                    s.sizes.set(cls, n);
                    b.skip(n)?;
                    s.stats.instances += 1;
                }
                0x22 => {
                    let n = b.read(4)?;
                    let cls = b.id()?;
                    if !s.loaded.contains(&cls) {
                        s.loaded.set(cls, false);
                    }
                    b.skip(n * w)?;
                    s.stats.object_arrays += 1;
                }
                _ => {
                    let n = b.read(4)?;
                    let t = b.read(1)?;
                    if !(4..=11).contains(&t) {
                        crate::bail!("Invalid primitive array type {t}");
                    }
                    if tag != 0xc3 {
                        let width = b.width(t)?;
                        b.skip(n * width)?;
                    }
                    s.stats.primitive_arrays += 1;
                }
            }
        } else {
            let Some(extra) = root_extra(tag, w) else {
                crate::bail!("Unsupported heap subrecord {}", hex(tag as u64));
            };
            if k != 0 {
                s.root_ids.set(k, ());
            }
            b.skip(extra)?;
            s.stats.roots += 1;
        }
        if b.pos > end {
            crate::bail!("Heap subrecord extends past its segment.");
        }
        s.sub_count += 1;
        if s.sub_count.is_multiple_of(65536) {
            progress(b.pos as f64 / size)?;
        }
    }
    Ok(())
}

/// Inherited instance field bytes of `cls` (`total`), memoised along the chain.
fn total(defs: &mut Ordered<u64, ClassDef>, cls: u64) -> Result<u64> {
    let mut k = cls;
    let mut n = 0;
    let mut chain: Vec<u64> = Vec::new();
    let mut seen: IdSet = IdSet::default();
    while k != 0 {
        let Some(t) = defs.get(&k) else {
            crate::bail!("Missing superclass or instance class {}", hex(k));
        };
        if let Some(total) = t.total {
            n = total;
            break;
        }
        if !seen.insert(k) {
            crate::bail!("Cyclic superclass chain at {}", hex(k));
        }
        chain.push(k);
        k = t.parent;
    }
    while let Some(k) = chain.pop() {
        let t = defs.get_mut(&k).expect("in chain");
        n += t.bytes;
        t.total = Some(n);
    }
    Ok(n)
}

fn check(
    b: &mut Reader<'_>,
    s: &mut State,
    expected: Option<&Expected>,
    top_at: &mut u64,
    sub_at: &mut u64,
    progress: &mut dyn FnMut(f64) -> Result<()>,
) -> Result<u64> {
    let w = b.w as u64;
    let size = b.input.len();
    let (mut segmented, mut complete, mut heaps) = (false, false, 0u64);
    while b.pos < size {
        *top_at = b.pos;
        *sub_at = b.pos;
        let tag = b.read(1)? as u8;
        b.skip(4)?;
        let n = b.read(4)?;
        let end = b.pos + n;
        if end > size {
            crate::bail!("Truncated top-level record.");
        }
        match tag {
            1 => {
                if n < w {
                    crate::bail!("Short UTF-8 record.");
                }
                b.skip(n)?;
            }
            2 => {
                if n != 8 + 2 * w {
                    crate::bail!("Invalid LOAD_CLASS size.");
                }
                b.skip(4)?;
                let k = b.id()?;
                b.skip(4 + w)?;
                s.loaded.set(k, true);
            }
            0x0c | 0x1c => {
                if tag == 0x1c {
                    segmented = true;
                    complete = false;
                } else {
                    heaps += 1;
                }
                s.stats.segments += 1;
                heap(b, s, end, sub_at, progress)?;
            }
            0x2c => {
                if n != 0 {
                    crate::bail!("Nonempty HEAP_DUMP_END.");
                }
                complete = true;
            }
            _ => b.skip(n)?,
        }
        if b.pos != end {
            crate::bail!("Record length mismatch.");
        }
    }
    if s.stats.segments == 0 || (segmented && !complete && heaps == 0) {
        crate::bail!("Missing complete heap dump or final HEAP_DUMP_END.");
    }
    for i in 0..s.sizes.items.len() {
        let (k, n) = s.sizes.items[i];
        if total(&mut s.defs, k)? != n {
            crate::bail!("Instance body disagrees with inherited field layout for {}", hex(k));
        }
    }
    for i in 0..s.defs.items.len() {
        let k = s.defs.items[i].0;
        total(&mut s.defs, k)?;
        if expected.is_some() && s.loaded.get(&k) != Some(&true) {
            crate::bail!("Missing LOAD_CLASS for {}", hex(k));
        }
    }
    for &(k, defined) in &s.loaded.items {
        // Some external producers load classes outside this snapshot. Enforce closure on our exports.
        if (!defined || !s.defs.contains(&k)) && (expected.is_some() || !defined) {
            crate::bail!("Missing HPROF class definition or load record {}", hex(k));
        }
    }
    if let Some(e) = expected {
        let st = &s.stats;
        for (name, want, got) in [
            ("instances", e.instances, st.instances),
            ("objectArrays", e.object_arrays, st.object_arrays),
            ("primitiveArrays", e.primitive_arrays, st.primitive_arrays),
        ] {
            if want != got {
                crate::bail!("PHD / HPROF count mismatch for {name}");
            }
        }
        if st.classes != e.classes || st.roots != e.roots {
            crate::bail!("Exported class or root count mismatch.");
        }
    }
    let mut missing = 0;
    for &(k, ()) in &s.root_ids.items {
        if !s.ids.contains(k) {
            missing += 1;
        }
    }
    if expected.is_some() && missing > 0 {
        crate::bail!("Root IDs are absent from the exported object records.");
    }
    Ok(missing)
}
