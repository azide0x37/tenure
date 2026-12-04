//! Field names, static values and roots recovered from a core. Port of
//! `work/browser-src/core-fields.js` (`nativeAccess`, `vmRootCandidates`, `attachFields`,
//! `plan`, `recoveredInstance`).
//!
//! Everything read here comes from native VM structures located through the DDR blob, so every
//! read can fail. The workbench wrapped each unit of work (one list walk, one class) in
//! `try { … } catch {}`; here each such unit is a closure returning [`Miss`], and a miss drops
//! exactly what the workbench's throw dropped: partial results that were already stored stay.

use std::collections::HashMap;

use crate::catalog::{Catalog, ClassInfo, CoreClass, FieldDecl, FieldPlan, IdMap, IdSet, PlanPart, StaticValue};
use crate::ddr::{ArrayRecovery, Ddr, Layout};
use crate::hprof::{field_width, ArrayCheck, CoreSource, InstanceValues, JniRoot, WINDOW};
use crate::input::read_uint;
use crate::phd::{primitive_descriptor, Phd, Record};
use crate::syscore::Core;

/// A native read that failed: unmapped memory, a missing DDR field, an inconsistent structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Miss;

type R<T> = std::result::Result<T, Miss>;

/// Typed access to the VM's native memory (`nativeAccess`).
pub struct Native<'a> {
    pub core: &'a Core,
    pub ddr: &'a Ddr,
    pub layout: &'a Layout,
    w: u8,
}

fn add(p: u64, off: u64) -> R<u64> {
    p.checked_add(off).ok_or(Miss)
}

impl<'a> Native<'a> {
    /// `None` when the core has no verified JVM with an object layout.
    pub fn new(core: &'a Core) -> Option<Native<'a>> {
        let ddr = core.ddr.as_ref()?;
        let layout = ddr.layout.as_ref()?;
        Some(Native { core, ddr, layout, w: core.width })
    }

    fn field(&self, t: &str, k: &str, n: u8) -> R<u64> {
        self.ddr.field(t, k, n as u64).ok_or(Miss)
    }

    fn read(&self, p: u64, n: u8) -> R<u64> {
        self.core.value(p, n).ok_or(Miss)
    }

    fn word(&self, p: u64) -> R<u64> {
        self.read(p, self.w)
    }

    /// `get(p, t, k, n)`: the `n`-byte field `t.k` of the structure at `p`.
    fn get_n(&self, p: u64, t: &str, k: &str, n: u8) -> R<u64> {
        self.read(add(p, self.field(t, k, n)?)?, n)
    }

    fn get(&self, p: u64, t: &str, k: &str) -> R<u64> {
        self.get_n(p, t, k, self.w)
    }

    /// A self-relative pointer of `n` bytes at `p`: 0 stays 0 (`rel`).
    fn rel(&self, p: u64, n: u8) -> R<u64> {
        let d = self.core.signed(p, n).ok_or(Miss)?;
        if d == 0 {
            Ok(0)
        } else {
            p.checked_add_signed(d).ok_or(Miss)
        }
    }

    /// A `J9UTF8`: 16-bit length, then bytes (`text`).
    fn text(&self, p: u64) -> R<String> {
        if p == 0 {
            return Err(Miss);
        }
        let n = self.read(p, 2)?;
        let b = self.core.read(add(p, 2)?, n).ok_or(Miss)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }

    fn size_of(&self, t: &str) -> R<u64> {
        self.ddr.types.get(t).map(|t| t.size as u64).ok_or(Miss)
    }
}

/// Root candidates found by walking VM structures (`vmRootCandidates`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootCandidates {
    /// `java/lang/Thread` objects of the VM thread list, in list order, without repeats.
    pub threads: Vec<u64>,
    /// Occupied JNI global reference slots.
    pub jni: Vec<JniRoot>,
    /// What could not be walked to the end.
    pub issues: Vec<&'static str>,
}

