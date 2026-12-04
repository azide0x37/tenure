//! Class and object catalogue built in one pass over the PHD records. Port of `catalog` in
//! `work/browser-src/phd.js`.
//!
//! The catalogue keeps per-class facts only: the class table, each class's reference slot
//! layout, array class resolution, synthetic class anchors and histogram counts. Objects are
//! counted, never stored, so its size follows the number of classes rather than objects.
//!
//! Classes carry a few fields that only companion joins fill in (class loader, permanent root,
//! core statics and field layouts). They stay at their defaults for a heap dump on its own.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::error::Result;
use crate::phd::{hex, primitive_descriptor, Phd, Record, RecordKind, DESCRIPTOR, WIDTH};

/// A multiplicative hasher for object and class addresses. SipHash is several times slower and
/// these maps are hit once per record.
#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        // The well-mixed high bits of the product become the bucket index.
        self.0.rotate_left(26)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
    fn write_u64(&mut self, v: u64) {
        // Addresses are aligned; fold the high half in so pages spread across buckets.
        self.0 = (self.0.rotate_left(5) ^ v ^ (v >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub type IdMap<V> = HashMap<u64, V, BuildHasherDefault<IdHasher>>;
pub type IdSet = HashSet<u64, BuildHasherDefault<IdHasher>>;

/// A field as an HPROF declares it: name and HPROF basic type (2 object, 4..=11 primitives).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDecl {
    pub name: String,
    pub hprof_type: u8,
}

/// A static field value read from a core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticValue {
    pub name: String,
    pub hprof_type: u8,
    /// Raw value; references are full addresses.
    pub value: u64,
}

/// One class's share of an instance body when named fields are known: its own fields (written
/// in this order), then its generated reference slots, then the field-read marker if it is the
/// top of the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanPart {
    /// HPROF types of the named fields, in body order.
    pub field_types: Vec<u8>,
    pub slots: u32,
    pub marker: bool,
}

/// The instance body layout of a class whose chain has named fields (`fieldPlan` in
/// `core-fields.js`). Parts run from the class itself up to its root superclass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldPlan {
    pub parts: Vec<PlanPart>,
    /// Bytes added to the generated reference slots by named fields and the marker.
    pub extra: u64,
}

/// What a matched core contributes to one class. Filled by companion recovery; never set for a
/// heap dump on its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreClass {
    /// Static values read from the class's native static storage (`coreStatics`).
    pub statics: Vec<StaticValue>,
    /// Static references not accounted for by `statics` (`remainingRefs`). `None` keeps the
    /// PHD's class references.
    pub remaining_refs: Option<Vec<u64>>,
    /// Declared instance fields of this class (`coreLocal`).
    pub local: Vec<FieldDecl>,
    /// This class declares the `phd2hprof$coreFieldsRead` marker field (`fieldMark`).
    pub field_mark: bool,
    pub plan: Option<FieldPlan>,
}

#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub id: u64,
    pub parent: u64,
    pub name: String,
    /// Instance size from the PHD.
    pub size: u32,
    /// Static references recorded by the PHD; for anchors, the classes they hold.
    pub refs: Vec<u64>,
    /// Total reference slots of an instance, inherited ones included.
    pub slots: u32,
    pub inherited: u32,
    /// HPROF class serial number, 1-based in catalogue order.
    pub serial: u32,
    /// A `phd2hprof/SyntheticClassRoots` class.
    pub anchor: bool,
    /// Class loader object, from a javacore or core join. 0 when unknown.
    pub loader: u64,
    /// Loaded by a VM-designated permanent loader: written as a sticky-class root.
    pub sticky: bool,
    pub core: Option<Box<CoreClass>>,
}

/// Counts from the catalogue pass. Field names follow the workbench's `stats`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CatalogStats {
    pub records: u64,
    pub classes: u64,
    pub instances: u64,
    pub object_arrays: u64,
    pub primitive_arrays: u64,
    pub placeholder_bytes: u64,
    pub synthesized_arrays: u64,
    pub anchors: u64,
}

/// One histogram row: objects grouped by class name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramRow {
    pub name: String,
    pub count: u64,
    /// Address of the first object seen, for inspection.
    pub example: Option<u64>,
}

