//! The HPROF 1.0.2 writer. Port of `Binary`, `Output`, `HeapSegments` and `writeHprof` in
//! `work/browser-src/hprof.js` (with `putField`, `fieldWidth` from `core-fields.js` and
//! `writeCorePayload` from `ddr.js`). Output must match the workbench byte for byte, so record
//! order, synthetic IDs, segment boundaries and string interning follow the original exactly.
//!
//! The heap is written in a second pass over the PHD records; nothing per object is kept.
//! Zero-filled array contents are not written at all: [`Output`] leaves every all-zero block as
//! a hole in a sparse file and sets the final length, so the bytes read back are the same.
//!
//! Companion data (javacore threads, core recovery) enters through [`Companions`] and the
//! companion fields of [`ClassInfo`]. With none of it the output is the heap-only projection.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::catalog::{Catalog, ClassInfo};
use crate::error::{CaptureError, Result};
use crate::phd::{hex, primitive_descriptor, Phd, Record, RecordKind, WIDTH};

/// The workbench's buffer size; also the largest heap dump segment body it builds in memory.
pub const WINDOW: usize = 1 << 20;
const MAX_HPROF: u64 = 0xffff_ffff;

fn checked_record(n: u64) -> Result<u64> {
    if n > MAX_HPROF {
        crate::bail!("One HPROF record exceeds the 4 GiB format limit.");
    }
    Ok(n)
}

/// HPROF basic types: 2 object, 4 boolean, 5 char, 6 float, 7 double, 8 byte, 9 short, 10 int,
/// 11 long. Width of a value of `hprof_type` with `width`-byte identifiers (`fieldWidth`).
pub fn field_width(hprof_type: u8, width: u8) -> u64 {
    if hprof_type == 2 {
        width as u64
    } else {
        WIDTH[(hprof_type as usize).wrapping_sub(4) & 7]
    }
}

// ---------------------------------------------------------------------------------------------
// Companion inputs. Another stage fills these from the javacore and a matched system core.

/// A javacore thread whose object address resolved to a PHD `java/lang/Thread` instance
/// (`joinThreads` in `companions.js`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinedThread {
    pub id: u64,
    /// 1-based, in join order; also the stack trace serial.
    pub serial: u32,
    pub name: String,
    pub frames: Vec<StackFrame>,
}

/// One javacore stack frame whose declaring class is unique in the PHD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Method name as the javacore prints it.
    pub method: String,
    /// Source file, when the frame names one.
    pub file: Option<String>,
    /// HPROF serial of the declaring class.
    pub class_serial: u32,
    /// Line number, or HPROF's negative markers (-1 unknown, -2 compiled, -3 native).
    pub line: i32,
}

/// A Java thread object on the VM thread list that the javacore did not already supply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmThread {
    pub id: u64,
    /// Continues after the joined threads' serials.
    pub serial: u32,
}

/// An occupied JNI global reference slot whose target is a PHD object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JniRoot {
    pub id: u64,
    /// Address of the slot itself.
    pub slot: u64,
}

/// What a core says about one array (`recovery.check`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayCheck {
    /// Zero-length array; nothing to recover.
    Empty,
    /// The PHD projection is used. The reason goes into the fallback CSV.
    Fallback(&'static str),
    /// The contents are at `off` in core memory: `payload` bytes of `element`-byte values.
    Core { off: u64, element: u8, payload: u64 },
}

/// Named instance values read for one object (`recoveredInstance`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceValues {
    /// One value per field of the class's [`FieldPlan`](crate::catalog::FieldPlan), parts in
    /// order.
    pub values: Vec<u64>,
    /// PHD references not accounted for by named reference fields, in PHD order.
    pub left: Vec<u64>,
}

/// Memory of a matched system core, as the writer needs it. Implemented by core recovery.
pub trait CoreSource {
    /// Whether the core holds this array's contents (`recovery.check`).
    fn check(&self, phd: &Phd, r: &Record) -> ArrayCheck;
    /// Fill `buf` from core memory at `address`. `false` when any byte is unavailable.
    fn read(&self, address: u64, buf: &mut [u8]) -> bool;
    /// Byte order of the core.
    fn little_endian(&self) -> bool;
    /// Compressed-reference shift applied to reference values read from the core.
    fn shift(&self) -> u32;
    /// Named instance values for `r`, an instance of `class`, which has a field plan. Returns
    /// `false` when the object fails its checks; `out` is reused between calls.
    fn instance(&self, phd: &Phd, r: &Record, class: &ClassInfo, out: &mut InstanceValues) -> bool;
}

