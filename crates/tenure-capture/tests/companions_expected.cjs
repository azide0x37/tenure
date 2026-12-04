// Generates the expected values for tests/companions.rs and tests/containers.rs by running the
// workbench's own readers (work/browser-src/*.js) under Node.
//
//   node crates/tenure-capture/tests/companions_expected.cjs [dump-dir]
//
// Writes companions_expected.json and containers_expected.json next to this script. With a
// dump-dir it also writes the full JSON of every reader result there, for diffing by hand
// (the Rust tests write theirs when TENURE_DUMP_DIR is set).
//
// The workbench is a set of classic scripts for a browser worker. The shim below supplies the
// two things Node lacks: FileReaderSync, and Blobs whose bytes can be read synchronously.
"use strict";
const fs = require("node:fs"), path = require("node:path"), vm = require("node:vm"), zlib = require("node:zlib");

const here = __dirname;
const work = path.resolve(process.env.TENURE_TEST_FIXTURES || path.join(here, "../../../fixtures"));
const src = path.join(work, "browser-src");
const dumpDir = process.argv[2] || null;

// ---- browser shim -------------------------------------------------------------------------
const BYTES = Symbol("bytes");
const NativeBlob = globalThis.Blob;
function bytesOf(p) {
  if (p && p[BYTES]) return p[BYTES];
  if (typeof p === "string") return Buffer.from(p);
  if (p instanceof ArrayBuffer) return Buffer.from(p);
  if (ArrayBuffer.isView(p)) return Buffer.from(p.buffer, p.byteOffset, p.byteLength);
  throw Error("unsupported blob part");
}
class SBlob extends NativeBlob {
  constructor(parts = [], opts = {}) {
    const bs = parts.map(bytesOf);
    super(bs, opts);
    this[BYTES] = Buffer.concat(bs);
  }
  slice(a = 0, b = this.size) {
    const n = this.size, s = a < 0 ? Math.max(n + a, 0) : Math.min(a, n), e = b < 0 ? Math.max(n + b, 0) : Math.min(b, n);
    return new SBlob([this[BYTES].subarray(s, Math.max(s, e))]);
  }
}
class SFile extends SBlob {
  constructor(parts, name, opts = {}) { super(parts, opts); this.name = name; this.lastModified = opts.lastModified ?? 0; }
}
class FileReaderSync {
  readAsArrayBuffer(blob) { const b = blob[BYTES]; return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength); }
}
Response.prototype.blob = async function () { return new SBlob([new Uint8Array(await this.arrayBuffer())]); };

const context = vm.createContext({
  Blob: SBlob, File: SFile, FileReaderSync, TextDecoder, TextEncoder, DecompressionStream, Response, TransformStream,
  console, self: {postMessage() {}}, message() {},
});
const code = ["phd.js", "formats.js", "companions.js"].map(f => fs.readFileSync(path.join(src, f), "utf8")).join("\n;\n") +
  "\n;({signature, classifyName, unwrapCapture, readJavacore, snapInput, CRC})";
const W = vm.runInContext(code, context);

// ---- serialisation ------------------------------------------------------------------------
const hex = v => "0x" + v.toString(16);
function canonical(v) {
  if (Array.isArray(v)) return v.map(canonical);
  if (v && typeof v === "object") return Object.fromEntries(Object.keys(v).sort().map(k => [k, canonical(v[k])]));
  return v;
}
const json = v => JSON.stringify(canonical(v));
function fnv(str) {
  let h = 0xcbf29ce484222325n;
  for (const b of Buffer.from(str, "utf8")) h = BigInt.asUintN(64, (h ^ BigInt(b)) * 0x100000001b3n);
  return h.toString(16).padStart(16, "0");
}
function crc(bytes) { let c = 0xffffffff; for (const x of bytes) c = W.CRC[(c ^ x) & 255] ^ (c >>> 8); return ((c ^ 0xffffffff) >>> 0).toString(16).padStart(8, "0"); }

