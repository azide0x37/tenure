//! The questions the interface can ask of a finished analysis.

use tenure_core::report::{ObjectDetail, ObjectRow, QueryTable, RunReport};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Query {
    /// Children in the dominator tree. `None` asks for the top level.
    Dominated { object: Option<u64> },
    /// Greatest retained-size drop in this subtree, or in the whole reachable heap.
    LargestDrop { object: Option<u64> },
    /// Objects that refer to this one.
    Referrers { object: u64 },
    /// Shortest path from a GC root, root first.
    RootPath { object: u64 },
    /// Fields, array elements and decoded text of one object.
    Inspect { object: u64 },
    /// Largest instances of a class by retained size.
    Instances { class_name: String, limit: usize },
    /// A HeapQL statement, paged.
    HeapQl { text: String, page: u64, page_size: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RetainedDrop {
    pub parent: ObjectRow,
    pub largest_child_bytes: u64,
    pub child_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Objects(Vec<ObjectRow>),
    RetainedDrop(Option<RetainedDrop>),
    Detail(Box<ObjectDetail>),
    Table(QueryTable),
    Error(String),
}

/// A finished analysis, held in memory (or backed by a disk index) and safe to query from any
/// thread. Implemented over the vendored HeapLens analyzer in `analysis`, and by `demo`.
pub trait HeapModel: Send + Sync {
    /// Copy totals, histogram, suspects, waste and storage facts into the report.
    fn fill(&self, report: &mut RunReport);
    fn answer(&self, query: &Query) -> Answer;
    fn answer_cancellable(&self, query: &Query, cancel: &std::sync::atomic::AtomicBool) -> Answer {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { return Answer::Error("Query cancelled".into()); }
        self.answer(query)
    }
}