/// `vmRootCandidates`: the VM thread ring and the JNI global reference pool.
pub fn vm_root_candidates(a: &Native<'_>) -> RootCandidates {
    let mut out = RootCandidates::default();
    let vm = a.ddr.vm;
    let w = a.w;
    let mut thread_set = IdSet::default();
    let threads = (|| -> R<()> {
        let head = a.get(vm, "J9JavaVM", "mainThread")?;
        let mut seen = IdSet::default();
        let mut p = head;
        while p != 0 {
            if seen.contains(&p) {
                if p != head {
                    return Err(Miss); // partial thread ring
                }
                break;
            }
            if seen.len() >= 100_000 {
                return Err(Miss); // thread limit
            }
            seen.insert(p);
            let id = a.get(p, "J9VMThread", "threadObject")?;
            if id != 0 && thread_set.insert(id) {
                out.threads.push(id);
            }
            p = a.get(p, "J9VMThread", "linkNext")?;
        }
        Ok(())
    })();
    if threads.is_err() {
        out.issues.push("VM thread list incomplete");
    }
    let jni = (|| -> R<()> {
        let pool = a.get(vm, "J9JavaVM", "jniGlobalReferences")?;
        if pool == 0 {
            return Ok(());
        }
        let ws = |p: u64, t: &str, k: &str, n: u8| -> R<u64> { a.rel(add(p, a.field(t, k, n)?)?, n) };
        let list = ws(pool, "J9Pool", "puddleList", w)?;
        let cap = a.get(pool, "J9Pool", "elementsPerPuddle")?;
        let step = a.get(pool, "J9Pool", "elementSize")?;
        if cap == 0 || cap > 10_000_000 || step != w as u64 {
            return Err(Miss); // unexpected JNI pool layout
        }
        let mut seen = IdSet::default();
        let mut p = ws(list, "J9PoolPuddleList", "nextPuddle", w)?;
        while p != 0 {
            if seen.contains(&p) || seen.len() >= 100_000 {
                return Err(Miss); // bad JNI pool chain
            }
            seen.insert(p);
            let used = a.get(p, "J9PoolPuddle", "usedElements")?;
            if used > cap {
                return Err(Miss); // invalid occupancy
            }
            let first = ws(p, "J9PoolPuddle", "firstElementAddress", 4)?;
            let mask = add(p, a.size_of("J9PoolPuddle")?)?;
            let (mut occupied, mut bits) = (0u64, 0u64);
            let mut local = Vec::new();
            let mut i = 0u64;
            while i < cap && occupied < used {
                if i.is_multiple_of(32) {
                    bits = a.read(add(mask, (i >> 5) * 4)?, 4)?;
                }
                if (bits >> (31 - i % 32)) & 1 == 0 {
                    occupied += 1;
                    let slot = add(first, i.checked_mul(step).ok_or(Miss)?)?;
                    let id = a.word(slot)?;
                    if id != 0 {
                        local.push(JniRoot { id, slot });
                    }
                }
                i += 1;
            }
            if occupied != used {
                return Err(Miss); // incomplete JNI bitmap
            }
            out.jni.extend(local);
            p = ws(p, "J9PoolPuddle", "nextPuddle", w)?;
        }
        Ok(())
    })();
    if jni.is_err() {
        out.issues.push("JNI global pool incomplete");
    }
    out
}

/// Counts from [`attach_fields`] (`meta`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FieldMeta {
    pub named_classes: u64,
    pub instance_fields: u64,
    pub static_fields: u64,
    /// Classes of the two VM-designated permanent loaders, written as sticky-class roots.
    pub sticky: u64,
    pub loaders: u64,
}

/// Where one named field sits in an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSlot {
    /// Byte offset from the object address.
    pub offset: u64,
    pub read_width: u8,
    pub reference: bool,
}

/// How to read the named fields of an instance of one class (`t.ram` with `t.fieldPlan.all`
/// and `readEnd`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceLayout {
    /// The class's RAM class address: an instance's class word must point here.
    pub ram: u64,
    /// The class's own fields first, then each superclass's, as the plan's parts.
    pub all: Vec<FieldSlot>,
    pub read_end: u64,
}