function javacoreJson(jc) {
  return {
    name: jc.name, encoding: jc.encoding, pid: jc.pid, build: jc.build, internal: jc.internal, date: jc.date, event: jc.event,
    threads: jc.threads.map(t => ({name: t.name, vm: t.vm, id: hex(t.id), state: t.state,
      frames: t.frames.map(f => ({raw: f.raw, cls: f.cls, method: f.method, file: f.file, line: f.line}))})),
    byObject: [...jc.byObject].map(([id, t]) => [hex(id), jc.threads.indexOf(t)]),
    loaders: [...jc.loaders].map(([id, name]) => [hex(id), name]),
    classLoaders: [...jc.classLoaders].map(([name, ids]) => [name, [...ids].map(hex)]),
  };
}
function snapJson(s) {
  return {
    name: s.name, formatted: Boolean(s.formatted), version: String(s.version), build: s.build,
    width: s.width ?? null, buffers: s.buffers, trailing: s.trailing ?? null,
    names: [...s.names], lines: s.lines ?? [],
  };
}
// Large collections are committed as a hash; scalars and counts are kept readable.
function digest(full) {
  const out = {};
  for (const [k, v] of Object.entries(full)) {
    if (Array.isArray(v)) { out[k + "Count"] = v.length; out[k + "Hash"] = fnv(json(v)); }
    else if (k === "internal" && typeof v === "string") out[k] = v.replaceAll("\\", "/").split("/").at(-1);
    else out[k] = v;
  }
  return out;
}
function fileFrom(p) { const b = fs.readFileSync(p); return new SFile([b], path.basename(p), {lastModified: 0}); }
function described(f) { return {name: f.name, size: f.size, crc: crc(f[BYTES])}; }

async function unwrap(file, role) {
  const notes = [], extra = {};
  try {
    const inner = await W.unwrapCapture(file, role, notes, extra);
    const extras = {};
    for (const k of Object.keys(extra).sort()) extras[k] = described(await extra[k]());
    return {result: {...described(inner), notes, extra: extras}, inner};
  } catch (e) {
    return {result: {error: e.message, notes}, inner: null};
  }
}

function dump(label, value) {
  if (!dumpDir) return;
  fs.mkdirSync(dumpDir, {recursive: true});
  fs.writeFileSync(path.join(dumpDir, label.replace(/[\\/]/g, "_") + ".json"), JSON.stringify(canonical(value), null, 1));
}

async function readCompanion(file, role, label) {
  try {
    if (role === "java") { const full = javacoreJson(await W.readJavacore(file)); dump(label, full); return digest(full); }
    const full = snapJson(await W.snapInput(file)); dump(label, full); return digest(full);
  } catch (e) { return {error: e.message}; }
}

// ---- fixtures -----------------------------------------------------------------------------
const FIXTURES = [
  ...["AIX", "FB", "RDW", "UTF16BE", "UTF16LE", "VB", "zOS", "zOS-RDW", "zOS-VB", "gzip-hidden", "formatted"]
    .flatMap(d => { const dir = path.join(work, "revision-test/fixtures", d); return fs.existsSync(dir) ? fs.readdirSync(dir).sort().map(f => `revision-test/fixtures/${d}/${f}`) : []; }),
  ...["capture.zip", "capture.tar.gz", "short.hprof", "wrong.trc"].map(f => "revision-test/fixtures/" + f),
  ...fs.readdirSync(path.join(work, "browser-test/capture")).sort().map(f => "browser-test/capture/" + f),
  ...fs.readdirSync(path.join(work, "browser-test/ibm8")).filter(f => /^(javacore|Snap)/.test(f)).sort().map(f => "browser-test/ibm8/" + f),
  ...fs.readdirSync(path.join(work, "browser-test/ebcdic")).sort().map(f => "browser-test/ebcdic/" + f),
  "browser-test/renamed.phd",
  ...fs.readdirSync(path.join(work, "browser-test")).filter(f => /^heapdump.*\.phd\.gz$/.test(f)).sort().map(f => "browser-test/" + f),
];