/// Everything a matched core adds besides per-class data (`recovery` in the workbench).
pub struct Recovery<'a> {
    pub source: &'a dyn CoreSource,
    pub vm_threads: Vec<VmThread>,
    pub jni: Vec<JniRoot>,
    /// Named instance field declarations recovered (`fields.instanceFields`). Non-zero adds the
    /// `phd2hprof$coreFieldsRead` marker field.
    pub instance_fields: u64,
}

/// Companion data for the writer. The default is a heap dump on its own.
#[derive(Default)]
pub struct Companions<'a> {
    pub threads: &'a [JoinedThread],
    pub recovery: Option<&'a Recovery<'a>>,
}

// ---------------------------------------------------------------------------------------------

pub struct WriteRequest<'a> {
    pub phd: &'a Phd,
    pub catalog: &'a Catalog,
    pub companions: Companions<'a>,
    /// Header timestamp, milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// Leave out the synthetic anchor classes and their roots.
    pub recovered_only: bool,
    /// Where to write the array fallback CSV if any array falls back to the PHD projection.
    pub fallback_csv: Option<&'a Path>,
}

/// Core recovery counters (`coverage` in the workbench). Only reported with a recovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteCoverage {
    pub primitive: u64,
    pub bytes: u64,
    pub arrays: u64,
    pub fallback: u64,
    pub empty: u64,
    pub named_objects: u64,
    pub field_fallback: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Written {
    pub bytes: u64,
    pub coverage: Option<WriteCoverage>,
    pub fallback_csv: Option<PathBuf>,
}

// ---------------------------------------------------------------------------------------------

/// Sparse-aware output. Every 4 KiB block of the file that would be all zeros is skipped, and
/// long zero runs never touch memory, so placeholder array contents become holes.
pub struct Output {
    file: File,
    buf: Vec<u8>,
    /// File offset of `buf[0]`.
    base: u64,
    /// Where the OS file cursor is, to avoid needless seeks.
    cursor: u64,
    width: u8,
}

const OUT_CAPACITY: usize = 4 << 20;
const BLOCK: u64 = 4096;

impl Output {
    pub fn new(file: File, width: u8) -> Output {
        Output { file, buf: Vec::with_capacity(OUT_CAPACITY), base: 0, cursor: 0, width }
    }

    /// Bytes written so far, holes included.
    pub fn total(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    fn room(&mut self, n: usize) -> Result<()> {
        if self.buf.len() + n > OUT_CAPACITY {
            self.flush()?;
        }
        Ok(())
    }

    pub fn u1(&mut self, v: u8) -> Result<()> {
        self.room(1)?;
        self.buf.push(v);
        Ok(())
    }
    pub fn u2(&mut self, v: u16) -> Result<()> {
        self.put(&v.to_be_bytes())
    }
    pub fn u4(&mut self, v: u32) -> Result<()> {
        self.put(&v.to_be_bytes())
    }
    pub fn u8(&mut self, v: u64) -> Result<()> {
        self.put(&v.to_be_bytes())
    }
    pub fn id(&mut self, v: u64) -> Result<()> {
        if self.width == 8 {
            self.u8(v)
        } else {
            self.u4(v as u32)
        }
    }

    pub fn put(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() >= OUT_CAPACITY {
            self.flush()?;
            self.write_at(self.base, bytes)?;
            self.base += bytes.len() as u64;
            return Ok(());
        }
        self.room(bytes.len())?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// `n` zero bytes. Long runs only move the write position.
    pub fn zeros(&mut self, n: u64) -> Result<()> {
        if n < BLOCK * 16 {
            self.room(n as usize)?;
            self.buf.resize(self.buf.len() + n as usize, 0);
        } else {
            self.flush()?;
            self.base += n;
        }
        Ok(())
    }

    /// Record header: tag, zero time offset, length.
    pub fn header(&mut self, tag: u8, n: u64) -> Result<()> {
        let n = checked_record(n)?;
        self.u1(tag)?;
        self.u4(0)?;
        self.u4(n as u32)
    }

    pub fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let buf = std::mem::take(&mut self.buf);
        let at = self.base;
        let result = self.write_at(at, &buf);
        self.base += buf.len() as u64;
        self.buf = buf;
        self.buf.clear();
        result
    }

    /// Write `data` at `offset`, skipping 4 KiB-aligned blocks that are entirely zero.
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let end = offset + data.len() as u64;
        let mut at = offset;
        let mut run: Option<u64> = None; // start of a pending non-zero run
        while at < end {
            let next = ((at / BLOCK) + 1) * BLOCK;
            let stop = next.min(end);
            let block = &data[(at - offset) as usize..(stop - offset) as usize];
            let zero = block.iter().all(|&b| b == 0);
            match (zero, run) {
                (false, None) => run = Some(at),
                (true, Some(start)) => {
                    self.write_run(start, &data[(start - offset) as usize..(at - offset) as usize])?;
                    run = None;
                }
                _ => {}
            }
            at = stop;
        }
        if let Some(start) = run {
            self.write_run(start, &data[(start - offset) as usize..])?;
        }
        Ok(())
    }

