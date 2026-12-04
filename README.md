# Tenure

One OpenJ9 out-of-memory event can leave four files in a dump directory. Tenure groups them by event, counts the objects in the heap, and lets you follow references from one object to the next. It converts IBM Java and Eclipse OpenJ9 portable heap dumps (`.phd`) to HPROF and opens standard Java `.hprof` files directly.

**Tenure runs fully offline in one portable Windows x64 executable.** You can take it to the machine holding the dump and run it as a standard user. It needs no JVM, browser, VS Code, or account. There is no AI in the application or its analysis, and it sends no telemetry. Sachin Gupta and the HeapLens contributors built the Rust analysis engine that runs inside Tenure. [HeapLens](https://github.com/sachinkg12/heaplens)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/tenure-overview.png">
  <img src="docs/images/tenure-overview-light.png" alt="Tenure's native Overview shows four files from one out-of-memory event alongside its largest retaining classes and the evidence that matched the files.">
</picture>

*The built-in demo, using synthetic incident data.*

## Try it on Windows

From a source checkout on macOS or Linux with rustup, Bash, and Python 3, run `bash scripts/build-windows.sh`. The build fetches its toolchain and dependencies as needed and produces `dist/Tenure.exe`. Copy the executable to a Windows 10 or 11 x64 machine with Direct3D 12 or Vulkan graphics. Double-click it and choose a dump folder, or start it from PowerShell.

```powershell
.\Tenure.exe --demo
.\Tenure.exe --watch C:\Dumps
```

For a USB stick or a self-contained case folder, create an empty file named `tenure.portable` beside the executable before starting it. Tenure then keeps its settings, converted heaps, and indexes in `TenureData\` alongside it. In the default mode it uses the current user's AppData directories. The **Evidence** tab shows the generated HPROF path so you can open the same file in another analyzer.

## What each file tells you

| File | What you can learn |
| --- | --- |
| Heap dump (`.phd`) | Count instances by class and browse the references recorded between objects. |
| Matching javacore | Connect named threads, stack frames, and class loaders to heap objects where their identities can be checked. |
| Matching Snap trace | Corroborate the JVM build and thread identities. A trace contributes context and supplies no GC roots. |
| Matching system core | Recover named fields, array contents and slots, and additional roots when the memory layout can be verified. Typed recovery currently requires a compatible IBM Java 8 layout and a J9 v6 PHD. |

**Class counts and reference browsing are the strongest uses of a PHD alone.** The format omits field names, primitive values, original null positions in object arrays, and a complete set of GC roots. To write HPROF, Tenure gives references synthetic names, fills missing primitive arrays with zeros, and adds a visible `phd2hprof/SyntheticClassRoots` anchor. Retained sizes and leak rankings depend on those roots. The Evidence tab records what each companion contributed and which roots the analysis used. [OpenJ9 heap dump format](https://eclipse.dev/openj9/docs/dump_heapdump/)

In Kevin Grigorenko's public IBM Java 8 example, the PHD shows a Derby `ConcurrentCache`. With the matching core, you can follow its `name` field to the string `PageCache`. Tenure's 321 MB HPROF for that capture matches the earlier browser converter's output byte for byte. [IBM's cache investigation](https://community.ibm.com/community/user/blogs/kevin-grigorenko1/2022/04/18/lessons-from-the-field-16-tune-caches-with-heapdum) · [Conversion test](crates/tenure-capture/tests/golden_capture.rs)

## A heap you can reproduce

The example generator writes a 10 KB PHD with one thumbnail cache. Open it in Tenure and the histogram shows 256 `example.CacheEntry` objects and 256 byte arrays. Each entry points to a 32 KiB array, accounting for 8 MiB of payload. The PHD records the array lengths, so you can establish the size of the cache even though the image bytes are absent. [Example generator](examples/thumbnail-cache.py) · [Histogram from this file](docs/images/thumbnail-cache.png)

```sh
uv run --no-project python examples/thumbnail-cache.py thumbnails.phd
```

## Source and credits

The full Tenure source is here, including the Rust readers for IBM dump formats, the HPROF writer, native interface, analysis engine, and build scripts. IBM distributes its JVM, SDK, and diagnostic JARs separately. Tenure builds and runs without them.

Tenure uses **HeapLens** for HPROF indexing, dominators, retained sizes, leak suspects, and HeapQL. We thank **Sachin Gupta and the HeapLens contributors** for making that engine available under Apache 2.0. The copy in this tree is pinned to commit `8f5b776`. Its notice records the changes for Tenure and the separate license for the underlying `jvm-hprof` parser. [Upstream revision](https://github.com/sachinkg12/heaplens/tree/8f5b7762972e96eb0cfefe31d0085af143f72cfc/hprof-analyzer) · [HeapLens notices](vendor/hprof-analyzer/NOTICE) · [Tenure license](LICENSE)