// ---- synthetic archives -------------------------------------------------------------------
// Built here so both sides read identical bytes; the Rust test rebuilds them from the hex.
const crcBuf = b => parseInt(crc(b), 16);
function zip(members, {zip64 = false, comment = ""} = {}) {
  const locals = [], central = [];
  let off = 0;
  for (const m of members) {
    const name = Buffer.from(m.name), data = Buffer.from(m.data);
    const method = m.method ?? 8, packed = method === 8 ? zlib.deflateRawSync(data) : data;
    const c = m.crc ?? crcBuf(data), flags = m.flags ?? 0;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0); local.writeUInt16LE(20, 4); local.writeUInt16LE(flags, 6); local.writeUInt16LE(method, 8);
    local.writeUInt32LE(c, 14); local.writeUInt32LE(packed.length, 18); local.writeUInt32LE(data.length, 22); local.writeUInt16LE(name.length, 26);
    locals.push(local, name, packed);
    let extra = Buffer.alloc(0);
    const cd = Buffer.alloc(46);
    cd.writeUInt32LE(0x02014b50, 0); cd.writeUInt16LE(45, 4); cd.writeUInt16LE(20, 6); cd.writeUInt16LE(flags, 8); cd.writeUInt16LE(method, 10);
    cd.writeUInt32LE(c, 16);
    if (zip64) {
      extra = Buffer.alloc(4 + 24); extra.writeUInt16LE(1, 0); extra.writeUInt16LE(24, 2);
      extra.writeBigUInt64LE(BigInt(m.declared ?? data.length), 4); extra.writeBigUInt64LE(BigInt(packed.length), 12); extra.writeBigUInt64LE(BigInt(off), 20);
      cd.writeUInt32LE(0xffffffff, 20); cd.writeUInt32LE(0xffffffff, 24); cd.writeUInt32LE(0xffffffff, 42);
    } else {
      cd.writeUInt32LE(packed.length, 20); cd.writeUInt32LE(m.declared ?? data.length, 24); cd.writeUInt32LE(off, 42);
    }
    cd.writeUInt16LE(name.length, 28); cd.writeUInt16LE(extra.length, 30);
    central.push(cd, name, extra);
    off += 30 + name.length + packed.length;
  }
  const dir = Buffer.concat(central), parts = [...locals, dir];
  const end = Buffer.alloc(22), com = Buffer.from(comment);
  end.writeUInt32LE(0x06054b50, 0);
  if (zip64) {
    const e64 = Buffer.alloc(56), loc = Buffer.alloc(20), at = off + dir.length;
    e64.writeUInt32LE(0x06064b50, 0); e64.writeBigUInt64LE(44n, 4); e64.writeUInt16LE(45, 12); e64.writeUInt16LE(45, 14);
    e64.writeBigUInt64LE(BigInt(members.length), 24); e64.writeBigUInt64LE(BigInt(members.length), 32);
    e64.writeBigUInt64LE(BigInt(dir.length), 40); e64.writeBigUInt64LE(BigInt(off), 48);
    loc.writeUInt32LE(0x07064b50, 0); loc.writeBigUInt64LE(BigInt(at), 8); loc.writeUInt32LE(1, 16);
    parts.push(e64, loc);
    end.writeUInt16LE(0xffff, 8); end.writeUInt16LE(0xffff, 10); end.writeUInt32LE(0xffffffff, 12); end.writeUInt32LE(0xffffffff, 16);
  } else {
    end.writeUInt16LE(members.length, 8); end.writeUInt16LE(members.length, 10); end.writeUInt32LE(dir.length, 12); end.writeUInt32LE(off, 16);
  }
  end.writeUInt16LE(com.length, 20);
  parts.push(end, com);
  return Buffer.concat(parts);
}
function tarHeader(name, size, type = "0", prefix = "") {
  const h = Buffer.alloc(512);
  h.write(name.slice(0, 100), 0); h.write("0000644\0", 100); h.write("0000000\0", 108); h.write("0000000\0", 116);
  h.write(size.toString(8).padStart(11, "0") + "\0", 124); h.write("00000000000\0", 136); h.write("        ", 148);
  h.write(type, 156); h.write("ustar\0", 257); h.write("00", 263); h.write(prefix, 345);
  let sum = 0; for (const x of h) sum += x;
  h.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
  return h;
}
const pad = b => Buffer.concat([b, Buffer.alloc((512 - b.length % 512) % 512)]);
function tar(members) {
  const parts = [];
  for (const m of members) {
    const data = Buffer.from(m.data);
    if (m.long) { const ln = Buffer.from(m.name + "\0"); parts.push(tarHeader("././@LongLink", ln.length, "L"), pad(ln)); }
    if (m.pax) { const rec = ` path=${m.name}\n`; let s = rec.length + 1; while (String(s).length + rec.length !== s) s = String(s).length + rec.length; const body = Buffer.from(s + rec); parts.push(tarHeader("PaxHeader", body.length, "x"), pad(body)); }
    parts.push(tarHeader(m.long || m.pax ? "short-name" : m.name, data.length, m.type ?? "0", m.prefix ?? ""), pad(data));
  }
  parts.push(Buffer.alloc(1024));
  return Buffer.concat(parts);
}
const gz = b => zlib.gzipSync(b, {mtime: 0});
const JAVACORE = "0SECTION       TITLE subcomponent dump routine\nNULL           ===============================\n" +
  "1TISIGINFO     Dump Requested By User (00100000) Through com.ibm.jvm.Dump.javaDump\n1TIDATETIME    Date: 2020/01/01 at 12:00:00:000\n" +
  "1TIFILENAME    Javacore filename:    /tmp/javacore.20200101.120000.123.0003.txt\n0SECTION       ENVINFO subcomponent dump routine\n" +
  "1CIJAVAVERSION JRE 1.8.0 Linux amd64-64 (build 8.0.6.11 - pxa6480sr6fp11-20200424_01(SR6 FP11))\n1CIPROCESSID   Process ID: 123 (0x7B)\n" +
  "0SECTION       THREADS subcomponent dump routine\n3XMTHREADINFO      \"main\" J9VMThread:0x0000000001234500, java/lang/Thread:0x00000000FFF00010, state:R, prio=5\n" +
  "4XESTACKTRACE                at java/lang/Object.wait(Native Method)\n4XESTACKTRACE                at com/example/App.run(App.java:42(Compiled Code))\n" +
  "0SECTION       CLASSES subcomponent dump routine\n2CLTEXTCLLOAD  \tLoader sun/misc/Launcher$AppClassLoader(0x00000000FFF00100), Parent sun/misc/Launcher$ExtClassLoader(0x0)\n" +
  "3CLTEXTCLASS   \t\tcom/example/App(0x0000000000ABC000)\nNULL           ------- END OF DUMP -------\n";
