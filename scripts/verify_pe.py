#!/usr/bin/env python3
"""Check a Windows executable without running it: architecture, subsystem, security flags,
imported DLLs and embedded resources. Standard library only.

    python3 scripts/verify_pe.py dist/Tenure.exe

Prints what it finds and exits non-zero if anything is off: not x86-64, not a GUI program,
ASLR / NX / high-entropy VA missing, a DLL that is not part of Windows 10, or a missing
manifest, icon or version resource.
"""

import re
import struct
import sys

# DLLs every Windows 10 and 11 installation has. The api-ms-win-crt-* sets are the Universal
# C Runtime, part of Windows 10; api-ms-win-core-synch-l1-2-0 has been there since Windows 8.
SYSTEM_DLLS = {
    "kernel32.dll", "ntdll.dll", "user32.dll", "gdi32.dll", "advapi32.dll", "shell32.dll",
    "ole32.dll", "oleaut32.dll", "comctl32.dll", "comdlg32.dll", "dwmapi.dll", "uxtheme.dll",
    "imm32.dll", "d3d12.dll", "dxgi.dll", "d3dcompiler_47.dll", "opengl32.dll", "ws2_32.dll",
    "bcrypt.dll", "bcryptprimitives.dll", "userenv.dll", "dbghelp.dll", "propsys.dll",
    "shlwapi.dll", "winmm.dll", "version.dll", "setupapi.dll", "cfgmgr32.dll", "hid.dll",
    "uiautomationcore.dll", "combase.dll", "secur32.dll", "crypt32.dll", "dcomp.dll", "msvcrt.dll",
    "api-ms-win-core-synch-l1-2-0.dll", "api-ms-win-core-winrt-l1-1-0.dll",
    "api-ms-win-core-winrt-string-l1-1-0.dll", "api-ms-win-core-winrt-error-l1-1-0.dll",
}
UCRT = re.compile(r"^api-ms-win-crt-[a-z]+-l1-1-0\.dll$")
FORBIDDEN = re.compile(r"^(libgcc|libwinpthread|libstdc\+\+|libunwind|vcruntime|msvcp|ucrtbased|std-)", re.I)


