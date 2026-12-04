//! Admission estimates cover overlapping phases, not only the edge-sort buffer.
//! They are conservative planning values, not a process RSS or OS memory limit.
use crate::hprof_sizing::RecordCounts;
use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Plan {
    /// The reservation: counted against the machine's budget for as long as it is held.
    pub bytes: u64,
    /// Tenure: how much must be free at the moment of admission. The reservation is a
    /// cautious figure; refusing a dump because that whole figure is not free *right now*
    /// turned away analyses that would have run comfortably. Memory storage still asks for
    /// all of it. A disk build asks for half, which is about what it was measured to use
    /// (its largest structures are mapped files the system can page out). Reopening a
    /// finished index asks for nothing: it follows a build that has just given its memory
    /// back, and refusing then would throw away minutes of work.
    pub free_now: u64,
}
const MIB: u64 = 1024 * 1024;
// Tenure: see `Plan::disk_space`. Measured peaks: 130 MiB for 1.3 million objects with 8
// million reference slots (a converted IBM dump), 405 MiB for 5 million objects with 16
// million slots (a synthetic tree); two points fit about 67 bytes a node and 6 a slot. The
// slot figure is rounded up the most: a heap of large object arrays leans on it.
const DISK_BYTES_PER_NODE: u64 = 80;
const DISK_BYTES_PER_REFERENCE: u64 = 16;
impl Plan {
    pub fn from_counts(c: RecordCounts, disk: bool, sort_bytes: usize) -> Result<Self> {
        let nodes = c
            .node_capacity()?
            .checked_add(c.load_classes)
            .ok_or_else(|| anyhow::anyhow!("Node capacity overflow"))? as u64;
        let bodies = c
            .instances
            .checked_add(c.object_arrays)
            .ok_or_else(|| anyhow::anyhow!("Resource count overflow"))? as u64;
        let reference_capacity = c.reference_capacity()?;
        let edges = reference_capacity as u64;
        // Class tables/field layouts and UTF8 payloads are shared, not per object.
        let metadata = (c.strings as u64)
            .checked_mul(112)
            .and_then(|n| n.checked_add(c.string_bytes as u64))
            .and_then(|n| {
                (c.classes as u64)
                    .checked_mul(2048)
                    .and_then(|k| n.checked_add(k))
            })
            .ok_or_else(|| anyhow::anyhow!("Metadata capacity overflow"))?;
        // Waste candidates, array maps and lazily decoded string groupings are
        // workload-dependent. Reserve an allowance; report it as an estimate.
        // Tenure: a disk build keeps instance records in spools, so its share per instance is
        // the candidate lists alone (16 bytes for each string, less for most heaps); the
        // array maps are built in memory either way. Measured at 5, 10 and 20 million
        // objects, the disk plan below is about 1.8 times the peak actually used.
        let waste = (c.instances as u64)
            .checked_mul(if disk { 16 } else { 32 })
            .and_then(|n| {
                (c.primitive_arrays as u64)
                    .checked_mul(160)
                    .and_then(|k| n.checked_add(k))
            })
            .ok_or_else(|| anyhow::anyhow!("Waste capacity overflow"))?;
        // Memory nodes 25N, dynamic lookup allowance 40N, body locations 24B.
        // Tenure: disk catalogs are file backed and so, in a disk build, are the dominator
        // arrays (`column::Work`). Mapped pages are page cache the system can write out and
        // drop, so they are not reserved: short memory makes a disk build slower, it does
        // not stop it.
        let resident = if disk {
            Some(0)
        } else {
            nodes
                .checked_mul(65)
                .and_then(|n| bodies.checked_mul(24).and_then(|b| n.checked_add(b)))
        }
        .ok_or_else(|| anyhow::anyhow!("Node capacity overflow"))?;
        // Include final CSR and its overlap with either bounded single-pass
        // staging or packed replay. Final CSR is 9E+8N; LT scratch/results
        // have their own per-node allowance below.
        let graph_peak = if disk {
            (sort_bytes as u64)
                .saturating_mul(2)
                .saturating_add(4 * MIB)
        } else {
            let fast = super::memory_edges::single_pass(reference_capacity);
            edges
                .checked_mul(if fast { 24 } else { 13 })
                .and_then(|e| {
                    nodes
                        .checked_mul(if fast { 12 } else { 8 })
                        .and_then(|n| e.checked_add(n))
                })
                .ok_or_else(|| anyhow::anyhow!("Graph capacity overflow"))?
        };
        let dominators = if disk {
            0
        } else {
            nodes
                .checked_mul(72)
                .and_then(|n| edges.checked_mul(9).and_then(|e| n.checked_add(e)))
                .ok_or_else(|| anyhow::anyhow!("Dominator capacity overflow"))?
        };
        let total = resident
            .checked_add(metadata)
            .and_then(|n| n.checked_add(waste))
            .and_then(|n| n.checked_add(graph_peak.max(dominators)))
            .and_then(|n| n.checked_add(128 * MIB))
            .ok_or_else(|| anyhow::anyhow!("Analysis capacity overflow"))?;
        // Twenty-five percent margin covers vector/hash capacity rounding,
        // bounded workers, allocator overhead and transient metadata.
        let bytes = total
            .checked_add(total / 4)
            .ok_or_else(|| anyhow::anyhow!("Analysis capacity overflow"))?;
        ensure!(bytes > 0, "Invalid resource plan");
        Ok(Self { bytes, free_now: if disk { bytes / 2 } else { bytes } })
    }
    /// Tenure addition: disk space a disk build needs at its peak, in bytes: the finished
    /// index (object table, both directions of the reference graph, dominator results), the
    /// working files of the dominator pass that exist beside it for a while, and the spools
    /// and sort runs of the build. Fitted to the peaks measured in `tenure-engine`'s scale
    /// test and rounded up; an estimate for a free-space check, not a quota.
    pub fn disk_space(c: RecordCounts) -> Result<u64> {
        let nodes = c
            .node_capacity()?
            .checked_add(c.load_classes)
            .ok_or_else(|| anyhow::anyhow!("Node capacity overflow"))? as u64;
        let edges = c.reference_capacity()? as u64;
        nodes
            .checked_mul(DISK_BYTES_PER_NODE)
            .and_then(|n| edges.checked_mul(DISK_BYTES_PER_REFERENCE).and_then(|e| n.checked_add(e)))
            .and_then(|n| n.checked_add(n / 4))
            .and_then(|n| n.checked_add(64 * MIB))
            .ok_or_else(|| anyhow::anyhow!("Disk capacity overflow"))
    }
    pub fn reopen(nodes: usize, metadata_bytes: u64) -> Result<Self> {
        // Mapped graph/node columns stay mapped. Metadata expands on read;
        // allow 4x serialized size plus lazy Waste.
        // Tenure: the dominator workspace and its results are mapped files now, so the share
        // per node is the lazy waste grouping alone (was 96 with the dominator arrays).
        let bytes = (nodes as u64)
            .checked_mul(16)
            .and_then(|n| metadata_bytes.checked_mul(4).and_then(|m| n.checked_add(m)))
            .and_then(|n| n.checked_add(128 * MIB))
            .and_then(|n| n.checked_add(n / 4))
            .ok_or_else(|| anyhow::anyhow!("Reopen capacity overflow"))?;
        Ok(Self { bytes, free_now: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn estimates_respond_to_record_shape_graph_and_mode_not_file_size() {
        let c = RecordCounts {
            instances: 80_000_000,
            object_arrays: 5_000_000,
            primitive_arrays: 8_000_000,
            reference_slots: 300_000_000,
            ..Default::default()
        };
        let memory = Plan::from_counts(c, false, MIB as usize).unwrap().bytes;
        let disk = Plan::from_counts(c, true, MIB as usize).unwrap().bytes;
        assert!(disk < memory);
        // A disk build must find half of its reservation free; memory storage all of it.
        let plan = Plan::from_counts(c, true, MIB as usize).unwrap();
        assert_eq!(plan.free_now, plan.bytes / 2);
        let plan = Plan::from_counts(c, false, MIB as usize).unwrap();
        assert_eq!(plan.free_now, plan.bytes);
        assert_eq!(Plan::reopen(1_000_000, 1 << 20).unwrap().free_now, 0);
        assert!(Plan::disk_space(c).unwrap() > 93_000_000 * 80 + 300_000_000 * 16);
        assert!(memory > 16_000_000_000);
        assert!(Plan::from_counts(
            RecordCounts {
                reference_slots: usize::MAX,
                ..c
            },
            false,
            1
        )
        .is_err());
        assert!(Plan::reopen(usize::MAX, u64::MAX).is_err());
    }
}
