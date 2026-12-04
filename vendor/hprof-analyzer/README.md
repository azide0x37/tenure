# hprof-analyzer (vendored)

The HeapLens analysis engine, as a library inside Tenure. Tenure's engine
(`crates/tenure-engine/src/analysis.rs`) drives the indexed backend:
`indexed::estimate`, `indexed::storage::load_structure_observed`,
`IndexedAnalysisState::from_phases_cancellable` and the `HeapAnalysis` trait.

See NOTICE for the upstream revision and every change made here, and LICENSE for the terms.
