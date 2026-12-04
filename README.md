# Tenure

Tenure is a desktop heap analyzer for IBM Java and Eclipse OpenJ9. Leave it open on your laptop, watching the shared folder where your servers send JVM dumps. When a new incident folder appears, Tenure matches the heap dump with any javacore, Snap trace, or system core from the same event. Open the incident to see which classes fill the heap and follow references from one object to the next.

**All analysis runs on your laptop.** The Windows app is a single portable executable. Tenure uses your existing permissions to read a shared drive and works fully offline with local dumps. It needs no internet connection, JVM, browser, VS Code, or account. There is no AI in the application or its analysis, and it sends no telemetry. Sachin Gupta and the HeapLens contributors built the Rust analysis engine that runs inside Tenure. [HeapLens](https://github.com/sachinkg12/heaplens)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/tenure-overview.png">
  <img src="docs/images/tenure-overview-light.png" alt="Tenure's native Overview shows four files from one out-of-memory event alongside its largest retaining classes and the evidence that matched the files.">
</picture>

*The built-in demo, using synthetic incident data.*

## Watch a dump folder

Open Tenure from its icon on your desktop, taskbar, or Dock and select **Choose a folder to watch…**. Pick the parent folder where your collection job delivers new incidents, such as `\\fileserver\jvm-dumps` on Windows or the same share mounted on your Mac. Tenure remembers your choice and watches three levels of subfolders by default.

Suppose your collector creates `orders-02/2026-12-04_0917/` on that share and writes the heap dump first. With **Analyze dumps as they arrive** on (the default), Tenure waits for the file to stop changing, then starts the analysis. If the matching javacore finishes copying a minute later, Tenure updates the same incident. For heaps already on the share when you open the app, select **Analyze** whenever you need them.

Tenure opens standard Java `.hprof` files directly. For an OpenJ9 `.phd`, it writes a standard HPROF to its local cache. Open **Evidence** to find that file and use it in another analyzer.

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

## Desktop builds

`Tenure.exe` runs as a standard user on Windows 10 or 11 x64 with Direct3D 12 or Vulkan graphics. Settings and cached analyses live in your AppData folders by default. To keep them beside the app, place an empty `tenure.portable` file next to the executable. Tenure then uses `TenureData\` in that folder.

The same interface runs in macOS development builds. The Windows packaging script builds the executable and distribution zip from a source checkout on macOS or Linux with rustup, Bash, and Python 3. [Windows build script](scripts/build-windows.sh)

## Source and credits

The full Tenure source is here, including the Rust readers for IBM dump formats, the HPROF writer, native interface, analysis engine, and build scripts. IBM distributes its JVM, SDK, and diagnostic JARs separately. Tenure builds and runs without them.

Tenure uses **HeapLens** for HPROF indexing, dominators, retained sizes, leak suspects, and HeapQL. We thank **Sachin Gupta and the HeapLens contributors** for making that engine available under Apache 2.0. The copy in this tree is pinned to commit `8f5b776`. Its notice records the changes for Tenure and the separate license for the underlying `jvm-hprof` parser. [Upstream revision](https://github.com/sachinkg12/heaplens/tree/8f5b7762972e96eb0cfefe31d0085af143f72cfc/hprof-analyzer) · [HeapLens notices](vendor/hprof-analyzer/NOTICE) · [Tenure license](LICENSE)