const PHD = Buffer.concat([Buffer.from([0, 18]), Buffer.from("portable heap dump"), Buffer.from([0, 0, 0, 6, 0, 0, 0, 5, 1, 2, 2, 3])]);
function nest(b, n) { for (let i = 0; i < n; i++) b = gz(b); return b; }
const SYNTHETIC = {
  "stored.zip": zip([{name: "dir/heapdump.20200101.120000.123.0001.phd", data: PHD, method: 0}, {name: "dir/javacore.20200101.120000.123.0003.txt", data: JAVACORE, method: 0}]),
  "deflate64.zip": zip([{name: "heapdump.20200101.120000.123.0001.phd", data: PHD}, {name: "javacore.20200101.120000.123.0003.txt", data: JAVACORE}], {zip64: true}),
  "macosx.zip": zip([{name: "__MACOSX/._heapdump.phd", data: "junk", method: 0}, {name: "folder/", data: "", method: 0}, {name: "heapdump.phd", data: PHD}], {comment: "note"}),
  "badcrc.zip": zip([{name: "heapdump.phd", data: PHD, crc: 1234}]),
  "oversize.zip": zip([{name: "heapdump.phd", data: PHD, declared: 8}]),
  "encrypted.zip": zip([{name: "heapdump.phd", data: PHD, flags: 1}]),
  "two-phd.zip": zip([{name: "a.phd", data: PHD}, {name: "b.phd", data: PHD}]),
  "nested.zip": zip([{name: "inner.zip", data: zip([{name: "heapdump.phd", data: PHD}]), method: 0}]),
  "gz-in-zip.zip": zip([{name: "heapdump.20200101.120000.123.0001.phd.gz", data: gz(PHD)}, {name: "Snap.20200101.120000.123.0004.trc", data: "Trace Summary\nActive threads\n0x10 main\n"}]),
  "single-other.zip": zip([{name: "renamed.bin", data: PHD}]),
  "traversal.tar": tar([{name: "../../evil/javacore.20200101.120000.123.0003.txt", data: JAVACORE}, {name: "/abs/heapdump.phd", data: PHD}]),
  "longname.tar": tar([{name: "a/" + "x".repeat(120) + "/heapdump.phd", data: PHD, long: true}, {name: "p/javacore.txt", data: JAVACORE, pax: true}, {name: "d/", data: "", type: "5"}]),
  "prefix.tar": tar([{name: "heapdump.phd", data: PHD, prefix: "some/dir"}]),
  "gz-in-tar.tar.gz": gz(tar([{name: "heapdump.phd.gz", data: gz(PHD)}, {name: "core.dmp", data: Buffer.from([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1, 0])}])),
  "truncated.tar": tar([{name: "heapdump.phd", data: PHD}]).subarray(0, 520),
  "badsum.tar": (() => { const t = tar([{name: "heapdump.phd", data: PHD}]); t[0] = 0x48; return t; })(),
  "deep.phd.gz": nest(PHD, 6),
  "ok.phd.gz.gz": nest(PHD, 2),
  "nocomment.zip": zip([{name: "heapdump.phd", data: PHD}]).subarray(0, 40),
  "bomb-ish.zip": zip([{name: "javacore.txt", data: "x".repeat(200000)}]),
  "xz.phd": Buffer.from([0xfd, 0x37, 0x7a, 0x58, 0x5a, 0, 0, 4]),
  "bz.phd": Buffer.from("BZh91AY&SY"),
};

