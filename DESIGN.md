# Tenure — design

These are the design notes for the native port. References to `work/` name the original workbench and its external validation captures. The checkout includes a small reference corpus for CI. See [the contributor guide](contributors.md#test-a-change) to run the full workbench comparisons. The application and its built-in self-test build from this repository.

Tenure is a single, portable Windows executable that watches a folder for IBM Java / OpenJ9
diagnostic files, works out which of them belong to the same dump event, and analyses each event
without being asked. It replaces the Chrome-hosted PHD Workbench and the Bun launcher around
HeapLens with one native Rust application.

- **One file.** `Tenure.exe`, statically linked, no installer, no runtime, no browser, no JavaScript.
- **Normal user.** Manifest level `asInvoker`. No services, no drivers, no registry writes, no network code.
- **Hands-off.** Drop a `heapdump…phd`, its `javacore…txt`, `core…dmp` and `Snap…trc` into the watched
  folder in any order; Tenure groups them into one *dump instance* and starts the run when the set settles.
- **Target machines.** Windows 10/11 x64 laptops and workstations, 16–32 GB RAM, a real GPU.

## 1. What is carried over, and from where

Nothing in the capture path is reinvented. The readers are ports of code that was already verified
against a public IBM Java 8 Liberty capture (1.35 M PHD records, byte-for-byte array comparison against
an independent export). The source of truth for each port is named so a reviewer can diff behaviour.

| Tenure module | Ported from | Behaviour to preserve |
| --- | --- | --- |
| `tenure-capture::sniff` | `work/browser-src/formats.js` `signature`, `classifyName` | Detect by bytes, not by name. Same kinds, same order of tests. |
| `tenure-capture::containers` | `formats.js` `zipEntries`, `tarEntries`, `unwrapCapture` | gzip by magic, ZIP (stored/deflate, ZIP64, CRC check), tar (GNU long names, pax `path`), nesting depth 4. |
| `tenure-capture::text` | `formats.js` `javaTextEncoding`, `variableRecords`, `eachJavaLine`, `EBCDIC1047` | UTF-8, UTF-16LE/BE, IBM-1047; line, fixed-length, RDW and BDW records. |
| `tenure-capture::phd` | `phd.js` `Phd`, `records` | PHD v4/v5/v6, 32/64-bit, J9 and legacy flag variants, modified UTF-8 names. |
| `tenure-capture::catalog` | `phd.js` `catalog` | Class table, array class resolution, synthetic anchors, slot layout, histogram. |
| `tenure-capture::javacore` | `companions.js` `readJavacore`, `joinThreads`, `joinLoaders` | Thread roots only when the address is a PHD `Thread` instance; frames only for unique declaring classes. |
| `tenure-capture::snap` | `companions.js` `readSnap`, `formats.js` `snapInput` | UTTH binary (ASCII/EBCDIC, either byte order), formatted trace text. Context only, never roots. |
| `tenure-capture::core` | `companions.js` `readCore`, `platforms.js` `memoryMap`, `aixCore`, `zosCore` | ELF, AIX process core, z/OS DR1/DR2. Address → file offset map. |
| `tenure-capture::ddr`, `::fields` | `ddr.js`, `core-fields.js` | J9RAS/DDR discovery within 64 MiB, layout validation, named fields, statics, three root categories, array recovery with per-object checks. |
| `tenure-capture::hprof` | `hprof.js` `writeHprof` | Record order, synthetic IDs, coverage counters, fallback CSV. Output must equal the workbench's bytes. |
| `tenure-capture::validate` | `validate.js` `validateHprof` | Independent read-back of every export before analysis. |
| `tenure-core::associate` | `companions.js` `stamp`, `association` | Same conflict rules. Extended from "one PHD + chosen companions" to "a folder of many events". |
| `vendor/hprof-analyzer` | HeapLens `8f5b776` (`hprof-analyzer`, Apache-2.0), library only | Indexed backend: histogram, dominators, retained sizes, leak suspects, waste, HeapQL. |

**Fidelity gate.** `work/browser-test/web-*.hprof` are the workbench's own exports of the fixtures in
`work/`. The Rust writer must reproduce them byte for byte (the 8-byte header timestamp is an input).
That one comparison covers the PHD reader, catalog, joins, core recovery and writer together.

## 2. Shape of the program

```
                     ┌───────────────────────── Tenure.exe (one process) ─────────────────────────┐
 watched folder      │                                                                            │
 ──────────────►  tenure-watch            tenure-core             tenure-engine                   │
  ReadDirectory-  │ intake thread   ──►   Associator      ──►     job queue (1 heavy job)         │
  ChangesW +      │  ignore rules         DumpInstance            ┌──────────────────────────┐    │
  30 s rescan     │  stability poll       state machine           │ 1 unwrap  containers     │    │
                  │  sniff + probe        settle timer            │ 2 read    PHD + companions│   │
                  │                                               │ 3 join    threads/loaders │   │
                  │                                               │ 4 recover core fields     │   │
                  │        WatchEvent ─────────────┐              │ 5 write   HPROF (sparse)  │   │
                  │                                ▼              │ 6 check   read-back       │   │
                  │                          tenure-app           │ 7 analyse HeapLens index  │   │
                  │                          UI thread  ◄──────── └──────────────────────────┘    │
                  │                          egui + wgpu   EngineEvent (progress, partial, done)  │
                  └────────────────────────────────────────────────────────────────────────────────┘
```

Five crates, each with one job and a narrow public surface:

| Crate | Depends on | Owns |
| --- | --- | --- |
| `tenure-core` | serde | The vocabulary: `DumpKind`, `Stamp`, `FileIdentity`, `DumpInstance`, association rules, settings, progress and event types. Pure, no I/O, fully unit-tested. |
| `tenure-capture` | core, memmap2, flate2 | Every byte-level reader and the HPROF writer/validator. No threads, no UI. Entry points: `sniff`, `probe`, `convert`. |
| `tenure-watch` | core, capture, notify | Turns filesystem noise into `WatchEvent`s about stable, classified files. |
| `tenure-engine` | core, capture, vendored analyzer | Job queue, cancellation, the run pipeline, and a query facade over the finished analysis. |
| `tenure-app` | all, eframe/egui | Window, design system, motion, views. Never touches a dump byte itself. |

Threads: the UI thread never blocks on I/O. The watcher owns one thread. The engine owns one
coordinator thread and runs one heavy job at a time (analysis is memory-bound, and HeapLens already
uses rayon inside a job). Everything crosses threads as owned messages on channels; the receiver wakes
the UI with `Context::request_repaint`.

## 3. Dump instances — how files find each other

A J9 dump event writes several files. The names share a date, a time and a PID; the trailing sequence
number differs per file, and the system dump is often stamped a second or two earlier:

```
core.20200804.025942.3576.0001.dmp
heapdump.20200804.025944.3576.0002.phd
javacore.20200804.025944.3576.0004.txt
Snap.20200804.025944.3576.0006.trc
```

### 3.1 Evidence

For every stable file Tenure records a `FileIdentity`:

- **Kind** from bytes (`sniff`): PHD, HPROF, javacore, Snap, system core (ELF / AIX / z/OS), or a
  container (gzip, ZIP, tar) that is peeked into. The filename is only a fallback hint.
- **External stamp** from the filename: `(\d{8})\.(\d{6})\.(\d+)` → date, time, PID, plus the optional
  sequence number.
- **Embedded identity** from a cheap header read (`probe`, bounded to the first 256 KiB):
  javacore `1TIFILENAME` (its original name → internal stamp), `1CIPROCESSID`, `1TIDATETIME`,
  `1CIJAVAVERSION`, `1TISIGINFO`; PHD version, pointer width and JVM build string; Snap service level
  and pointer width; ELF class, machine and process-note PID. The core's JVM PID (from J9RAS) is found
  later, during the run, and re-checked then.

### 3.2 Rules

Two files may be the same event only if nothing contradicts it (ported from `association`):

1. A companion whose filename stamp disagrees with its own embedded stamp (PID differs, or more than
   15 s apart) is **conflicted** and never joined automatically.
2. PIDs, where known on both sides, must be equal.
3. JVM build strings, where known on both sides, must be equal after whitespace normalisation.
4. Pointer widths, where known on both sides, must be equal.

Given no contradiction, the link is graded:

| Grade | Condition | Effect |
| --- | --- | --- |
| **Confirmed** | Same PID and identical capture second; or a system core within 15 s; or same PID within 15 s *and* it is the only candidate of its kind in that window for that heap dump (mutual nearest). | Joined. Address joins (thread roots, loaders, core fields) are enabled. |
| **Tentative** | Same PID within 15 s but ambiguous; or no usable stamp but arrived in the same drop batch / same archive / same subfolder with agreeing build and width. | Shown inside the instance with the reason. Used for display only until the user confirms with one click ("Same event"). |
| **Separate** | Anything else. | Its own instance. |

Every link stores its reason in plain words ("PID 3576 matches; capture times 2 s apart; only core in
window"). The reason is shown in the Evidence view; nothing is joined silently.

A user confirmation is the workbench's "same-event" checkbox: it overrides time distance but never a
PID, build or width contradiction.

### 3.3 Lifecycle

```
Discovered ──(new arrival, or user clicks Analyze)──► Gathering ──(settled)──► Queued ──► Running ──► Ready
     ▲                                                    │  ▲                               │          │
     └── existing files found at startup                  │  └──── late companion ◄──────────┴──────────┘
                                                          └──(no heap source after 60 s)──► Waiting for heap dump
```

- An instance **settles** when it has a heap source (PHD or HPROF), every member file is stable, and
  no member has joined for the settle time (3 s by default; immediately if all four kinds are present).
- **Autostart applies to arrivals.** Files already in the folder when watching starts are listed as
  *Discovered* with an Analyze button; they do not all start at once on launch.
- A **late companion** bumps the instance revision. A running job is cancelled and restarted; a
  finished one is re-run in the background while the previous result stays on screen, then cross-fades.
- A dropped `.hprof` is an instance of its own and goes straight to analysis.

## 4. The watcher

`notify` (ReadDirectoryChangesW) gives low-latency events; a 30 s rescan covers network shares and
missed notifications. Both feed the same intake table keyed by path.

1. **Ignore**: hidden and system files, `~$*`, `*.tmp`, `*.part`, `*.partial`, `*.crdownload`,
   `*.download`, `desktop.ini`, `Thumbs.db`, zero-length files, Tenure's own output.
2. **Stability**: a file is stable when its size and modified time are unchanged across two polls
   750 ms apart *and* an exclusive-share open succeeds (on Windows a file still held by a copier or
   the JVM fails with a sharing violation). Large copies are reported as "Copying… 1.2 of 3.8 GB".
3. **Completeness**, where cheap: PHD ends with tag `0x03`; javacore tail contains `END OF DUMP`;
   ZIP has an end-of-directory; gzip has a plausible trailer. A truncated file is still accepted but
   flagged, and the run reports the precise offset if it fails.
4. **Sniff and probe** on the intake thread (bounded reads only), then hand a `FileIdentity` to the
   associator.

Removal or rename of a member updates the instance; results already computed remain viewable.
The watch is recursive to depth 3 so one-folder-per-incident layouts work. Drag-and-drop onto the
window uses the same intake path: dropped files are analysed in place, a dropped folder becomes the
watched folder.

## 5. The run

Stages are fixed and individually reported, so progress is honest ("Indexing PHD classes and objects
41 %") rather than a single spinning ring.

1. **Unwrap** containers into the session cache when needed (gzip, single-member archives).
2. **Read** the PHD header, companions, and build the catalog in one pass over the records.
3. **Join** javacore threads and loaders; walk VM thread list and JNI globals when a core is matched.
4. **Recover** field layouts, statics and arrays from the core (IBM Java 8, PHD v6 only — the same
   gate as the workbench; anything else keeps the PHD projection and says so).
5. **Write** the HPROF to the cache. Zero-filled primitive arrays are written as holes in a sparse
   file, so a PHD describing a 12 GB heap does not cost 12 GB of disk for arrays whose contents the
   PHD never had.
6. **Check** the finished file with the independent validator; counts must equal the PHD's.
7. **Analyse** with the vendored HeapLens indexed backend, in process. The shallow histogram is
   published as soon as phase 1 completes; retained sizes, dominators, leak suspects and waste follow.

Cancellation is cooperative at record-batch granularity in stages 2–6 and uses HeapLens's own
`AtomicBool` in stage 7.

**Memory policy (16–32 GB machines).** Before stage 7 the engine estimates the index size from the
record counts gathered in stage 2. If it fits in half of physical RAM the analyzer uses memory
storage; otherwise it uses HeapLens's disk-backed structural index in the cache directory. The choice
and the estimate are shown in the Evidence view. One heavy job runs at a time.

**Root choice.** As in the workbench: the default export anchors every class with synthetic roots so
nothing is lost; when real roots were recovered the user can switch to "recovered roots only". The
switch re-runs stages 5–7 and both results are kept for the session, so toggling is instant afterwards.

## 6. Interface

Native egui on wgpu (DirectX 12 on Windows). No web view. The window uses the standard Windows title
bar — snap layouts, system menu and accessibility keep working — tinted through DWM to match the
app surface so chrome and content read as one piece.

### 6.1 Layout

```
┌───────────────┬──────────────────────────────────────────────────────────────┐
│ Tenure        │  OutOfMemoryError · PID 3576                    [Re-run] [⋯] │
│ ⌄ C:\Dumps  ● │  4 Aug 2020 02:59:44 · IBM J9 8.0.6.11 · 64-bit compressed   │
│               │  Overview  Histogram  Dominators  Suspects  Threads  Evidence│
│ TODAY         │ ─────────────────────────────────────────────────────────────│
│ ▌PID 3576     │                                                              │
│  02:59 ●●●●   │   (selected view)                                            │
│  PID 82225    │                                                              │
│  10:13 ●●○●   │                                                 ┌──────────┐ │
│ EARLIER       │                                                 │ Inspector│ │
│  …            │                                                 │ (sheet)  │ │
└───────────────┴─────────────────────────────────────────────────┴──────────┴─┘
```

- **Sidebar**: watched folder with a live status dot, then dump instances grouped by day. Each row
  carries four kind marks (heap · javacore · core · snap), lit when present, and a state ring
  (gathering, queued, running with stage progress, ready, attention).
- **Header**: the event in words (signal or exception from `1TISIGINFO`), PID, capture time, JVM build.
- **Views**: Overview (totals, top classes by retained size, top suspects, coverage), Histogram
  (virtualised, sortable, filter-as-you-type), Dominators (lazy tree), Suspects, Threads (javacore
  states and stacks, snap thread names), Evidence (every file, its link grade and reason, recovery
  coverage, validator result, storage mode), Query (HeapQL).
- **Inspector**: a sheet from the right edge for one object — fields, references, referrers, path to
  GC root. Following a reference retargets the same sheet.
- **Empty state**: one sentence and one action — "Choose a folder to watch", or drop files anywhere.

### 6.2 Design language

The brief is Apple's interface principles applied natively: respond instantly, move continuously,
never lock input, let hierarchy come from type and depth rather than borders.

- **Motion is springs, not timed tweens.** `motion::Spring` is an analytic damped spring
  parameterised by *damping ratio* and *response* (seconds). It is retargetable mid-flight and keeps
  its velocity, so every animation is interruptible by construction. egui redraws every frame while
  any spring is unsettled and sleeps otherwise.

  | Use | Damping | Response |
  | --- | --- | --- |
  | Selection pill, tab indicator, hover, press | 1.0 | 0.28 s |
  | Layout moves (row insert, reorder) | 1.0 | 0.40 s |
  | Inspector sheet, toasts | 0.86 | 0.34 s |
  | Drop acknowledgement (a real throw) | 0.72 | 0.40 s |

  Bounce is reserved for motion the user caused with momentum (a drop). Everything else is
  critically damped.
- **Response on press.** Rows and buttons change on pointer-down; the action commits on release
  inside the target. Nothing waits for an animation to finish before accepting input.
- **Spatial consistency.** The inspector enters and leaves by the right edge. A new instance row
  grows from where it will sit. The selection pill travels between rows instead of blinking.
- **Depth without blur.** egui has no backdrop filter, so materials are solid layers of slightly
  different luminance with a one-pixel top highlight and a soft contact shadow; the sidebar is the
  heavier layer, cards the lighter one. Sticky headers fade content at the edge instead of drawing a
  divider. (A real blur pass is possible later as a wgpu callback; it is not needed to read well.)
- **Type.** Segoe UI from the system (Regular, Semibold, Bold loaded from `%WINDIR%\Fonts`), Cascadia
  Mono or Consolas for addresses. Tracking is size-specific: −1.6 % at 28 px display, −0.8 % at 20 px,
  0 at body, +1.5 % for 11 px caption caps. Leading tightens as size grows. Numbers are tabular.
- **Colour.** Neutral graphite surfaces; one accent (indigo) for selection and primary action;
  semantic green / amber / red only for state. Kind marks have fixed hues so a file's role is
  recognisable across views. Light and dark follow the system and switch with a cross-fade.
- **Reduced motion.** When Windows "Show animations" is off, springs resolve immediately and
  position changes become 120 ms opacity cross-fades. High-contrast mode swaps translucent fills for
  solid ones with defined borders.
- **Feedback kinds.** Status (rings, stage text), completion (row settles, a quiet toast), warning
  (amber mark with the reason in words), error (inline, with the detected format and the first 16
  bytes, as the workbench's diagnostic did).

## 7. Windows packaging

- Target `x86_64-pc-windows-msvc` when built on Windows; `x86_64-pc-windows-gnullvm` or `-gnu` when
  cross-built. `-C target-feature=+crt-static` in every case, so the only imports are system DLLs.
- Embedded manifest: `asInvoker`, Per-Monitor-V2 DPI awareness, `longPathAware`, UTF-8 active code
  page, Windows 10/11 `supportedOS`, common-controls v6 (for the system folder picker).
- `#![windows_subsystem = "windows"]` in release; `--self-test` and `--version` attach to the parent
  console so they still print from PowerShell.
- **Where data lives.** If a file named `tenure.portable` sits beside the executable, settings and
  cache go in `TenureData\` next to it (USB-stick mode). Otherwise settings are in
  `%APPDATA%\Tenure\settings.toml` and the cache in `%LOCALAPPDATA%\Tenure\cache\`. The cache is
  capped (default 30 GB, least-recently-used eviction) and can be cleared from Settings.
- No network sockets are opened anywhere in the binary. The vendored analyzer is built without its
  server, CLI and telemetry modules, which removes tokio and reqwest from the dependency graph.
- Third-party notices (HeapLens Apache-2.0, crate licenses) are embedded and shown under About.

## 8. Verification

| Layer | Check |
| --- | --- |
| Association | Unit tests over the real fixture names plus adversarial sets: two events from one PID 10 s apart, renamed files, conflicting embedded names, mixed PIDs. |
| Readers + writer | Byte equality with `work/browser-test/web-{legacy,openj9-sample,large-v5,capture,ibm8}.hprof`. |
| Encodings and containers | `work/revision-test/fixtures/{UTF16LE,UTF16BE,FB,VB,RDW,zOS,zOS-RDW,zOS-VB,AIX,gzip-hidden,formatted}`, `capture.zip`, `capture.tar.gz`, `truncated.phd`, `wrong.trc`. |
| Validator | Accepts every export above; rejects `revision-test/fixtures/short.hprof` at the right offset. |
| Engine | Summary, histogram and root counts equal to `work/heaplens-results.json` and the logged workbench numbers for the same inputs. |
| Watcher | Integration test that copies fixtures into a temp folder slowly and out of order and asserts one instance, correct grades, one autostart. |
| App | `tenure --self-test` runs the real pipeline without a window, on a dump built into the executable and in a scratch folder it removes: graphics adapter, writable data folder, a slow copy into a watched folder, autostart, a javacore arriving late that joins the event and re-runs it with its threads as roots, queries, a second event analysed while the first stays open, and the same again with the index on disk. `tenure --screenshot` renders fixed states for visual review. |
| Windows | PE import table lists system DLLs only; manifest present; executable runs as a standard user; `Tenure.exe --self-test` passes on a real Windows machine (macOS and Linux file locks are advisory and Windows locks are not, so only a run there finds that class of fault). |

## 9. Deliberate limits in this version

- Typed core recovery stays gated to what was verified: IBM Java 8 object layout with a v6 PHD.
  Other runtimes get the PHD projection and byte browsing.
- 7z, XZ, bzip2, compress and Zstandard are detected and reported, not unpacked.
- Snap traces give context and thread names; they are not formatted into trace points.
- AIX and z/OS core paths are ported with their constructed-fixture tests; production captures from
  those platforms still need independent confirmation, exactly as before.
- One Tenure window per cache folder is the tested arrangement. Run directories and memory
  reservations are claimed with locked files so that two windows sharing a cache do not delete
  or over-commit each other's work, but that was exercised only by tests, not by hand.
- A generated or dropped HPROF stays memory-mapped while its result is open, so Windows will not
  let it be deleted or replaced until the result is closed (analysed again, removed from the
  folder, or Tenure exits).
- When a new analysis would not fit in memory beside the open results, the least recently used
  result is closed first. Its summary stays on screen with a note; its tables need a re-run.
- How large a heap can be analysed is set by memory, and counted in objects rather than bytes.
  After a counting pass the engine prices the index and may reserve at most three quarters of
  installed memory, less what open results hold, and at most nine tenths of what the system
  reports free at that moment. Measured with `crates/tenure-engine/tests/scale.rs` on a 16 GB
  Mac, a ten-million-object heap (a 0.5 GB HPROF) is priced at 3.2 GiB with the index in
  memory (6 s; 2.0 GB really used) and 1.8 GiB with it on disk (46 s; 0.65 GB really used,
  0.4 GB of index files). On that arithmetic a 16 GB machine takes roughly 20 to 45 million
  objects with 4 to 8 GB free and about 75 million when idle; a 32 GB machine about twice that.
  Past the limit the run stops after the counting pass with a message; the converted HPROF and
  what the conversion found stay available. Known rough edges: the message advises closing
  programs even when the dump could never fit the machine, open results are closed before
  such a refusal, the reservation is two to three times what is really used and cannot be
  overridden, free disk space is not checked beforehand, and a full disk during conversion
  shows the system's own error text. Nothing above ten million objects has been run, and no
  real dump above 1.3 million.
- The Query tab shows the analyzer's tables as they are, including the converter's synthetic
  class anchors that every other view leaves out.
- Rendering on Windows was verified on Direct3D 12's software adapter (the test machine's
  graphics card had no vendor driver). The hardware Direct3D 12 and Vulkan paths use the same
  code but were not run on a Windows machine with a working GPU driver.