    fn write_run(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        if self.cursor != at {
            self.file.seek(SeekFrom::Start(at))?;
        }
        self.file.write_all(bytes)?;
        self.cursor = at + bytes.len() as u64;
        Ok(())
    }

    /// Flush and set the final length, which also materialises a trailing hole.
    pub fn finish(mut self) -> Result<(File, u64)> {
        self.flush()?;
        self.file.set_len(self.base)?;
        self.file.flush()?;
        Ok((self.file, self.base))
    }
}

/// The writer's two targets: heap records go to a 1 MiB segment buffer (`HeapSegments`) unless
/// one record is larger than that, in which case it becomes its own segment written straight to
/// the output (`b===out` in the workbench).
struct Sink {
    out: Output,
    heap: Vec<u8>,
    direct: bool,
    width: u8,
}

impl Sink {
    /// `HeapSegments.flush`: one HEAP_DUMP_SEGMENT holding everything buffered.
    fn flush_heap(&mut self) -> Result<()> {
        if self.heap.is_empty() {
            return Ok(());
        }
        self.out.header(0x1c, self.heap.len() as u64)?;
        let heap = std::mem::take(&mut self.heap);
        let result = self.out.put(&heap);
        self.heap = heap;
        self.heap.clear();
        result
    }

    /// `HeapSegments.start`: make room for an `n`-byte subrecord.
    fn start(&mut self, n: u64) -> Result<()> {
        checked_record(n)?;
        if n + self.heap.len() as u64 > WINDOW as u64 {
            self.flush_heap()?;
        }
        if n <= WINDOW as u64 {
            self.direct = false;
        } else {
            self.out.header(0x1c, n)?;
            self.direct = true;
        }
        Ok(())
    }

    fn room(&mut self, n: usize) -> Result<()> {
        if self.heap.len() + n > WINDOW {
            self.flush_heap()?;
        }
        Ok(())
    }

    fn bytes(&mut self, b: &[u8]) -> Result<()> {
        if self.direct {
            return self.out.put(b);
        }
        // `Binary.put`: fill to the end of the buffer, flush, continue.
        let mut i = 0;
        while i < b.len() {
            self.room(1)?;
            let n = (b.len() - i).min(WINDOW - self.heap.len());
            self.heap.extend_from_slice(&b[i..i + n]);
            i += n;
        }
        Ok(())
    }

    fn u1(&mut self, v: u8) -> Result<()> {
        if self.direct {
            return self.out.u1(v);
        }
        self.room(1)?;
        self.heap.push(v);
        Ok(())
    }
    fn u2(&mut self, v: u16) -> Result<()> {
        self.fixed(&v.to_be_bytes())
    }
    fn u4(&mut self, v: u32) -> Result<()> {
        self.fixed(&v.to_be_bytes())
    }
    fn u8(&mut self, v: u64) -> Result<()> {
        self.fixed(&v.to_be_bytes())
    }
    fn id(&mut self, v: u64) -> Result<()> {
        if self.width == 8 {
            self.u8(v)
        } else {
            self.u4(v as u32)
        }
    }
    /// A value written with `room(n)` first, as `Binary.u2/u4/u8` do.
    fn fixed(&mut self, b: &[u8]) -> Result<()> {
        if self.direct {
            return self.out.put(b);
        }
        self.room(b.len())?;
        self.heap.extend_from_slice(b);
        Ok(())
    }