struct InstanceRow {
    type_id: u64,
    count: u64,
    example: u64,
    max: u32,
}

struct ArrayRow {
    /// v4 J9 arrays that name their element class explicitly (`"a"` keys in the workbench).
    explicit: bool,
    key: u64,
    count: u64,
    example: u64,
}

pub struct Catalog {
    /// In catalogue order: PHD classes, synthesized array classes, then anchors.
    pub types: Vec<ClassInfo>,
    index: IdMap<u32>,
    by_name: HashMap<String, Vec<u32>>,
    /// Candidate addresses (thread and loader objects) found in the PHD: `Some(class)` for an
    /// instance, `None` for any other record kind.
    pub matches: IdMap<Option<u64>>,
    /// Element class → array class, in first-seen order.
    arrays: IdMap<u64>,
    array_order: Vec<u64>,
    instances: Vec<InstanceRow>,
    instance_index: IdMap<u32>,
    object_arrays: Vec<ArrayRow>,
    object_array_index: HashMap<(bool, u64), u32, BuildHasherDefault<IdHasher>>,
    primitive_counts: [u64; 8],
    primitive_examples: [u64; 8],
    pub width: u8,
    /// First ID the writer may use for its own records.
    pub next_synthetic: u64,
    pub stats: CatalogStats,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog").field("types", &self.types.len()).field("stats", &self.stats).finish()
    }
}

impl Catalog {
    /// The class with this ID, or the workbench's error.
    pub fn class(&self, id: u64) -> Result<&ClassInfo> {
        match self.index.get(&id) {
            Some(&i) => Ok(&self.types[i as usize]),
            None => crate::bail!("Missing PHD class {}", hex(id)),
        }
    }

    pub fn class_mut(&mut self, id: u64) -> Option<&mut ClassInfo> {
        let i = *self.index.get(&id)?;
        Some(&mut self.types[i as usize])
    }

    pub fn contains(&self, id: u64) -> bool {
        self.index.contains_key(&id)
    }

