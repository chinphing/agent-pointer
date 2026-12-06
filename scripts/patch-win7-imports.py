#!/usr/bin/env python3
"""Strip Windows 8+ entry points from the Windows 7 client build.

Why this is needed
------------------
`x86_64-win7-windows-msvc` gives us a std that only needs Windows 7 APIs, but
third-party crates still statically import a few Windows 8+ entry points. The
Windows loader resolves *every* static import before the process starts, so the
client aborts with "Entry Point Not Found" on Windows 7 even though the missing
functions are never called.

Why not fix it in source
------------------------
Defining the symbol locally does not help: MSVC import libraries group every
import of one DLL into a single member (`windows.0.53.0.lib(advapi32.dll)`), so
as soon as any advapi32 import is needed the whole member is linked and
`EventSetInformation` comes along. The only remaining options are forking the
`windows` crate or rewriting the import name, and the rewrite is far smaller.

Two shapes of the same problem
------------------------------
A missing *function* is rewritten inside a DLL that already exports a
substitute: `EventSetInformation` -> `EventRegister`, both in advapi32.

A missing *DLL* is rewritten in the import descriptor instead. Windows 8 moved
the COM task allocator and the free-threaded marshaler into `combase.dll`,
which Windows 7 does not have at all, while `ole32.dll` still exports all three
names on every version. Pointing the descriptor at `ole32.dll` therefore keeps
the same functions and resolves everywhere.

`api-ms-win-core-winrt-error-l1-1-0.dll` has no such substitute: Windows 7
exports `RoOriginateErrorW` nowhere. It is delay-loaded at link time instead
(`/DELAYLOAD:api-ms-win-core-winrt-error-l1-1-0.dll`), so the loader does not
need it before the process starts and only a real error path can reach it.

How it works
------------
The PE import table stores names as NUL-terminated strings in place, so a
shorter name followed by NUL padding is byte-length neutral and needs no RVA
fixups. Nothing in the program calls the original entry point, so the
substitute is never executed — it only has to resolve.

The script fails loudly if a name it is supposed to remove survives, so a
toolchain change cannot silently ship a binary that refuses to start.

`--check` is the same scan without the rewrite: function names are matched in
the raw bytes, DLL names are read from the PE import directory, because a byte
match cannot tell a static import from a delay-load descriptor and only the
static one is resolved at startup. It exits 1 if anything is still imported at
startup. CI runs it after bundling, so "the patch is in the package" is an
assertion rather than an assumption.

Usage
-----
    python3 scripts/patch-win7-imports.py <path-to-exe>
    python3 scripts/patch-win7-imports.py --check <path-to-exe>
"""

from __future__ import annotations

import os
import sys

# (missing on Windows 7, Windows 7 replacement exported by the same DLL)
#
# EventSetInformation is a Windows 8 ETW call. Nothing in the dependency tree
# calls it; it rides along on the advapi32 import member.
REPLACEMENTS: list[tuple[str, str]] = [
    ("EventSetInformation", "EventRegister"),
]

# (DLL Windows 7 does not have, DLL that exports the same functions)
#
# Windows 8 split the COM task allocator and the free-threaded marshaler out of
# ole32 into combase. The import descriptor names the DLL, so renaming it moves
# those three imports back to the library that has always exported them.
DLL_REPLACEMENTS: list[tuple[str, str]] = [
    ("combase.dll", "ole32.dll"),
]

# DLLs the loader must not need at startup. combase.dll is renamed above; the
# WinRT error DLL is delay-loaded by the build, because Windows 7 exports
# RoOriginateErrorW nowhere and there is nothing to rename it to.
FORBIDDEN_STATIC_DLLS: list[str] = [
    "combase.dll",
    "api-ms-win-core-winrt-error-l1-1-0.dll",
]

ALL_REPLACEMENTS: list[tuple[str, str]] = [*DLL_REPLACEMENTS, *REPLACEMENTS]


