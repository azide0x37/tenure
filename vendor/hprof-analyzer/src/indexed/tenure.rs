//! Tenure addition: read-only lookups the HeapAnalysis trait does not offer.
//!
//! They read the same structures as the trait methods (node store, edge store, dominator
//! results, recorded array ranges) and allocate only what they return, so a desktop
//! inspector can ask them on every click without a full HeapQL table scan.
use petgraph::graph::NodeIndex;

use super::IndexedAnalysisState;
use crate::indexed::node_store::NodeType;
use crate::indexed::types::HeapAnalysis;
use crate::ObjectReport;

/// Longest decoded text returned, in characters.
const TEXT_LIMIT: usize = 4096;

fn type_name(node_type: NodeType) -> &'static str {
    match node_type {
        NodeType::SuperRoot => "SuperRoot",
        NodeType::GcRoot => "Root",
        NodeType::Class => "Class",
        NodeType::Instance => "Instance",
        NodeType::ObjectArray | NodeType::PrimitiveArray => "Array",
    }
}

impl IndexedAnalysisState {
    fn report_at(&self, index: u32) -> ObjectReport {
        let node = self.node_store.get_by_index(index);
        ObjectReport::new(
            node.id,
            type_name(node.node_type).to_string(),
            node.class_name.to_string(),
            node.shallow_size,
            self.dominator.retained_sizes[index as usize],
            NodeIndex::new(index as usize),
        )
    }

    /// The `limit` largest instances or arrays of one class by retained size, largest first.
    pub fn largest_instances(&self, class_name: &str, limit: usize) -> Vec<ObjectReport> {
        let mut found: Vec<(u64, u32)> = Vec::new();
        for index in 0..self.node_store.len() as u32 {
            let node = self.node_store.get_by_index(index);
            if !matches!(node.node_type, NodeType::Instance | NodeType::ObjectArray | NodeType::PrimitiveArray) || node.class_name.as_ref() != class_name {
                continue;
            }
            found.push((self.dominator.retained_sizes[index as usize], index));
        }
        found.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        found.into_iter().take(limit).map(|(_, index)| self.report_at(index)).collect()
    }

    /// Objects this object refers to, in record order, at most `limit`.
    pub fn references(&self, object_id: u64, limit: usize) -> Option<Vec<ObjectReport>> {
        let index = self.node_store.index_of(object_id)?;
        Some(self.edge_store.neighbors(index).iter().take(limit).map(|&target| self.report_at(target)).collect())
    }

    /// Class objects whose name (as reported, e.g. `class a.b.C`) satisfies `matches`. Lets
    /// the host recognise holders a converter added (Tenure's synthetic class anchors).
    pub fn class_objects(&self, matches: impl Fn(&str) -> bool) -> Vec<ObjectReport> {
        (0..self.node_store.len() as u32)
            .filter(|&index| {
                let node = self.node_store.get_by_index(index);
                matches!(node.node_type, NodeType::Class) && matches(node.class_name.as_ref())
            })
            .map(|index| self.report_at(index))
            .collect()
    }

    /// Immediate dominator of an object: `Some(0)` for the top level, `None` for an unknown
    /// object or the super root.
    pub fn dominator_parent_of(&self, object_id: u64) -> Option<u64> {
        let index = self.node_store.index_of(object_id)?;
        let parent = *self.dominator.dominator_parent.get(index as usize)?;
        (parent != u32::MAX).then(|| if parent == 0 { 0 } else { self.node_store.get_by_index(parent).id })
    }

    /// Where an object's retained memory accumulates, as the leak suspects describe it.
    pub fn accumulation_point(&self, object_id: u64) -> Option<String> {
        let index = self.node_store.index_of(object_id)?;
        super::find_accumulation_point_cancellable(index, &self.dominator, &self.node_store, &|| false).ok().flatten()
    }

    /// Text of a `String`, `char[]` or `byte[]`, when the parser recorded where its contents
    /// are. `hprof` is the analysed file.
    pub fn text(&self, hprof: &[u8], object_id: u64) -> Option<String> {
        let index = self.node_store.index_of(object_id)?;
        let node = self.node_store.get_by_index(index);
        let (array, utf16_le) = match node.node_type {
            NodeType::Instance if matches!(node.class_name.as_ref(), "java.lang.String" | "java/lang/String") => {
                let fields = self.inspect_object_bytes(hprof, object_id)?;
                let value = fields.iter().find(|f| f.name == "value")?.ref_object_id?;
                // Compact strings (Java 9+): coder 1 means UTF-16 in the platform's byte order.
                let coder = fields.iter().find(|f| f.name == "coder").and_then(|f| f.primitive_value.clone());
                (value, coder.as_deref() == Some("1"))
            }
            NodeType::PrimitiveArray => (object_id, false),
            _ => return None,
        };
        let range = self
            .waste_raw
            .lazy_contents
            .as_ref()
            .and_then(|contents| contents.arrays.get(&array).copied())
            .or_else(|| self.waste_raw.mapped_arrays.as_ref()?.range(array))?;
        let bytes = hprof.get(range.offset..range.offset.checked_add(range.length)?)?;
        let text: String = if range.is_char {
            char::decode_utf16(bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])))
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .take(TEXT_LIMIT)
                .collect()
        } else if utf16_le {
            char::decode_utf16(bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])))
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .take(TEXT_LIMIT)
                .collect()
        } else {
            // Latin-1, as java.lang.String stores compact text.
            bytes.iter().take(TEXT_LIMIT).map(|&b| b as char).collect()
        };
        Some(text)
    }
}
