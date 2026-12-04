# hprof-analyzer (vendored)

The HeapLens analysis engine, as a library inside Tenure. Tenure's engine
(`crates/tenure-engine/src/analysis.rs`) drives the indexed backend:
`indexed::estimate`, `indexed::storage::load_structure_observed`,
`IndexedAnalysisState::from_phases_cancellable` and the `HeapAnalysis` trait.

See NOTICE for the upstream revision and every change made here, and LICENSE for the terms.

## Local changes for Windows

Every edit is marked `// Tenure:` (or "Tenure addition") in the source.

- `src/indexed/resource_lease.rs`: Windows locks are mandatory, so reading a lease file that
  another handle holds failed with error 33 and every analysis after the first was refused
  while a result stayed loaded. Each lease now carries its reservation in its file name
  (`lease-<16 hex digits>-<random>`); a held lease is counted from its name, an abandoned one
  (unlocked after a crash) is removed, and one that cannot be opened is still counted when
  its name parses. A lease is unlocked and closed before its file is deleted. Adds
  `admission_headroom` and the test-only `override_memory_limits`; the refusal message says
  how much memory is needed and available, without naming HeapLens or dump editors.
- `src/indexed/storage.rs`: re-exports the two functions above.
- `src/indexed/structural_cache.rs`: Windows cannot rename a directory while files below it
  are open or mapped. The phase files are dropped before the staging directory is published,
  the entry is reopened from its final place, and the rename is retried for about five
  seconds on Windows (antivirus and indexers hold new files briefly).
- `src/indexed/disk_edges.rs`: a sorted run's file is closed before the run is promoted,
  because promotion may merge and delete it.
- `src/indexed/tenure.rs`: `class_objects`, `dominator_parent_of`, `accumulation_point`, used
  by the engine to hide the converter's synthetic class anchors.