    fn zero(&mut self, n: u64) -> Result<()> {
        if self.direct {
            return self.out.zeros(n);
        }
        let mut n = n as usize;
        while n > 0 {
            self.room(1)?;
            let count = n.min(WINDOW - self.heap.len());
            self.heap.resize(self.heap.len() + count, 0);
            n -= count;
        }
        Ok(())
    }

    /// `putField`.
    fn field(&mut self, hprof_type: u8, v: u64) -> Result<()> {
        match hprof_type {
            2 => self.id(v),
            4 | 8 => self.u1(v as u8),
            5 | 9 => self.u2(v as u16),
            7 | 11 => self.u8(v),
            _ => self.u4(v as u32),
        }
    }
}

/// Interned UTF-8 records, each with a fresh synthetic ID.
struct Strings {
    ids: std::collections::HashMap<String, u64>,
    next: u64,
    width: u8,
}

impl Strings {
    fn synth(&mut self) -> Result<u64> {
        if self.width == 4 && self.next > 0xffff_ffff {
            crate::bail!("HPROF ID space exhausted.");
        }
        let id = self.next;
        self.next += 4;
        Ok(id)
    }

    fn get(&mut self, out: &mut Output, s: &str) -> Result<u64> {
        if let Some(&id) = self.ids.get(s) {
            return Ok(id);
        }
        let id = self.synth()?;
        out.header(1, self.width as u64 + s.len() as u64)?;
        out.id(id)?;
        out.put(s.as_bytes())?;
        self.ids.insert(s.to_string(), id);
        Ok(id)
    }
}

/// Lines of the array fallback CSV, written lazily so a run without fallbacks leaves no file.
struct Fallbacks<'a> {
    path: Option<&'a Path>,
    file: Option<BufWriter<File>>,
}

impl Fallbacks<'_> {
    fn add(&mut self, r: &Record, reason: &str) -> Result<()> {
        let Some(path) = self.path else { return Ok(()) };
        if self.file.is_none() {
            let mut f = BufWriter::new(File::create(path)?);
            f.write_all(b"address,array_kind,length,fallback_reason\n")?;
            self.file = Some(f);
        }
        let kind = if r.kind == RecordKind::ObjectArray { "object" } else { "primitive" };
        let f = self.file.as_mut().expect("opened above");
        writeln!(f, "{},{},{},{}", hex(r.id), kind, r.length, reason)?;
        Ok(())
    }
}

