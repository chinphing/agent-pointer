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

How it works
------------
The PE import table stores names as NUL-terminated strings in place, so a
shorter name followed by NUL padding is byte-length neutral and needs no RVA
fixups. Nothing in the program calls the original entry point, so the
substitute is never executed — it only has to resolve.

The script fails loudly if a name it is supposed to remove survives, so a
toolchain change cannot silently ship a binary that refuses to start.

`--check` is the same scan without the rewrite: it reports every import name
that should be gone and exits 1 if any is still there. CI runs it after
bundling, because `tauri build` relinks the executable whenever its config
changes — a bundling step that recompiles silently undoes the patch, and the
installer would then fail on Windows 7 at startup.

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


def patch(path: str) -> int:
    with open(path, "rb") as fh:
        data = fh.read()
    original_len = len(data)
    changed: list[str] = []

    for missing, replacement in REPLACEMENTS:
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

    for missing, _ in REPLACEMENTS:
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


def check(path: str) -> int:
    """Report Windows 8 imports that are still present. Never writes."""
    with open(path, "rb") as fh:
        data = fh.read()

    # Match the NUL-terminated form: the import table stores names that way, and
    # a bare substring match would flag unrelated longer names.
    residual = [missing for missing, _ in REPLACEMENTS if missing.encode() + b"\x00" in data]
    if residual:
        for missing in residual:
            print(f"patch-win7-imports: {missing} is still imported by {path}")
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