def patch(path: str) -> int:
    with open(path, "rb") as fh:
        data = fh.read()
    original_len = len(data)
    changed: list[str] = []

    for missing, replacement in ALL_REPLACEMENTS:
        needle = missing.encode() + b"\x00"
        if needle not in data:
            continue
        if len(replacement) >= len(missing):
            raise SystemExit(f"{replacement} is not shorter than {missing}")
        filler = b"\x00" * (len(needle) - len(replacement) - 1)
        data = data.replace(needle, replacement.encode() + b"\x00" + filler)
        changed.append(f"{missing} -> {replacement}")

    if len(data) != original_len:
        raise SystemExit("patch changed the file size, refusing to write")

    for missing, _ in ALL_REPLACEMENTS:
        if missing.encode() in data:
            raise SystemExit(f"{missing} survived the patch")

    if not changed:
        print("patch-win7-imports: nothing to patch (already clean)")
        return 0

    with open(path, "wb") as fh:
        fh.write(data)
    for entry in changed:
        print(f"patch-win7-imports: {entry}")
    return 0


def _u16(data: bytes, offset: int) -> int:
    return int.from_bytes(data[offset:offset + 2], "little")


def _u32(data: bytes, offset: int) -> int:
    return int.from_bytes(data[offset:offset + 4], "little")


def _rva_to_offset(rva: int, sections: list[tuple[int, int, int, int]]) -> int:
    for vaddr, span, rawptr, rawsize in sections:
        if vaddr <= rva < vaddr + span:
            delta = rva - vaddr
            if delta >= rawsize:
                raise SystemExit(f"patch-win7-imports: rva {rva:#x} has no file data")
            return rawptr + delta
    raise SystemExit(f"patch-win7-imports: rva {rva:#x} is outside every section")


def import_dlls(data: bytes) -> list[str]:
    """DLL names in the PE import directory. The delay-load table is separate."""
    if data[:2] != b"MZ":
        raise SystemExit("patch-win7-imports: not a PE image (no MZ header)")
    pe = _u32(data, 0x3C)
    if data[pe:pe + 4] != b"PE\x00\x00":
        raise SystemExit("patch-win7-imports: not a PE image (no PE signature)")

    nsections = _u16(data, pe + 6)
    optional_size = _u16(data, pe + 20)
    optional = pe + 24
    magic = _u16(data, optional)
    if magic == 0x20B:  # PE32+
        data_directory = optional + 112
    elif magic == 0x10B:  # PE32
        data_directory = optional + 96
    else:
        raise SystemExit(f"patch-win7-imports: unknown optional header magic {magic:#x}")

    import_rva = _u32(data, data_directory + 8)
    if import_rva == 0:
        return []

    sections = []
    table = optional + optional_size
    for index in range(nsections):
        entry = table + index * 40
        vaddr = _u32(data, entry + 12)
        vsize = _u32(data, entry + 8)
        rawsize = _u32(data, entry + 16)
        rawptr = _u32(data, entry + 20)
        sections.append((vaddr, max(vsize, rawsize), rawptr, rawsize))

    names = []
    descriptor = _rva_to_offset(import_rva, sections)
    while True:
        name_rva = _u32(data, descriptor + 12)
        if name_rva == 0:
            break
        start = _rva_to_offset(name_rva, sections)
        end = data.index(b"\x00", start)
        names.append(data[start:end].decode("ascii", "replace"))
        descriptor += 20
    return names


def check(path: str) -> int:
    """Report anything the Windows 7 loader would still need at startup."""
    with open(path, "rb") as fh:
        data = fh.read()

    # Function names: match the NUL-terminated form the import table uses, so a
    # bare substring match cannot flag a longer name.
    problems = [
        f"{missing} is still imported by {path}"
        for missing, _ in REPLACEMENTS
        if missing.encode() + b"\x00" in data
    ]

    # DLL names: read the import directory. A byte match cannot tell a static
    # import from a delay-load descriptor, and only the static one is resolved
    # before the process starts.
    imported = {name.lower() for name in import_dlls(data)}
    problems += [
        f"{dll} is still a static import of {path}"
        for dll in FORBIDDEN_STATIC_DLLS
        if dll.lower() in imported
    ]

    if problems:
        for problem in problems:
            print(f"patch-win7-imports: {problem}")
        return 1

    print(f"patch-win7-imports: clean, no Windows 8 imports in {path}")
    return 0


def main(argv: list[str]) -> int:
    check_only = "--check" in argv
    paths = [arg for arg in argv[1:] if arg != "--check"]
    if len(paths) != 1:
        raise SystemExit(f"usage: {argv[0]} [--check] <path-to-exe>")
    path = paths[0]
    if not os.path.isfile(path):
        raise SystemExit(f"patch-win7-imports: no such file: {path}")
    return check(path) if check_only else patch(path)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