def main(path, notices_path=None):
    data = open(path, "rb").read()
    problems = []
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    assert data[pe:pe + 4] == b"PE\0\0", "not a PE file"
    machine, nsections, timestamp = struct.unpack_from("<HHI", data, pe + 4)
    opt_size = struct.unpack_from("<H", data, pe + 20)[0]
    opt = pe + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    subsystem, dll_chars = struct.unpack_from("<HH", data, opt + 68)
    major_os, minor_os = struct.unpack_from("<HH", data, opt + 40)
    major_ss, minor_ss = struct.unpack_from("<HH", data, opt + 48)
    dirs = opt + 112
    directory = [struct.unpack_from("<II", data, dirs + 8 * i) for i in range(16)]
    sections = []
    for i in range(nsections):
        s = opt + opt_size + 40 * i
        name = data[s:s + 8].rstrip(b"\0").decode()
        vsize, vaddr, rsize, rptr = struct.unpack_from("<IIII", data, s + 8)
        sections.append((name, vaddr, max(vsize, rsize), rptr))

    def at(rva):
        for _, va, size, ptr in sections:
            if va <= rva < va + size:
                return rva - va + ptr
        raise ValueError(hex(rva))

    def cstr(off):
        return data[off:data.index(b"\0", off)].decode()

    print(f"file        {path}, {len(data):,} bytes")
    print(f"machine     {machine:#06x}" + (" x86-64" if machine == 0x8664 else ""))
    print(f"format      {'PE32+' if magic == 0x20B else 'PE32'}, link timestamp {timestamp}")
    print(f"subsystem   {subsystem}" + {2: " Windows GUI", 3: " console"}.get(subsystem, "") + f", needs Windows {major_ss}.{minor_ss}+")
    flags = {0x20: "HIGH_ENTROPY_VA", 0x40: "DYNAMIC_BASE (ASLR)", 0x100: "NX_COMPAT (DEP)", 0x8000: "TERMINAL_SERVER_AWARE"}
    print("flags       " + ", ".join(v for k, v in flags.items() if dll_chars & k))
    print("sections    " + ", ".join(s[0] for s in sections))
    if machine != 0x8664:
        problems.append("not x86-64")
    if subsystem != 2:
        problems.append("not a GUI-subsystem program")
    for bit in (0x20, 0x40, 0x100):
        if not dll_chars & bit:
            problems.append("missing " + flags[bit])

    # Imports and delay-load imports.
    dlls = []
    rva = directory[1][0]
    off = at(rva) if rva else None
    while off is not None:
        name_rva = struct.unpack_from("<I", data, off + 12)[0]
        if not name_rva:
            break
        dlls.append(cstr(at(name_rva)))
        off += 20
    rva = directory[13][0]
    off = at(rva) if rva else None
    while off is not None:
        name_rva = struct.unpack_from("<I", data, off + 4)[0]
        if not name_rva:
            break
        dlls.append(cstr(at(name_rva)) + " (delay-loaded)")
        off += 32
    print(f"imports     {len(dlls)} DLLs")
    for dll in dlls:
        base = dll.split(" ")[0].lower()
        ok = (base in SYSTEM_DLLS or UCRT.match(base)) and not FORBIDDEN.match(base)
        print(f"  {'ok ' if ok else 'BAD'} {dll}")
        if not ok:
            problems.append(f"imports {dll}")

    # Resources: type -> [(id, data)].
    res = {}
    rva, _ = directory[2]
    if rva:
        base = at(rva)

        def walk(off, depth, path):
            named, ids = struct.unpack_from("<HH", data, off + 12)
            for i in range(named + ids):
                ident, target = struct.unpack_from("<II", data, off + 16 + 8 * i)
                if target & 0x80000000:
                    walk(base + (target & 0x7FFFFFFF), depth + 1, path + [ident])
                else:
                    drva, dsize = struct.unpack_from("<II", data, base + target)
                    res.setdefault(path[0], []).append((path[1], data[at(drva):at(drva) + dsize]))

        walk(base, 0, [])
    names = {3: "RT_ICON", 14: "RT_GROUP_ICON", 16: "RT_VERSION", 24: "RT_MANIFEST"}
    print("resources   " + ", ".join(f"{names.get(t, t)} x{len(v)}" for t, v in sorted(res.items())))
    for t in names:
        if t not in res:
            problems.append("no " + names[t])
    if notices_path:
        with open(notices_path, "rb") as notices:
            if dict(res.get(10, [])).get(1) != notices.read():
                problems.append("third-party notices missing or differ from the release copy")
    if 14 in res:
        group = res[14][0][1]
        count = struct.unpack_from("<H", group, 4)[0]
        sizes = [group[6 + 14 * i] or 256 for i in range(count)]
        print("icon sizes  " + ", ".join(map(str, sizes)))
        # Every image must be a PNG or a 32-bit DIB of the size the group says.
        images = dict(res.get(3, []))
        for i in range(count):
            n = sizes[i]
            image = images.get(struct.unpack_from("<H", group, 6 + 14 * i + 12)[0], b"")
            png = image[:8] == b"\x89PNG\r\n\x1a\n" and struct.unpack_from(">I", image, 16)[0] == n
            dib = image[:4] == b"\x28\0\0\0" and struct.unpack_from("<iiHH", image, 4) == (n, 2 * n, 1, 32)
            if not (png or dib):
                problems.append(f"icon image {n} px malformed")
    if 24 in res:
        manifest = res[24][0][1].decode("utf-8")
        checks = {
            "asInvoker": 'level="asInvoker"',
            "PerMonitorV2": ">PerMonitorV2<",
            "longPathAware": ">true</longPathAware>",
            "UTF-8 code page": ">UTF-8</activeCodePage>",
            "Common Controls v6": 'name="Microsoft.Windows.Common-Controls" version="6.0.0.0"',
            "Windows 10/11": "8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a",
        }
        print("manifest    " + ", ".join(k + ("" if v in manifest else " MISSING") for k, v in checks.items()))
        problems += [f"manifest lacks {k}" for k, v in checks.items() if v not in manifest]
    if 16 in res:
        blob = res[16][0][1]
        text = blob.decode("utf-16-le", errors="replace")
        fields = {}
        for key in ["FileDescription", "FileVersion", "ProductName", "ProductVersion", "OriginalFilename"]:
            m = re.search(key + "\0+([^\0]+)", text)
            fields[key] = m.group(1) if m else None
        print("version     " + "; ".join(f"{k}={v}" for k, v in fields.items()))
        # Structure: root length is the whole blob; VS_FIXEDFILEINFO sits after the 4-byte
        # aligned key "VS_VERSION_INFO" with its signature.
        if struct.unpack_from("<H", blob, 0)[0] != len(blob) or struct.unpack_from("<I", blob, 40)[0] != 0xFEEF04BD:
            problems.append("version resource malformed")
        if not fields["ProductName"] or not fields["FileVersion"]:
            problems.append("version resource incomplete")

    if problems:
        print("\nPROBLEMS:\n  " + "\n  ".join(problems))
        sys.exit(1)
    print("\nall checks passed (static inspection only; not run on Windows)")


if __name__ == "__main__":
    main(*sys.argv[1:])