/// What [`attach_fields`] learned besides what it stored on the catalogue.
#[derive(Debug, Clone, Default)]
pub struct FieldRecovery {
    pub meta: FieldMeta,
    /// Classes whose instances can have named values read, by class ID.
    pub layouts: IdMap<InstanceLayout>,
}

/// One field shape from a ROM class.
#[derive(Debug, Clone)]
struct RomField {
    name: String,
    hprof_type: u8,
    /// 0 reference, 1 eight-byte scalar, 2 four-byte-slot scalar (`family`).
    kind: u8,
    is_static: bool,
    contended: bool,
    offset: u64,
    read_width: u8,
}

fn field_type(sig: &str) -> Option<u8> {
    Some(match sig.chars().next()? {
        'L' | '[' => 2,
        'Z' => 4,
        'C' => 5,
        'F' => 6,
        'D' => 7,
        'B' => 8,
        'S' => 9,
        'I' => 10,
        'J' => 11,
        _ => return None,
    })
}

fn family(t: u8) -> u8 {
    match t {
        2 => 0,
        7 | 11 => 1,
        _ => 2,
    }
}

/// Classes found in native memory in the workbench's `Map` order: first insertion fixes the
/// position, a later `set` replaces the value.
#[derive(Default)]
struct Ordered {
    items: Vec<(u64, u64)>,
    at: IdMap<usize>,
}

impl Ordered {
    fn set(&mut self, id: u64, ram: u64) {
        match self.at.get(&id) {
            Some(&i) => self.items[i].1 = ram,
            None => {
                self.at.insert(id, self.items.len());
                self.items.push((id, ram));
            }
        }
    }
    fn has(&self, id: u64) -> bool {
        self.at.contains_key(&id)
    }
}

/// `list`: follow `next` from `start` until 0, a repeat or `max` items.
fn walk(start: u64, max: usize, mut next: impl FnMut(u64) -> R<u64>, mut visit: impl FnMut(u64) -> R<()>) -> R<()> {
    let mut seen = IdSet::default();
    let mut p = start;
    while p != 0 && !seen.contains(&p) && seen.len() < max {
        seen.insert(p);
        visit(p)?;
        p = next(p)?;
    }
    Ok(())
}

fn core_of(cat: &mut Catalog, id: u64) -> Option<&mut CoreClass> {
    Some(cat.class_mut(id)?.core.get_or_insert_with(Default::default))
}