/// Write the HPROF for `req` into `file` (created by the caller, ideally marked sparse).
/// `progress` gets the fraction of the PHD read in the heap pass and may stop the write by
/// returning an error.
pub fn write_hprof(req: &WriteRequest<'_>, file: File, progress: &mut dyn FnMut(f64) -> Result<()>) -> Result<Written> {
    let phd = req.phd;
    let cat = req.catalog;
    let w = phd.width;
    let recovery = req.companions.recovery;
    let threads = req.companions.threads;
    let mut sink = Sink { out: Output::new(file, w), heap: Vec::with_capacity(WINDOW), direct: false, width: w };
    let mut strings = Strings { ids: Default::default(), next: cat.next_synthetic, width: w };
    let mut coverage = WriteCoverage::default();
    let mut fallbacks = Fallbacks { path: req.fallback_csv, file: None };

    let out = &mut sink.out;
    out.put(b"JAVA PROFILE 1.0.2\0")?;
    out.u4(w as u32)?;
    out.u8(req.timestamp_ms)?;
    let description = format!(
        "PHD projection. {}Javacore thread roots, frames and loader IDs are partial when present. {}",
        if req.recovered_only { "Recovered roots only. " } else { "Synthetic PHD class anchors included. " },
        if recovery.is_some() {
            "VM-sourced permanent class, JNI global and thread roots and checked declared fields are partial. phd2hprof$coreFieldsRead marks readable named instance values. Unresolved arrays use PHD placeholders. See the conversion coverage."
        } else {
            "Object arrays pack recorded references first. Primitive values are zero-filled."
        }
    );
    strings.get(out, &description)?;

    let classes: Vec<&ClassInfo> = cat.types.iter().filter(|t| !req.recovered_only || !t.anchor).collect();
    // Field name IDs per class, in the order the workbench interned them: locals, then statics.
    let mut local_keys: Vec<Vec<u64>> = Vec::with_capacity(classes.len());
    let mut static_keys: Vec<Vec<u64>> = Vec::with_capacity(classes.len());
    let mut slots = 0u32;
    let mut statics = 0usize;
    for t in &classes {
        let name = strings.get(out, &t.name)?;
        out.header(2, 8 + 2 * w as u64)?;
        out.u4(t.serial)?;
        out.id(t.id)?;
        out.u4(0)?;
        out.id(name)?;
        let (mut locals, mut stats) = (Vec::new(), Vec::new());
        if let Some(core) = &t.core {
            for f in &core.local {
                locals.push(strings.get(out, &f.name)?);
            }
            for f in &core.statics {
                stats.push(strings.get(out, &f.name)?);
            }
        }
        local_keys.push(locals);
        static_keys.push(stats);
        slots = slots.max(t.slots);
        statics = statics.max(t.refs.len());
    }
    let fields: Vec<u64> = (0..slots).map(|i| strings.get(out, &format!("phdRef{i}"))).collect::<Result<_>>()?;
    let sfields: Vec<u64> =
        (0..statics).map(|i| strings.get(out, &format!("phdClassRef{i}"))).collect::<Result<_>>()?;
    let marker = match recovery {
        Some(r) if r.instance_fields > 0 => strings.get(out, "phd2hprof$coreFieldsRead")?,
        _ => 0,
    };
    let unknown_signature = if threads.is_empty() { 0 } else { strings.get(out, "")? };
    for t in threads {
        let mut frame_ids = Vec::with_capacity(t.frames.len());
        for f in &t.frames {
            let method = strings.get(out, &f.method)?;
            let source = match &f.file {
                Some(file) if !file.is_empty() => strings.get(out, file)?,
                _ => 0,
            };
            let id = strings.synth()?;
            out.header(4, 4 * w as u64 + 8)?;
            out.id(id)?;
            out.id(method)?;
            out.id(unknown_signature)?;
            out.id(source)?;
            out.u4(f.class_serial)?;
            out.u4(f.line as u32)?;
            frame_ids.push(id);
        }
        out.header(5, 12 + frame_ids.len() as u64 * w as u64)?;
        out.u4(t.serial)?;
        out.u4(t.serial)?;
        out.u4(frame_ids.len() as u32)?;
        for &id in &frame_ids {
            out.id(id)?;
        }
        let name = strings.get(out, &t.name)?;
        out.header(0x0a, 8 + 4 * w as u64)?;
        out.u4(t.serial)?;
        out.id(t.id)?;
        out.u4(t.serial)?;
        out.id(name)?;
        out.id(0)?;
        out.id(0)?;
    }
    if let Some(r) = recovery {
        for t in &r.vm_threads {
            let name = strings.get(out, &format!("VM thread {}", hex(t.id)))?;
            out.header(0x0a, 8 + 4 * w as u64)?;
            out.u4(t.serial)?;
            out.id(t.id)?;
            out.u4(0)?;
            out.id(name)?;
            out.id(0)?;
            out.id(0)?;
        }
    }

    let wl = w as u64;
    for (k, t) in classes.iter().enumerate() {
        if t.sticky {
            sink.start(1 + wl)?;
            sink.u1(5)?;
            sink.id(t.id)?;
        }
        if t.anchor {
            sink.start(1 + wl)?;
            sink.u1(0xff)?;
            sink.id(t.id)?;
        }
        let local = (t.slots - t.inherited) as u64;
        let core = t.core.as_deref();
        let known = core.map_or(&[][..], |c| c.statics.as_slice());
        let refs = core.and_then(|c| c.remaining_refs.as_deref()).unwrap_or(&t.refs);
        let local_fields = core.map_or(&[][..], |c| c.local.as_slice());
        let field_mark = core.is_some_and(|c| c.field_mark);
        let static_bytes =
            known.iter().map(|f| wl + 1 + field_width(f.hprof_type, w)).sum::<u64>() + (2 * wl + 1) * refs.len() as u64;
        let local_count = local + local_fields.len() as u64 + field_mark as u64;
        sink.start(15 + 7 * wl + static_bytes + (wl + 1) * local_count)?;
        sink.u1(0x20)?;
        sink.id(t.id)?;
        sink.u4(0)?;
        sink.id(t.parent)?;
        sink.id(t.loader)?;
        for _ in 0..4 {
            sink.id(0)?;
        }
        let array_or_primitive = t.name.starts_with('[') || primitive_descriptor(&t.name).is_some();
        sink.u4(if array_or_primitive { 0 } else { t.size })?;
        sink.u2(0)?;
        sink.u2((known.len() + refs.len()) as u16)?;
        for (f, &key) in known.iter().zip(&static_keys[k]) {
            sink.id(key)?;
            sink.u1(f.hprof_type)?;
            sink.field(f.hprof_type, f.value)?;
        }
        for (i, &id) in refs.iter().enumerate() {
            sink.id(sfields[i])?;
            sink.u1(2)?;
            sink.id(id)?;
        }
        sink.u2(local_count as u16)?;
        for (f, &key) in local_fields.iter().zip(&local_keys[k]) {
            sink.id(key)?;
            sink.u1(f.hprof_type)?;
        }
        for &field in &fields[t.inherited as usize..t.slots as usize] {
            sink.id(field)?;
            sink.u1(2)?;
        }
        if field_mark {
            sink.id(marker)?;
            sink.u1(4)?;
        }
    }
    for t in threads {
        sink.start(9 + wl)?;
        sink.u1(8)?;
        sink.id(t.id)?;
        sink.u4(t.serial)?;
        sink.u4(t.serial)?;
    }
    if let Some(r) = recovery {
        for t in &r.vm_threads {
            sink.start(9 + wl)?;
            sink.u1(8)?;
            sink.id(t.id)?;
            sink.u4(t.serial)?;
            sink.u4(0)?;
        }
        for root in &r.jni {
            sink.start(1 + 2 * wl)?;
            sink.u1(1)?;
            sink.id(root.id)?;
            sink.id(root.slot)?;
        }
    }

    let total = phd.len().max(1) as f64;
    let mut records = phd.records();
    let mut r = Record::default();
    let mut values = InstanceValues::default();
    let mut chunk: Vec<u8> = Vec::new();
    let mut last_type: Option<(u64, &ClassInfo)> = None;
    let mut n = 0u64;
    while records.next(&mut r)? {
        match r.kind {
            RecordKind::Instance | RecordKind::ObjectArray => {
                let array = r.kind == RecordKind::ObjectArray;
                let explicit = array && phd.legacy_array && r.refs.count() > 0;
                let found = match recovery {
                    Some(rc) if array => Some(rc.source.check(phd, &r)),
                    _ => None,
                };
                if let Some(found) = found {
                    record_coverage(&mut coverage, &mut fallbacks, &r, found)?;
                }
                let skip = explicit as u32;
                let refs = r.refs.count() - skip;
                let class = if array {
                    None
                } else {
                    Some(match last_type {
                        Some((id, t)) if id == r.type_id => t,
                        _ => {
                            let t = cat.class(r.type_id)?;
                            last_type = Some((r.type_id, t));
                            t
                        }
                    })
                };
                let length = match class {
                    Some(t) => t.slots,
                    None => r.length - skip,
                };
                if length < refs {
                    crate::bail!("Projected reference list exceeds length at {}", hex(r.id));
                }
                let plan = class.and_then(|t| t.core.as_deref()).and_then(|c| c.plan.as_ref());
                let body = wl * length as u64 + plan.map_or(0, |p| p.extra);
                sink.start(9 + 2 * wl + body)?;
                sink.u1(if array { 0x22 } else { 0x21 })?;
                sink.id(r.id)?;
                sink.u4(0)?;
                if array {
                    sink.u4(length)?;
                    let class = if explicit {
                        cat.class(phd.reference(&r.refs, 0))?.id
                    } else {
                        cat.array_class(r.type_id).unwrap_or(0)
                    };
                    sink.id(class)?;
                } else {
                    sink.id(r.type_id)?;
                    sink.u4(body as u32)?;
                }
                if let (Some(plan), Some(t)) = (plan, class) {
                    let read = recovery.is_some_and(|rc| rc.source.instance(phd, &r, t, &mut values));
                    if read {
                        coverage.named_objects += 1;
                    } else {
                        coverage.field_fallback += 1;
                    }
                    let (mut field_at, mut ref_at) = (0usize, 0u32);
                    let count = if read { values.left.len() as u32 } else { refs };
                    for part in &plan.parts {
                        for &ft in &part.field_types {
                            let v = if read { values.values[field_at] } else { 0 };
                            field_at += read as usize;
                            sink.field(ft, v)?;
                        }
                        for _ in 0..part.slots {
                            let v = if ref_at < count {
                                let v =
                                    if read { values.left[ref_at as usize] } else { phd.reference(&r.refs, ref_at) };
                                ref_at += 1;
                                v
                            } else {
                                0
                            };
                            sink.id(v)?;
                        }
                        if part.marker {
                            sink.u1(read as u8)?;
                        }
                    }
                } else if let Some(ArrayCheck::Core { off, element, payload }) = found {
                    let rc = recovery.expect("a core check implies a recovery");
                    write_core_payload(&mut sink, &mut chunk, &r, off, element, payload, rc.source)?;
                } else {
                    for i in 0..refs {
                        sink.id(phd.reference(&r.refs, i + skip))?;
                    }
                    sink.zero((length - refs) as u64 * wl)?;
                }
            }
            RecordKind::PrimitiveArray => {
                let bytes = r.length as u64 * WIDTH[r.type_id as usize];
                sink.start(10 + wl + bytes)?;
                sink.u1(0x23)?;
                sink.id(r.id)?;
                sink.u4(0)?;
                sink.u4(r.length)?;
                sink.u1(r.type_id as u8 + 4)?;
                let found = recovery.map(|rc| rc.source.check(phd, &r));
                if let Some(found) = found {
                    record_coverage(&mut coverage, &mut fallbacks, &r, found)?;
                }
                match (found, recovery) {
                    (Some(ArrayCheck::Core { off, element, payload }), Some(rc)) => {
                        write_core_payload(&mut sink, &mut chunk, &r, off, element, payload, rc.source)?
                    }
                    _ => sink.zero(bytes)?,
                }
            }
            RecordKind::Class => {}
        }
        n += 1;
        if n.is_multiple_of(32768) {
            progress(records.pos() as f64 / total)?;
        }
    }
    sink.flush_heap()?;
    sink.out.header(0x2c, 0)?;
    let (_file, bytes) = sink.out.finish()?;
    let fallback_csv = match fallbacks.file.take() {
        Some(mut f) => {
            f.flush()?;
            req.fallback_csv.map(Path::to_path_buf)
        }
        None => None,
    };
    Ok(Written { bytes, coverage: recovery.map(|_| coverage), fallback_csv })
}

