# Golden test fixtures

These files came from Tenure’s reference workbench. The tests supply the timestamp from each expected HPROF so a checkout’s modification times do not affect the comparison.

| Inputs | What the reference checks |
| --- | --- |
| `legacy.phd`, `large-v5.phd` | Constructed 32-bit PHD v4 and v5 heaps. The v5 heap includes a large primitive array. |
| `openj9-sample.phd` | A 64-bit PHD v6 from OpenJ9 running [HeapFixture.java](HeapFixture.java). Two marker objects share a payload. |
| `browser-test/web-*.hprof` | The browser workbench’s heap-only export for each of those three PHDs, using synthetic anchors. |
| `heaplens-results.json` | The summary and first two histogram rows from HeapLens’s independent analysis of the OpenJ9 export. |
| `revision-test/fixtures/{AIX,zOS,zOS-RDW,zOS-VB}/` | Constructed big-endian cores containing the integers 41, −42 and 43 across a page boundary. Each directory contains its PHD, core and the workbench’s expected HPROF. |
| `revision-test/fixtures/formatted/` | Handwritten formatted Snap text with one thread. The reference reader’s expected result is in the capture tests. |

When changing an expected export, produce it independently with the reference workbench and explain the byte-level difference in the pull request. Keep production captures out of the repository.