/// `attachFields`: read the VM's class tables and store on `cat` what the core adds: permanent
/// (sticky) classes, loader links, static values, declared instance fields and the resulting
/// field plans. Classes whose native data is missing or unfamiliar keep the PHD projection.
pub fn attach_fields(a: &Native<'_>, cat: &mut Catalog) -> FieldRecovery {
    const C: &str = "J9Class";
    const R_: &str = "J9ROMClass";
    const F: &str = "J9ROMFieldShape";
    const H: &str = "J9HiddenInstanceField";
    let mut out = FieldRecovery::default();
    let (w, vm, layout, types) = (a.w, a.ddr.vm, a.layout, &a.ddr.types);
    let wl = w as u64;
    let bits = types.get("J9FieldFlags").map(|t| &t.constants);
    let seg_type = a.ddr.constant("J9MemorySegment", "MEMORY_TYPE_RAM_CLASS").unwrap_or(0);
    let depth_mask = a.ddr.constant("J9Consts", "J9_JAVA_CLASS_DEPTH_MASK").unwrap_or(0);
    let Some(bits) = bits else { return out };
    if seg_type == 0 || depth_mask == 0 || layout.alignment != 8 {
        return out;
    }
    let flag = |k: &str| bits.get(k).copied().unwrap_or(0);
    let rw = layout.ref_width as i128;
    let hdr = layout.object_header as i128;
    let no_lock = if w == 8 { u64::MAX } else { u32::MAX as u64 };

    // Start with mirrors in the RAM-class list. Every class retained below is checked against
    // its PHD ID and ROM name.
    let mut native = Ordered::default();
    let _ = (|| -> R<()> {
        let (l, s) = ("J9MemorySegmentList", "J9MemorySegment");
        let ls = a.get(vm, "J9JavaVM", "classMemorySegments")?;
        walk(
            a.get(ls, l, "nextSegment")?,
            200_000,
            |s_| a.get(s_, s, "nextSegment"),
            |seg| {
                if a.get(seg, s, "type")? & seg_type == 0 {
                    return Ok(());
                }
                // Unmapped RAM class data in this segment leaves the rest of the walk intact.
                let _ = (|| -> R<()> {
                    walk(
                        a.word(a.get(seg, s, "heapBase")?)?,
                        200_000,
                        |p| a.get(p, C, "nextClassInSegment"),
                        |p| {
                            let id = a.get(p, C, "classObject")?;
                            if cat.contains(id) {
                                native.set(id, p);
                            }
                            Ok(())
                        },
                    )
                })();
                Ok(())
            },
        )
    })();
    // Then class pointers from the PHD's example objects.
    let examples: Vec<(u64, u64)> = cat.examples().collect();
    for (ty, id) in examples {
        if native.has(ty) {
            continue;
        }
        if let Ok(raw) = a.read(id, layout.class_width) {
            if layout.mirror(a.core, raw) == Some(ty) {
                native.set(ty, raw & layout.class_mask);
            }
        }
    }

    // RootScanner treats RAM classes of these two VM-designated loaders as strong roots. The
    // stored class mirror must be an actual class declaration in this PHD.
    let mut permanent = IdSet::default();
    for k in ["systemClassLoader", "applicationClassLoader"] {
        if let Ok(address) = a.get(vm, "J9JavaVM", k) {
            if address != 0 {
                permanent.insert(address);
            }
        }
    }
    let mut loader_objects: IdMap<u64> = IdMap::default();
    for &(id, ram) in &native.items {
        let _ = (|| -> R<()> {
            let anchor = cat.class(id).map_err(|_| Miss)?.anchor;
            let loader = a.get(ram, C, "classLoader")?;
            if loader == 0 || anchor {
                return Ok(());
            }
            if permanent.contains(&loader) {
                cat.class_mut(id).ok_or(Miss)?.sticky = true;
                out.meta.sticky += 1;
            }
            #[allow(clippy::map_entry)] // the value is computed with `?` and reads `cat`
            if !loader_objects.contains_key(&loader) {
                let v = a.get(loader, "J9ClassLoader", "classLoaderObject")?;
                let mut cls = if v != 0 {
                    let raw = a.read(v, layout.class_width)?;
                    layout.mirror(a.core, raw).and_then(|m| cat.class(m).ok())
                } else {
                    None
                };
                while let Some(c) = cls {
                    if c.name == "java/lang/ClassLoader" {
                        break;
                    }
                    cls = cat.class(c.parent).ok();
                }
                loader_objects.insert(loader, if cls.is_some() { v } else { 0 });
            }
            let v = loader_objects[&loader];
            let t = cat.class_mut(id).ok_or(Miss)?;
            if v != 0 && t.refs.contains(&v) && (t.loader == 0 || v == t.loader) {
                t.loader = v;
                out.meta.loaders += 1;
            }
            Ok(())
        })();
    }

    let mut hidden: HashMap<String, Vec<u64>> = HashMap::new();
    let shapes_of_hidden = (|| -> R<(u64, u64)> {
        walk(
            a.get(vm, "J9JavaVM", "hiddenInstanceFields")?,
            200_000,
            |p| a.get(p, H, "next"),
            |p| {
                let n = a.get(p, H, "className")?;
                let key = if n != 0 { a.text(n)? } else { String::new() };
                let shape = a.get(p, H, "shape")?;
                let m = a.get_n(shape, F, "modifiers", 4)?;
                hidden.entry(key).or_default().push(m);
                Ok(())
            },
        )?;
        Ok((a.get(vm, "J9JavaVM", "hiddenLockwordFieldShape")?, a.get(vm, "J9JavaVM", "hiddenFinalizeLinkFieldShape")?))
    })();
    let (all_hidden, lock_shape, final_shape) = match shapes_of_hidden {
        Ok((l, f)) => (true, l, f),
        Err(_) => (false, 0, 0),
    };
    let obj = flag("J9FieldFlagObject");
    let dbl = flag("J9FieldSizeDouble");
    let classify = |m: u64| -> u8 {
        if m & obj != 0 {
            0
        } else if m & dbl != 0 {
            1
        } else {
            2
        }
    };
    let hidden_mod = |p: u64| a.get_n(p, F, "modifiers", 4);

    let shapes = |rom: u64| -> R<Vec<RomField>> {
        let n = a.get_n(rom, R_, "romFieldCount", 4)?;
        let end = add(rom, a.get_n(rom, R_, "romSize", 4)?)?;
        if n > 65535 {
            return Err(Miss); // Field count exceeds HPROF limits.
        }
        let mut p = a.rel(add(rom, a.field(R_, "romFields", 4)?)?, 4)?;
        let mut fields = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let fsize = a.size_of(F)?;
            if p < rom || add(p, fsize)? > end {
                return Err(Miss); // ROM field outside class
            }
            let ns = add(p, a.field(F, "nameAndSignature", 8)?)?;
            let m = a.get_n(p, F, "modifiers", 4)?;
            let name = a.text(a.rel(add(ns, a.field("J9ROMNameAndSignature", "name", 4)?)?, 4)?)?;
            let sig = a.text(a.rel(add(ns, a.field("J9ROMNameAndSignature", "signature", 4)?)?, 4)?)?;
            let ty = field_type(&sig);
            let Some(ty) = ty.filter(|&t| !name.is_empty() && family(t) == classify(m) && m & flag("J9FieldFlagFlattened") == 0)
            else {
                return Err(Miss); // Unsupported ROM field shape
            };
            fields.push(RomField {
                name,
                hprof_type: ty,
                kind: family(ty),
                is_static: m & 8 != 0,
                contended: m & flag("J9FieldFlagIsContended") != 0,
                offset: 0,
                read_width: 0,
            });
            p = add(p, fsize)?;
            if m & flag("J9FieldFlagConstant") != 0 {
                p = add(p, if m & dbl != 0 { 8 } else { 4 })?;
            }
            if m & flag("J9FieldFlagHasGenericSignature") != 0 {
                p = add(p, 4)?;
            }
            for tag in ["J9FieldFlagHasFieldAnnotations", "J9FieldFlagHasTypeAnnotations"] {
                if m & flag(tag) != 0 {
                    let n = a.read(p, 4)?;
                    p = add(p, 4 + ((n + 3) & !3))?;
                }
            }
            if p > end {
                return Err(Miss); // Invalid ROM field annotations
            }
        }
        Ok(fields)
    };

    let mut ram_of: IdMap<u64> = IdMap::default();
    let mut local_slots: IdMap<Vec<(FieldSlot, u8)>> = IdMap::default();
    for &(id, ram) in &native.items {
        let Ok(t) = cat.class(id) else { continue };
        if t.name.starts_with('[') || primitive_descriptor(&t.name).is_some() {
            continue;
        }
        let (name, parent, slots, inherited) = (t.name.clone(), t.parent, t.slots, t.inherited);
        let refs = t.refs.clone();
        let _ = (|| -> R<()> {
            let rom = a.get(ram, C, "romClass")?;
            if a.text(a.rel(add(rom, a.field(R_, "className", 4)?)?, 4)?)? != name {
                return Ok(());
            }
            let depth = a.get(ram, C, "classDepthAndFlags")? & depth_mask;
            let sup = if depth != 0 {
                let at = (depth - 1).checked_mul(wl).ok_or(Miss)?;
                a.word(add(a.get(ram, C, "superclasses")?, at)?)?
            } else {
                0
            };
            let sup_class = if sup != 0 { a.get(sup, C, "classObject")? } else { 0 };
            if sup_class != parent {
                return Ok(());
            }
            ram_of.insert(id, ram);
            let fields = shapes(rom)?;

            // staticFields
            let statics: Vec<&RomField> = fields.iter().filter(|f| f.is_static).collect();
            if !statics.is_empty() {
                let base = a.get(ram, C, "ramStatics")?;
                let obj_count = a.get_n(rom, R_, "objectStaticCount", 4)?;
                let single = a.get_n(rom, R_, "singleScalarStaticCount", 4)?;
                if base != 0 {
                    let mut counts = [0u64; 3];
                    let mut result = Vec::new();
                    let mut left = refs.clone();
                    let dstart = ((obj_count + single) * wl).div_ceil(8) * 8;
                    for f in &statics {
                        let i = counts[f.kind as usize];
                        counts[f.kind as usize] += 1;
                        let (off, width) = match f.kind {
                            0 => (i * wl, w),
                            1 => (dstart + i * 8, 8),
                            _ => ((obj_count + i) * wl, 4),
                        };
                        let Some(v) = base.checked_add(off).and_then(|at| a.core.value(at, width)) else { continue };
                        if f.kind == 0 && v != 0 {
                            match left.iter().position(|&r| r == v) {
                                Some(ix) => {
                                    left.remove(ix);
                                }
                                None => continue,
                            }
                        }
                        result.push(StaticValue { name: f.name.clone(), hprof_type: f.hprof_type, value: v });
                    }
                    let consistent = counts[0] == obj_count
                        && counts[2] == single
                        && counts[1] == a.get_n(rom, R_, "doubleScalarStaticCount", 4)?;
                    if consistent && result.len() + left.len() <= 65535 {
                        out.meta.static_fields += result.len() as u64;
                        let core = core_of(cat, id).ok_or(Miss)?;
                        core.statics = result;
                        core.remaining_refs = Some(left);
                    }
                }
            }

            // instanceFields
            let mut local: Vec<RomField> = fields.into_iter().filter(|f| !f.is_static).collect();
            if !all_hidden
                || local.is_empty()
                || local.iter().any(|f| f.contended)
                || local.len() as u64 + (slots - inherited) as u64 + 1 > 65535
            {
                return Ok(());
            }
            let contended = types.get("J9JavaAccessFlags").ok_or(Miss)?.constants.get("J9AccClassIsContended").copied();
            if let Some(c) = contended.filter(|&c| c != 0) {
                if a.get_n(rom, R_, "extraModifiers", 4)? & c != 0 {
                    return Ok(());
                }
            }
            let size = a.get(ram, C, "totalInstanceSize")? as i128;
            let lock = a.get(ram, C, "lockOffset")?;
            let native_back = a.get(ram, C, "backfillOffset")? as i128;
            if size > 16 * WINDOW as i128 || size < 4 {
                return Ok(());
            }
            let mut super_size = if sup != 0 { a.get(sup, C, "totalInstanceSize")? as i128 } else { 0 };
            let mut back: i128 = if sup != 0 { a.get(sup, C, "backfillOffset")? as i128 - hdr } else { -1 };
            if back == super_size {
                back = -1;
            }
            let sl = if sup != 0 { a.get(sup, C, "lockOffset")? } else { no_lock };
            let mut hidden_mods: Vec<u64> = hidden.get("").cloned().unwrap_or_default();
            hidden_mods.extend(hidden.get(&name).into_iter().flatten().copied());
            let parent_is_object = cat.class(parent).is_ok_and(|p| p.name == "java/lang/Object");
            if sup != 0 && sl != no_lock && sl != lock && parent_is_object {
                super_size -= if classify(hidden_mod(lock_shape)?) == 1 { 8 } else { 4 };
                if back >= 0 {
                    super_size -= 4;
                    back = -1;
                }
            }
            if lock != no_lock && lock != sl {
                hidden_mods.push(hidden_mod(lock_shape)?);
            }
            if a.get(ram, C, "finalizeLinkOffset")? != 0 && !(sup != 0 && a.get(sup, C, "finalizeLinkOffset")? != 0) {
                hidden_mods.push(hidden_mod(final_shape)?);
            }
            if super_size < 0 {
                return Ok(());
            }
            let (mut counts, mut decl) = ([0i128; 3], [0i128; 3]);
            for f in &local {
                decl[f.kind as usize] += 1;
            }
            for &m in &hidden_mods {
                counts[classify(m) as usize] += 1;
            }
            for i in 0..3 {
                counts[i] += decl[i];
            }
            let mut start = super_size;
            if (hdr + start) % 8 != 0 && (counts[1] != 0 || (rw > 4 && counts[0] != 0)) {
                back = start;
                start += 4;
            }
            let fill: i128 = if back < 0 {
                -1
            } else if decl[2] != 0 {
                2
            } else if rw == 4 && decl[0] != 0 {
                0
            } else if counts[2] != 0 {
                2
            } else if rw == 4 && counts[0] != 0 {
                0
            } else {
                -1
            };
            let mut total = start + counts[0] * rw + counts[1] * 8 + counts[2] * 4 - if fill >= 0 { 4 } else { 0 };
            let mut child_back = if fill >= 0 { -1 } else { back };
            if (total + hdr) % 8 != 0 {
                child_back = total;
                total += 4;
            }
            if total != size || (if child_back < 0 { size + hdr } else { child_back + hdr }) != native_back {
                return Ok(());
            }
            let mut offset =
                [start + counts[1] * 8, start, start + counts[1] * 8 + rw * (counts[0] - if fill == 0 { 1 } else { 0 })];
            let mut used = false;
            let desc = a.get(ram, C, "instanceDescription")?;
            for f in local.iter_mut() {
                let k = f.kind as usize;
                let width: i128 = match f.kind {
                    0 => rw,
                    1 => 8,
                    _ => 4,
                };
                let o = if !used && fill == f.kind as i128 {
                    used = true;
                    back
                } else {
                    let o = offset[k];
                    offset[k] += width;
                    o
                };
                f.offset = (hdr + o).max(0) as u64;
                f.read_width = width as u8;
                if o < 0 || o + width > size {
                    return Ok(());
                }
                let index = (o / rw) as u64;
                let word_bits = wl * 8;
                let word = if desc & 1 != 0 {
                    desc >> 1
                } else {
                    a.word(add(desc, (index / word_bits).checked_mul(wl).ok_or(Miss)?)?)?
                };
                let bit = word.checked_shr((index % word_bits) as u32).unwrap_or(0) & 1;
                if (f.kind == 0) != (bit != 0) {
                    return Ok(());
                }
            }
            out.meta.instance_fields += local.len() as u64;
            out.meta.named_classes += 1;
            let core = core_of(cat, id).ok_or(Miss)?;
            core.local = local.iter().map(|f| FieldDecl { name: f.name.clone(), hprof_type: f.hprof_type }).collect();
            local_slots.insert(id, local.iter().map(|f| (FieldSlot { offset: f.offset, read_width: f.read_width, reference: f.kind == 0 }, f.hprof_type)).collect());
            Ok(())
        })();
    }

    // `plan`: every class whose superclass chain declares named fields gets a plan.
    let plans = plan_all(cat, &local_slots, layout.class_width as u64);
    for (i, p) in plans.into_iter().enumerate() {
        let Some(p) = p else { continue };
        let id = cat.types[i].id;
        if let Some(&ram) = ram_of.get(&id) {
            out.layouts.insert(id, InstanceLayout { ram, all: p.all, read_end: p.read_end });
        }
        let core = cat.types[i].core.get_or_insert_with(Default::default);
        core.field_mark = p.marker;
        core.plan = Some(FieldPlan { parts: p.parts, extra: p.extra });
    }
    out
}