/// `recordCoverage`.
fn record_coverage(
    coverage: &mut WriteCoverage,
    fallbacks: &mut Fallbacks<'_>,
    r: &Record,
    found: ArrayCheck,
) -> Result<()> {
    match found {
        ArrayCheck::Empty => coverage.empty += 1,
        ArrayCheck::Fallback(reason) => {
            coverage.fallback += 1;
            fallbacks.add(r, reason)?;
        }
        ArrayCheck::Core { payload, .. } => {
            if r.kind == RecordKind::PrimitiveArray {
                coverage.primitive += 1;
                coverage.bytes += payload;
            } else {
                coverage.arrays += 1;
            }
        }
    }
    Ok(())
}

/// `writeCorePayload`: array contents from core memory, converted to big-endian HPROF values.
fn write_core_payload(
    sink: &mut Sink,
    chunk: &mut Vec<u8>,
    r: &Record,
    off: u64,
    element: u8,
    payload: u64,
    source: &dyn CoreSource,
) -> Result<()> {
    let le = source.little_endian();
    let e = element as usize;
    let mut start = 0u64;
    while start < payload {
        let n = (payload - start).min(65536) as usize;
        chunk.clear();
        chunk.resize(n, 0);
        if !source.read(off + start, chunk) {
            return Err(CaptureError::format(format!(
                "Core memory for the array at {} could not be read while writing.",
                hex(r.id)
            )));
        }
        if r.kind == RecordKind::ObjectArray {
            for v in chunk.chunks_exact(e) {
                let raw = crate::input::read_uint(v, le);
                sink.id(raw << source.shift())?;
            }
        } else if e == 1 || !le {
            sink.bytes(chunk)?;
        } else {
            for v in chunk.chunks_exact_mut(e) {
                v.reverse();
            }
            sink.bytes(chunk)?;
        }
        start += n as u64;
    }
    Ok(())
}
