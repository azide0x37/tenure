//! Tenure addition: price an analysis before choosing its storage.
//!
//! A counting pass over the HPROF (no layout inference, no allocation per object) feeds the
//! same admission formula the parser uses (`resource_plan::Plan::from_counts`), once for
//! memory storage and once for disk storage. The host can then pick a mode up front instead
//! of discovering a refusal halfway through phase 1.
use anyhow::{bail, Result};
use jvm_hprof::heap_dump::SubRecord;
use jvm_hprof::{parse_hprof, IdSize, RecordTag};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::hprof_sizing::RecordCounts;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Estimate {
    /// Planned peak for memory storage, bytes.
    pub memory_bytes: u64,
    /// Planned peak for the disk-backed index (resident part only), bytes.
    pub disk_bytes: u64,
    /// Of `disk_bytes`, what must be free at the moment the build is admitted.
    pub disk_free_bytes: u64,
    /// Disk space the disk-backed index needs at its peak, working files included, bytes.
    pub index_bytes: u64,
    pub instances: u64,
    pub arrays: u64,
    pub classes: u64,
    pub roots: u64,
    pub reference_slots: u64,
}

/// Count records and plan both storage modes. `progress` receives the fraction of the file
/// scanned; `edge_buffer_bytes` is the disk mode's sort buffer, as in `StorageOptions`.
pub fn estimate(data: &[u8], edge_buffer_bytes: usize, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<Estimate> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let hprof = parse_hprof(data).map_err(|e| anyhow::anyhow!("Invalid HPROF header: {e:?}"))?;
    let id_bytes = if matches!(hprof.header().id_size(), IdSize::U32) { 4 } else { 8 };
    let mut counts = RecordCounts::default();
    let mut position = 0usize;
    let add = |count: &mut usize, by: usize| -> Result<()> {
        *count = count.checked_add(by).ok_or_else(|| anyhow::anyhow!("HPROF record count overflow"))?;
        Ok(())
    };
    for record in hprof.records_iter() {
        if cancelled() {
            bail!("Analysis cancelled");
        }
        let record = record.map_err(|e| anyhow::anyhow!("Invalid HPROF record: {e:?}"))?;
        match record.tag() {
            RecordTag::Utf8 => {
                add(&mut counts.strings, 1)?;
                let text = record.as_utf_8().unwrap().map_err(|e| anyhow::anyhow!("Invalid HPROF string: {e:?}"))?.text();
                add(&mut counts.string_bytes, text.len())?;
            }
            RecordTag::LoadClass => add(&mut counts.load_classes, 1)?,
            _ => {}
        }
        let Some(segment) = record.as_heap_dump_segment() else { continue };
        let segment = segment.map_err(|e| anyhow::anyhow!("Invalid heap dump segment: {e:?}"))?;
        for (n, sub) in segment.sub_records().enumerate() {
            if n % 4096 == 0 && cancelled() {
                bail!("Analysis cancelled");
            }
            let sub = sub.map_err(|e| anyhow::anyhow!("Invalid heap dump record: {e:?}"))?;
            counts.observe(&sub)?;
            // Payload slices point into the mapping, which gives the scan position for free.
            let payload = match &sub {
                SubRecord::Class(class) => {
                    for field in class.static_fields() {
                        field.map_err(|e| anyhow::anyhow!("Invalid static field: {e:?}"))?;
                        add(&mut counts.reference_slots, 1)?;
                    }
                    None
                }
                SubRecord::Instance(o) => {
                    add(&mut counts.reference_slots, o.fields().len() / id_bytes)?;
                    Some(*o.fields())
                }
                SubRecord::ObjectArray(a) => {
                    add(&mut counts.reference_slots, a.num_elements() as usize)?;
                    Some(a.raw_contents())
                }
                SubRecord::PrimitiveArray(a) => Some(a.contents()),
                _ => None,
            };
            if let Some(bytes) = payload {
                position = (bytes.as_ptr() as usize).saturating_sub(data.as_ptr() as usize) + bytes.len();
            }
            if n % 65536 == 0 {
                progress((position as f64 / data.len().max(1) as f64) as f32);
            }
        }
        progress((position as f64 / data.len().max(1) as f64) as f32);
    }
    progress(1.0);
    let memory = super::resource_plan::Plan::from_counts(counts, false, edge_buffer_bytes)?;
    let disk = super::resource_plan::Plan::from_counts(counts, true, edge_buffer_bytes)?;
    Ok(Estimate {
        memory_bytes: memory.bytes,
        disk_bytes: disk.bytes,
        disk_free_bytes: disk.free_now,
        index_bytes: super::resource_plan::Plan::disk_space(counts)?,
        instances: counts.instances as u64,
        arrays: (counts.object_arrays + counts.primitive_arrays) as u64,
        classes: counts.classes as u64,
        roots: counts.roots as u64,
        reference_slots: counts.reference_slots as u64,
    })
}