#[derive(Debug, Clone)]
struct PlanData {
    parts: Vec<PlanPart>,
    all: Vec<FieldSlot>,
    read_end: u64,
    extra: u64,
    marker: bool,
}

/// `plan` for every class, superclasses first. Walks each chain iteratively so a deep or
/// damaged hierarchy cannot exhaust the stack.
fn plan_all(cat: &Catalog, locals: &IdMap<Vec<(FieldSlot, u8)>>, class_width: u64) -> Vec<Option<PlanData>> {
    let n = cat.types.len();
    let mut memo: Vec<Option<Option<PlanData>>> = vec![None; n];
    let mut chain = Vec::new();
    for start in 0..n {
        chain.clear();
        let mut i = start;
        while memo[i].is_none() && !chain.contains(&i) {
            chain.push(i);
            let parent = cat.types[i].parent;
            match (parent != 0).then(|| cat.index_of(parent)).flatten() {
                Some(p) => i = p,
                None => break,
            }
        }
        while let Some(i) = chain.pop() {
            let t = &cat.types[i];
            let parent = match (t.parent != 0).then(|| cat.index_of(t.parent)).flatten() {
                Some(p) => memo[p].clone().flatten(),
                None => None,
            };
            let local = locals.get(&t.id).map_or(&[][..], |v| v.as_slice());
            if local.is_empty() && parent.is_none() {
                memo[i] = Some(None);
                continue;
            }
            let marker = !local.is_empty() && parent.is_none();
            let mut parts = vec![PlanPart {
                field_types: local.iter().map(|&(_, ty)| ty).collect(),
                slots: t.slots - t.inherited,
                marker,
            }];
            let mut all: Vec<FieldSlot> = local.iter().map(|&(s, _)| s).collect();
            let mut read_end = parent.as_ref().map_or(class_width, |p| p.read_end);
            for &(s, _) in local {
                read_end = read_end.max(s.offset + s.read_width as u64);
            }
            let mut extra = local.iter().map(|&(_, ty)| field_width(ty, cat.width)).sum::<u64>() + marker as u64;
            if let Some(p) = parent {
                parts.extend(p.parts);
                all.extend(p.all);
                extra += p.extra;
            }
            memo[i] = Some(Some(PlanData { parts, all, read_end, extra, marker }));
        }
    }
    memo.into_iter().map(Option::flatten).collect()
}