(async () => {
  const companions = {}, containers = {}, signatures = {};
  async function visit(label, file) {
    const sig = W.signature(file);
    signatures[label] = {kind: sig.kind, head: sig.head, size: sig.size, classify: W.classifyName(file.name)};
    const roles = ["capture.zip", "capture.tar.gz"].includes(file.name) || label.startsWith("synthetic/") ? ["phd", "java", "snap", "core"] : [W.classifyName(file.name) || "phd"];
    for (const role of roles) {
      const {result, inner} = await unwrap(file, role);
      containers[label + "#" + role] = result;
      if (inner && (role === "java" || role === "snap") && !label.startsWith("synthetic/"))
        companions[label + "#" + role] = await readCompanion(inner, role, label + "#" + role);
    }
  }
  for (const rel of FIXTURES) {
    const p = path.join(work, rel);
    if (!fs.existsSync(p)) { console.error("absent, skipped:", rel); continue; }
    await visit(rel, fileFrom(p));
  }
  const synthetic = {};
  for (const [name, bytes] of Object.entries(SYNTHETIC)) {
    synthetic[name] = Buffer.from(bytes).toString("hex");
    await visit("synthetic/" + name, new SFile([bytes], name, {lastModified: 0}));
  }
  const sorted = o => Object.fromEntries(Object.keys(o).sort().map(k => [k, o[k]]));
  fs.writeFileSync(path.join(here, "companions_expected.json"), JSON.stringify(sorted(companions), null, 1) + "\n");
  fs.writeFileSync(path.join(here, "containers_expected.json"), JSON.stringify({signatures: sorted(signatures), unwrap: sorted(containers), synthetic}, null, 1) + "\n");
  console.log(Object.keys(companions).length, "companion results,", Object.keys(containers).length, "unwrap results");
})().catch(e => { console.error(e); process.exitCode = 1; });
