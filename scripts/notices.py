#!/usr/bin/env python3
"""Write THIRD-PARTY-NOTICES.txt for the crates linked into one target's tenure executable.

    python3 scripts/notices.py <target-triple> <output-file>

Reads `cargo metadata`, walks the normal (linked) dependencies of tenure-app for that target,
leaves out proc-macros and build-only crates (they run at build time and are not shipped),
and writes: a table of crate, version, licence and source, then every distinct licence and
notice file those crates ship, each once, with the crates it belongs to. Standard library only.
"""

import json
import os
import subprocess
import sys

LICENCE_PREFIXES = ("license", "licence", "copying", "notice", "copyright", "unlicense")
# Bundled fonts carry their licences beside them (egui's default fonts: OFL, UFL, MIT).
FONT_LICENCES = ("ofl.txt", "ufl.txt", "-license.txt", "hack-regular.txt")


def licence_files(folder):
    for name in sorted(os.listdir(folder)):
        path = os.path.join(folder, name)
        if os.path.isfile(path) and name.lower().startswith(LICENCE_PREFIXES):
            yield name, path
    fonts = os.path.join(folder, "fonts")
    if os.path.isdir(fonts):
        for name in sorted(os.listdir(fonts)):
            if name.lower().endswith(FONT_LICENCES):
                yield "fonts/" + name, os.path.join(fonts, name)


def linked_packages(target):
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])
    root = next(i for i in workspace if packages[i]["name"] == "tenure-app")

    linked, stack = set(), [root]
    while stack:
        pid = stack.pop()
        if pid in linked:
            continue
        linked.add(pid)
        for dep in nodes[pid]["deps"]:
            normal = any(k["kind"] is None for k in dep["dep_kinds"])
            proc_macro = any("proc-macro" in t["kind"] for t in packages[dep["pkg"]]["targets"])
            if normal and not proc_macro:
                stack.append(dep["pkg"])

    return {i: packages[i] for i in linked if i not in workspace or not packages[i]["name"].startswith("tenure-")}


def main():
    targets, out = sys.argv[1], sys.argv[2]
    packages = {}
    for target in targets.split(","):
        packages.update(linked_packages(target))
    third_party = sorted(packages.values(), key=lambda p: (p["name"], p["version"]))
    texts = {}  # licence text -> [crate names]
    rows, bare = [], []
    for p in third_party:
        source = p.get("repository") or ("vendored in vendor/" + p["name"] if p["source"] is None else "crates.io")
        rows.append((f"{p['name']} {p['version']}", p.get("license") or "see licence file", source))
        found = False
        for name, path in licence_files(os.path.dirname(p["manifest_path"])):
            with open(path, encoding="utf-8", errors="replace") as f:
                text = f.read().strip().replace("\r\n", "\n")
            texts.setdefault(text, []).append(f"{p['name']} {p['version']} ({name})")
            found = True
        if not found:
            bare.append(f"{p['name']} {p['version']} ({p.get('license')})")

    width = max(len(r[0]) for r in rows)
    lic_width = min(40, max(len(r[1]) for r in rows))
    lines = [
        "Third-party software in Tenure",
        "==============================",
        "",
        "Tenure includes the following open-source components. Their licences are reproduced",
        "below, each distinct text once, followed by the components it covers. Tenure itself",
        "is licensed under the Apache License, Version 2.0; the HPROF analyzer in vendor/",
        "is derived from HeapLens, also under the Apache License, Version 2.0.",
        "",
        "Also linked statically: the Rust standard library (MIT OR Apache-2.0); for Windows,",
        "the mingw-w64 runtime start-up code and libmingwex (public domain and permissive",
        "licences, see mingw-w64's COPYING.MinGW-w64-runtime) and LLVM libunwind",
        "(Apache-2.0 WITH LLVM-exception), as shipped in Rust's rust-mingw component.",
        "",
        f"{len(rows)} components:",
        "",
    ]
    lines += [f"  {n.ljust(width)}  {l.ljust(lic_width)}  {s}" for n, l, s in rows]
    for text, owners in sorted(texts.items(), key=lambda kv: kv[1][0]):
        lines += ["", "", "-" * 78, "Applies to: " + ", ".join(owners), "-" * 78, "", text]
    if bare:
        lines += ["", "", "-" * 78,
                  "These components ship no licence file of their own; they are distributed under",
                  "the licences named in their package metadata, whose standard texts (MIT, Apache",
                  "License 2.0) appear above:", "-" * 78, ""] + ["  " + b for b in bare]
    with open(out, "w", encoding="utf-8", newline="\r\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{out}: {len(rows)} components, {len(texts)} distinct licence texts")


if __name__ == "__main__":
    main()