    /// Position of the class with this ID in [`Catalog::types`].
    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.index.get(&id).map(|&i| i as usize)
    }

    /// Classes with this name, in catalogue order.
    pub fn by_name(&self, name: &str) -> impl Iterator<Item = &ClassInfo> {
        self.by_name.get(name).into_iter().flatten().map(|&i| &self.types[i as usize])
    }

    /// The array class for element class `element` (`cat.arrays.get`).
    pub fn array_class(&self, element: u64) -> Option<u64> {
        self.arrays.get(&element).copied()
    }

    /// First instance of each class, in first-seen order (`cat.examples`).
    pub fn examples(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.instances.iter().map(|r| (r.type_id, r.example))
    }

    /// Objects grouped by class name, largest count first. Ties keep first-seen order.
    pub fn histogram(&self) -> Vec<HistogramRow> {
        let mut rows: Vec<HistogramRow> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut row = |name: &str, count: u64, example: Option<u64>| match at.get(name) {
            Some(&i) => rows[i].count += count,
            None => {
                at.insert(name.to_string(), rows.len());
                rows.push(HistogramRow { name: name.to_string(), count, example });
            }
        };
        for r in &self.instances {
            if let Ok(t) = self.class(r.type_id) {
                row(&t.name, r.count, Some(r.example));
            }
        }
        for r in &self.object_arrays {
            let class = if r.explicit { Some(r.key) } else { self.array_class(r.key) };
            if let Some(t) = class.and_then(|c| self.class(c).ok()) {
                row(&t.name, r.count, Some(r.example));
            }
        }
        for (i, &n) in self.primitive_counts.iter().enumerate() {
            if n > 0 {
                row(&format!("[{}", DESCRIPTOR[i]), n, Some(self.primitive_examples[i]));
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.count));
        rows
    }

    fn add(&mut self, id: u64, parent: u64, name: String, size: u32, refs: Vec<u64>) -> Result<u32> {
        if self.index.contains_key(&id) {
            crate::bail!("Duplicate class at {}", hex(id));
        }
        let i = self.types.len() as u32;
        self.by_name.entry(name.clone()).or_default().push(i);
        self.types.push(ClassInfo {
            id,
            parent,
            name,
            size,
            refs,
            slots: 0,
            inherited: 0,
            serial: i + 1,
            anchor: false,
            loader: 0,
            sticky: false,
            core: None,
        });
        self.index.insert(id, i);
        Ok(i)
    }

    fn synth(&mut self) -> Result<u64> {
        let id = self.next_synthetic;
        self.next_synthetic += 4;
        if id > 0xffff_ffff && self.width == 4 {
            crate::bail!("HPROF ID space exhausted");
        }
        Ok(id)
    }

    /// Reference slots of every class, inherited ones first (`layout`). Walks each superclass
    /// chain iteratively so a long or cyclic chain cannot exhaust the stack.
    fn layout(&mut self) -> Result<()> {
        let mut visiting = vec![false; self.types.len()];
        let mut done = vec![false; self.types.len()];
        let mut chain: Vec<usize> = Vec::new();
        for start in 0..self.types.len() {
            chain.clear();
            let mut i = start;
            loop {
                if done[i] {
                    break;
                }
                if visiting[i] {
                    crate::bail!("Cyclic superclass chain at {}", self.types[i].name);
                }
                visiting[i] = true;
                chain.push(i);
                let parent = self.types[i].parent;
                if parent == 0 {
                    break;
                }
                i = match self.index.get(&parent) {
                    Some(&p) => p as usize,
                    None => crate::bail!("Missing PHD class {}", hex(parent)),
                };
            }
            while let Some(i) = chain.pop() {
                let parent = self.types[i].parent;
                let inherited = if parent == 0 { 0 } else { self.types[self.index[&parent] as usize].slots };
                let own = self.instance_index.get(&self.types[i].id).map_or(0, |&r| self.instances[r as usize].max);
                let t = &mut self.types[i];
                t.inherited = inherited;
                t.slots = inherited.max(own);
                if t.slots - t.inherited > 65535 {
                    crate::bail!("Too many reference slots in {}", t.name);
                }
                visiting[i] = false;
                done[i] = true;
            }
        }
        Ok(())
    }
}

