# Contributing to Tenure

Tenure helps people investigate JVM dumps on their own computers. A good first contribution is a small case where you know what the dump contains and can show exactly what Tenure should report.

## Run the app

Fork the repository and clone your fork. Install stable Rust with rustup. On macOS, install the Xcode Command Line Tools. On Windows, the default MSVC Rust toolchain uses the Visual Studio C++ Build Tools and Windows SDK. From the repository root, launch the built-in demo.

```sh
cargo run --locked -p tenure-app -- --demo
```

To exercise the real watcher and reader, launch without `--demo`, choose an empty watch folder in the app, then copy the example PHD into it. The example contains 256 thumbnails with 8 MiB of byte-array payload. You can regenerate it from the included source. [Example heap](examples/thumbnail-cache.phd) · [Generator](examples/thumbnail-cache.py)

## Find the code

| If you are working on | Start here |
| --- | --- |
| Reading PHDs and companion files or writing HPROF | [tenure-capture](crates/tenure-capture) |
| Matching files from the same event and representing results | [tenure-core](crates/tenure-core) |
| Watching folders and detecting completed copies | [tenure-watch](crates/tenure-watch) |
| Scheduling analysis and querying the heap | [tenure-engine](crates/tenure-engine) |
| The desktop interface | [tenure-app](crates/tenure-app) |
| HeapLens indexing or graph algorithms | [Vendored analyzer and change notice](vendor/hprof-analyzer/NOTICE) |

The application runs offline. Keep heap analysis local and distinguish values recorded by the JVM from values reconstructed during conversion. When changing the vendored HeapLens code, record the modification in its notice and preserve the upstream attribution. [Design notes](DESIGN.md) · [Apache 2.0 license](LICENSE)

## Test a change

Run the capture, event matching, watcher and engine tests on Linux, macOS or Windows.

```sh
cargo test --locked -p tenure-capture -p tenure-core -p tenure-engine -p tenure-watch -- --test-threads=1
```

For interface work, run `cargo test --locked -p tenure-app` on Windows or macOS. For analyzer changes, run `cargo test --locked -p hprof-analyzer --lib -- --test-threads=1`.

CI on Linux, Windows, Intel Mac and Apple Silicon compares PHD v4, v5 and v6 conversions and four constructed core variants byte for byte with exports from the independent browser workbench. The checkout includes those inputs and expected files. The engine also checks the OpenJ9 sample against recorded HeapLens results. A missing reference file fails the test. [Fixture provenance](test-support/goldens/README.md)

The larger workbench comparisons appear as `ignored` with a reason. To run the capture fidelity suite with the full external corpus and Node.js installed, use the following command. It includes the 321 MB IBM Java 8 export comparison and excludes the timing benchmarks.

```sh
TENURE_TEST_FIXTURES=/absolute/path/to/work cargo test --release --locked -p tenure-capture -- --include-ignored --skip time_ --test-threads=1
```

`TENURE_TEST_FIXTURES` overrides the fixture root. Without it, tests use a local `fixtures/` directory if present, then the bundled `test-support/goldens/`. A partial override will report missing required files.

## Open a pull request

Branch from current `main` and target `main`. Describe the behavior a user will see and how someone else can reproduce or verify it. Small synthetic heaps, invented thread names and screenshots of the built-in demo make good examples. A production heap, javacore, trace, core or screenshot can disclose credentials, application data or internal paths. Use synthetic data in public issues, tests and attachments.

GitHub Actions builds the portable Windows x64 executable, runs its self-test on Windows, builds both Mac architectures and checks the universal disk image. First-time fork contributions may wait for a maintainer to start CI. The repository owner, **@azide0x37**, authorizes merges after the checks pass. Anyone can propose changes and review them. [Build workflow](.github/workflows/release.yml)

Report ordinary bugs in Issues. Use GitHub's private reporting channel for vulnerabilities. [Issue tracker](https://github.com/azide0x37/tenure/issues) · [Security reporting](SECURITY.md)

## Release builds and signing

The same workflow runs on `main` and `v*` tags and supports a manual build. Its artifacts are a Windows executable, two native Mac binaries and an ad-hoc-signed universal DMG for testing. Contributor builds use hosted runners with read-only repository access.

For an official Mac release, the maintainer uses the successful tag-push run, verifies its commit matches the tag on `main`, and downloads the two native binaries from that run. From a checkout of that revision, `bash scripts/build-macos.sh --notarize <arm64-binary> <intel-binary>` assembles the app, signs and notarizes both the app and DMG, and staples their tickets. Set `TENURE_SIGN_IDENTITY` and `TENURE_NOTARY_PROFILE` in the local shell. The Developer ID private key and notary credentials stay in the maintainer's Mac Keychain. [Mac packaging script](scripts/build-macos.sh)