/// A matched core as the HPROF writer reads it: array contents (`arrayRecovery`) and named
/// instance values (`recoveredInstance`).
pub struct CoreRecovery<'a> {
    pub arrays: ArrayRecovery<'a>,
    pub catalog: &'a Catalog,
    pub layouts: &'a IdMap<InstanceLayout>,
}

impl CoreSource for CoreRecovery<'_> {
    fn check(&self, phd: &Phd, r: &Record) -> ArrayCheck {
        self.arrays.check(phd, self.catalog, r)
    }

    fn read(&self, address: u64, buf: &mut [u8]) -> bool {
        self.arrays.core.read_into(address, buf)
    }

    fn little_endian(&self) -> bool {
        self.arrays.core.little_endian
    }

    fn shift(&self) -> u32 {
        self.arrays.layout.shift
    }

    fn instance(&self, phd: &Phd, r: &Record, class: &ClassInfo, out: &mut InstanceValues) -> bool {
        recovered_instance(self.arrays.core, self.arrays.layout, self.layouts.get(&class.id), phd, r, out)
    }
}

/// `recoveredInstance`: the named values of one object, accepted only when its class word
/// names the expected RAM class and every non-null reference field is one of the PHD's
/// references for the object.
pub fn recovered_instance(
    core: &Core,
    layout: &Layout,
    class: Option<&InstanceLayout>,
    phd: &Phd,
    r: &Record,
    out: &mut InstanceValues,
) -> bool {
    let Some(l) = class else { return false };
    let Some(bytes) = core.read(r.id, l.read_end) else { return false };
    let le = core.little_endian;
    let bits = |at: u64, n: u8| -> Option<u64> {
        let n = if n == 8 { 8 } else { 4 };
        let b = bytes.get(at as usize..at as usize + n)?;
        Some(read_uint(b, le))
    };
    if bits(0, layout.class_width).map(|c| c & layout.class_mask) != Some(l.ram) {
        return false;
    }
    out.left.clear();
    out.left.extend((0..r.refs.count()).map(|i| phd.reference(&r.refs, i)));
    out.values.clear();
    for f in &l.all {
        let Some(mut value) = bits(f.offset, f.read_width) else { return false };
        if f.reference && value != 0 {
            let shifted = (value as u128) << layout.shift;
            let Some(i) = out.left.iter().position(|&v| v as u128 == shifted) else { return false };
            value = out.left.remove(i);
        }
        out.values.push(value);
    }
    true
}