/// Build the catalogue. `candidates` are addresses a companion wants checked against the PHD
/// (thread and class loader objects); `progress` gets the fraction of the file read and may
/// stop the pass by returning an error.
pub fn catalog(phd: &Phd, candidates: &IdSet, progress: &mut dyn FnMut(f64) -> Result<()>) -> Result<Catalog> {
    let mut cat = Catalog {
        types: Vec::new(),
        index: IdMap::default(),
        by_name: HashMap::new(),
        matches: IdMap::default(),
        arrays: IdMap::default(),
        array_order: Vec::new(),
        instances: Vec::new(),
        instance_index: IdMap::default(),
        object_arrays: Vec::new(),
        object_array_index: HashMap::default(),
        primitive_counts: [0; 8],
        primitive_examples: [0; 8],
        width: phd.width,
        next_synthetic: 1,
        stats: CatalogStats::default(),
    };
    let total = phd.len().max(1) as f64;
    let mut records = phd.records();
    let mut r = Record::default();
    // Instances of one class often arrive together; skip the map lookup for a repeat.
    let mut last_type: Option<(u64, u32)> = None;
    while records.next(&mut r)? {
        if !candidates.is_empty() && candidates.contains(&r.id) && r.kind != RecordKind::Instance {
            cat.matches.insert(r.id, None);
        }
        match r.kind {
            RecordKind::Class => {
                let count = r.refs.count();
                if count > 65535 {
                    crate::bail!("Class has more than 65535 HPROF static reference slots");
                }
                let refs = (0..count).map(|i| phd.reference(&r.refs, i)).collect();
                cat.add(r.id, r.parent, std::mem::take(&mut r.name), r.instance_size, refs)?;
                cat.stats.classes += 1;
            }
            RecordKind::Instance => {
                let row = match last_type {
                    Some((t, row)) if t == r.type_id => row,
                    _ => {
                        let next = cat.instances.len() as u32;
                        let row = *cat.instance_index.entry(r.type_id).or_insert(next);
                        if row == next {
                            cat.instances.push(InstanceRow { type_id: r.type_id, count: 0, example: r.id, max: 0 });
                        }
                        last_type = Some((r.type_id, row));
                        row
                    }
                };
                let row = &mut cat.instances[row as usize];
                row.count += 1;
                row.max = row.max.max(r.refs.count());
                if !candidates.is_empty() && candidates.contains(&r.id) {
                    cat.matches.insert(r.id, Some(r.type_id));
                }
                cat.stats.instances += 1;
            }
            RecordKind::ObjectArray => {
                let explicit = phd.legacy_array && r.refs.count() > 0;
                let key = if explicit { phd.reference(&r.refs, 0) } else { r.type_id };
                if !explicit && cat.arrays.insert(key, 0).is_none() {
                    cat.array_order.push(key);
                }
                let next = cat.object_arrays.len() as u32;
                let row = *cat.object_array_index.entry((explicit, key)).or_insert(next);
                if row == next {
                    cat.object_arrays.push(ArrayRow { explicit, key, count: 0, example: r.id });
                }
                cat.object_arrays[row as usize].count += 1;
                cat.stats.object_arrays += 1;
            }
            RecordKind::PrimitiveArray => {
                let t = r.type_id as usize;
                cat.primitive_counts[t] += 1;
                if cat.primitive_examples[t] == 0 {
                    cat.primitive_examples[t] = r.id;
                }
                cat.stats.primitive_arrays += 1;
                cat.stats.placeholder_bytes += r.length as u64 * WIDTH[t];
            }
        }
        cat.stats.records += 1;
        if cat.stats.records.is_multiple_of(32768) {
            progress(records.pos() as f64 / total)?;
        }
    }
    for r in &cat.instances {
        cat.class(r.type_id)?;
    }

    let object = {
        let objects = cat.by_name.get("java/lang/Object").map_or(&[][..], |v| v.as_slice());
        if objects.len() == 1 {
            cat.types[objects[0] as usize].id
        } else {
            0
        }
    };
    // v4/v5 dumps whose array "types" are already array classes need no resolution.
    let mut whole = phd.version < 6;
    if whole {
        for &id in &cat.array_order {
            let name = &cat.class(id)?.name;
            if !(name.starts_with("[[") || name.starts_with("[L")) {
                whole = false;
                break;
            }
        }
    }
    for k in 0..cat.array_order.len() {
        let id = cat.array_order[k];
        let name = cat.class(id)?.name.clone();
        if whole {
            cat.arrays.insert(id, id);
            continue;
        }
        let desc = if name.starts_with('[') {
            format!("[{name}")
        } else {
            match primitive_descriptor(&name) {
                Some(d) => format!("[{d}"),
                None => format!("[L{name};"),
            }
        };
        let candidates: &[u32] = cat.by_name.get(&desc).map_or(&[], |v| v.as_slice());
        let chosen: Vec<u32> = if candidates.len() == 1 {
            candidates.to_vec()
        } else {
            candidates.iter().copied().filter(|&c| cat.types[c as usize].refs.contains(&id)).collect()
        };
        if chosen.len() == 1 {
            let array = cat.types[chosen[0] as usize].id;
            cat.arrays.insert(id, array);
        } else {
            let synthetic = cat.synth()?;
            cat.add(synthetic, object, desc, 0, Vec::new())?;
            cat.arrays.insert(id, synthetic);
            cat.stats.synthesized_arrays += 1;
        }
    }

    // Synthetic roots keep every class reachable: one anchor class per 1,024 classes, holding
    // them as static references.
    let ids: Vec<u64> = cat.types.iter().map(|t| t.id).collect();
    for chunk in ids.chunks(1024) {
        let name = if cat.stats.anchors == 0 {
            "phd2hprof/SyntheticClassRoots".to_string()
        } else {
            format!("phd2hprof/SyntheticClassRoots${}", cat.stats.anchors)
        };
        let synthetic = cat.synth()?;
        let i = cat.add(synthetic, object, name, 0, chunk.to_vec())?;
        cat.types[i as usize].anchor = true;
        cat.stats.anchors += 1;
    }
    cat.layout()?;
    Ok(cat)
}
