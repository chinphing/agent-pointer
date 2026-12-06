#!/usr/bin/env python3
"""Answer one question: does the WebView2 *loader* refuse the bundled 109 runtime?

Why this exists
---------------
The Windows 7 offline package ships a fixed WebView2 runtime (109.0.1518.78)
next to the client, and `tauri-runtime-wry` decides whether a runtime exists by
calling `GetAvailableCoreWebView2BrowserVersionString(NULL, ...)` through the
loader that `webview2-com-sys` links (`WebView2LoaderStatic.lib`, x64). When
that call fails, Tauri shows "Could not find the WebView2 Runtime" before any
of our code runs — which is exactly what a Windows 7 machine reports even
though the runtime files are all in place.

One hypothesis for that failure is a *loader* minimum-runtime gate: a loader
built against a newer SDK refusing to report a runtime older than the one it
was built for. That is testable two ways, and this script does both:

    inspect   static  — read the loader's own `kMinimumCompatibleVersion`
                        constant straight out of the COFF object in the static
                        library. Runs on any OS, no Windows needed.
    probe     runtime — load the loader DLL and actually call
                        `GetAvailableCoreWebView2BrowserVersionString` against
                        the bundled runtime folder, with and without
                        `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`, and compare the
                        loader shipped by the crate against the one from the
                        old SDK (1.0.1518.46). Windows only.

`inspect` is the cheap gate: it needs no runtime, no GUI, and it is exact. The
gate the loader enforces is `runtime >= kMinimumCompatibleVersion`; if that
constant is below the bundled 109 runtime, the loader cannot be the reason the
client reports a missing runtime, whatever the runtime probe says.

`--crate-loader` resolves the crate the build actually links: the vendored copy
under `vendor/webview2-com-sys` (see vendor/README.md) first, the cargo registry
only as a fallback for trees that predate the vendoring. A fresh CI runner has
nothing unpacked in the registry, so a registry-first lookup fails there.

Subcommands
-----------
    inspect     print the loader file version and minimum compatible version,
                and whether the given runtime version clears that gate
    probe       (Windows) call GetAvailableCoreWebView2BrowserVersionString
                against the bundled folder for each loader
    self-test   exercise the parsers and the verdict logic on throwaway
                fixtures, so this script can be verified on any platform

Usage
-----
    python3 scripts/diag-webview2-loader.py self-test
    python3 scripts/diag-webview2-loader.py inspect --crate-loader --old-sdk 1.0.1518.46
    python scripts/diag-webview2-loader.py probe \
        --runtime-folder src-tauri/webview2-fixed \
        --crate-loader --old-sdk 1.0.1518.46 --expect-version 109.0.1518.78
"""

from __future__ import annotations

import argparse
import ctypes
import glob
import hashlib
import io
import os
import re
import struct
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

# The runtime the Win7 offline package bundles, and therefore the version the
# loader has to be able to report.
DEFAULT_RUNTIME_VERSION = "109.0.1518.78"
# SDK release that predates the loader's minimum-version gate, used as the
# "old loader" control in the probe. Its loader is also what we would vendor if
# the gate turned out to reject 109.
DEFAULT_OLD_SDK = "1.0.1518.46"
OLD_SDK_URL = "https://www.nuget.org/api/v2/package/Microsoft.Web.WebView2/{version}"
# Where the patched copy of the crate lives. `[patch.crates-io]` in the root
# Cargo.toml redirects the build here, so this is the loader that ships.
VENDOR_SYS = os.path.join("vendor", "webview2-com-sys")
SYMBOL = "kMinimumCompatibleVersion"
EXPORT = "GetAvailableCoreWebView2BrowserVersionString"
VS_FIXEDFILEINFO = b"\xbd\x04\xef\xfe"  # dwSignature 0xFEEF04BD, little endian


def repo_root() -> str:
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def parse_version(text: str) -> tuple[int, int, int, int]:
    parts = [int(part) for part in re.findall(r"\d+", text)][:4]
    if len(parts) != 4:
        raise ValueError(f"not a four-part version: {text!r}")
    return tuple(parts)  # type: ignore[return-value]


def format_version(parts) -> str:
    return ".".join(str(part) for part in parts)


# ---------------------------------------------------------------------------
# MS COFF archive (.lib) -> object members
# ---------------------------------------------------------------------------

def archive_members(data: bytes):
    """Yield (name, body) for every member of an MS COFF archive."""
    if data[:8] != b"!<arch>\n":
        raise ValueError("not an archive: missing '!<arch>' magic")
    offset = 8
    long_names = b""
    while offset + 60 <= len(data):
        header = data[offset:offset + 60]
        if header[58:60] != b"`\n":
            break
        name = header[:16].decode("latin-1").rstrip()
        size_text = header[48:58].decode("latin-1").strip()
        size = int(size_text) if size_text else 0
        body = data[offset + 60:offset + 60 + size]
        if name == "//":
            long_names = body
        elif name.startswith("/") and name[1:].isdigit():
            start = int(name[1:])
            # Microsoft terminates long names with NUL, GNU-style tables with
            # '\n'; accept either so the parser works on both archives.
            ends = [i for i in (long_names.find(b"\x00", start), long_names.find(b"\n", start)) if i >= 0]
            end = min(ends) if ends else len(long_names)
            yield long_names[start:end].decode("latin-1"), body
        elif name not in ("/", "/<ECSYMBOLS>/", "//"):
            yield name.rstrip("/"), body
        offset += 60 + size + (size % 2)


def coff_sections(obj: bytes):
    """Return [(name, rawsize, rawdata)] for a COFF object."""
    if len(obj) < 20:
        raise ValueError("truncated COFF header")
    _, nsections, _, _, _, optsize, _ = struct.unpack_from("<HHIIIHH", obj, 0)
    base = 20 + optsize
    sections = []
    for index in range(nsections):
        header = obj[base + index * 40: base + (index + 1) * 40]
        if len(header) < 40:
            raise ValueError("truncated COFF section header")
        name = header[:8].rstrip(b"\x00").decode("latin-1")
        _, _, rawsize, rawptr = struct.unpack_from("<IIII", header, 8)
        sections.append((name, rawsize, obj[rawptr:rawptr + rawsize]))
    return sections


def coff_symbols(obj: bytes):
    """Yield (name, value, section_number, storage_class) for a COFF object."""
    _, nsections, _, symptr, nsyms, optsize, _ = struct.unpack_from("<HHIIIHH", obj, 0)
    if not symptr or not nsyms:
        return
    strings = symptr + nsyms * 18
    string_size = struct.unpack_from("<I", obj, strings)[0] if strings + 4 <= len(obj) else 4
    table = obj[strings:strings + string_size]
    index = 0
    while index < nsyms:
        record = obj[symptr + index * 18: symptr + (index + 1) * 18]
        if len(record) < 18:
            return
        raw_name = record[:8]
        if raw_name[:4] == b"\x00\x00\x00\x00":
            start = struct.unpack_from("<I", raw_name, 4)[0]
            end = table.find(b"\x00", start)
            name = table[start:end if end >= 0 else len(table)].decode("latin-1")
        else:
            name = raw_name.rstrip(b"\x00").decode("latin-1")
        value, section, _, storage_class, naux = struct.unpack_from("<IhHBB", record, 8)
        yield name, value, section, storage_class
        index += 1 + naux


def min_compatible_version(lib_path: str):
    """Read kMinimumCompatibleVersion out of the loader's static library.

    Returns None when the loader predates the constant (no gate at all).
    """
    with open(lib_path, "rb") as handle:
        data = handle.read()
    for _, body in archive_members(data):
        try:
            sections = coff_sections(body)
        except ValueError:
            continue
        for name, value, section, _ in coff_symbols(body):
            if SYMBOL not in name or section <= 0 or section > len(sections):
                continue
            _, rawsize, raw = sections[section - 1]
            if value + 16 > rawsize or value + 16 > len(raw):
                raise ValueError(
                    f"{os.path.basename(lib_path)}: {SYMBOL} at {value:#x} overruns its section"
                )
            parts = struct.unpack_from("<4I", raw, value)
            if not all(0 <= part <= 0xFFFF for part in parts) or parts[0] == 0:
                raise ValueError(
                    f"{os.path.basename(lib_path)}: {SYMBOL} does not look like a version: {parts}"
                )
            return parts
    return None


# ---------------------------------------------------------------------------
# PE image -> file version (VS_FIXEDFILEINFO)
# ---------------------------------------------------------------------------

def pe_file_version(path: str):
    with open(path, "rb") as handle:
        data = handle.read()
    offset = data.find(VS_FIXEDFILEINFO)
    if offset < 0:
        return None
    _, _, ms, ls = struct.unpack_from("<4I", data, offset)
    return (ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF)


def sha256(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


# ---------------------------------------------------------------------------
# locating the loaders
# ---------------------------------------------------------------------------

def locked_crate_version(root: str) -> str:
    path = os.path.join(root, "Cargo.lock")
    with open(path, "r", encoding="utf-8") as handle:
        text = handle.read()
    match = re.search(r'name = "webview2-com-sys"\nversion = "([^"]+)"', text)
    if not match:
        raise SystemExit("Cargo.lock has no webview2-com-sys entry")
    return match.group(1)


def _manifest_version(crate_dir: str) -> str | None:
    """The `version` field of a crate's own Cargo.toml, or None if unreadable."""
    manifest = os.path.join(crate_dir, "Cargo.toml")
    if not os.path.isfile(manifest):
        return None
    with open(manifest, "r", encoding="utf-8") as handle:
        text = handle.read()
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
    return match.group(1) if match else None


def crate_loader_paths(root: str, arch: str = "x64"):
    """(label, static lib, loader dll) for the loader the build actually links.

    `webview2-com-sys` is vendored under `vendor/webview2-com-sys` and patched
    through `[patch.crates-io]`, so that copy — not the crates.io one — is what
    ends up in the binary. The vendor directory is therefore searched first. A
    fresh CI runner has no unpacked copy in the registry at all, which is why
    the registry is only a fallback here (for trees that predate the vendoring)
    and never the primary answer.
    """
    locked = locked_crate_version(root)
    vendor_crate = os.path.join(root, VENDOR_SYS)
    vendor_dir = os.path.join(vendor_crate, arch)
    cargo_home = os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo")
    pattern = os.path.join(
        cargo_home, "registry", "src", "*", f"webview2-com-sys-{locked}", arch
    )
    searched = [vendor_dir, pattern]
    for candidate in [vendor_dir, *sorted(glob.glob(pattern))]:
        static_lib = os.path.join(candidate, "WebView2LoaderStatic.lib")
        loader_dll = os.path.join(candidate, "WebView2Loader.dll")
        if not os.path.isfile(static_lib):
            continue
        if candidate == vendor_dir:
            version = _manifest_version(vendor_crate) or locked
            if version != locked:
                print(
                    f"warning: {VENDOR_SYS} carries {version} but Cargo.lock pins "
                    f"{locked}; the vendored copy is what gets linked"
                )
            return f"webview2-com-sys {version} (vendored, linked today)", static_lib, \
                loader_dll if os.path.isfile(loader_dll) else None
        return f"webview2-com-sys {locked} (registry)", static_lib, \
            loader_dll if os.path.isfile(loader_dll) else None
    raise SystemExit(
        f"no WebView2LoaderStatic.lib for webview2-com-sys {locked} under "
        + " or ".join(searched)
        + f"; the crate is vendored, so {VENDOR_SYS} must be present"
    )


def _download(url: str) -> bytes:
    """Download a URL, falling back to curl when the stdlib TLS stack fails.

    macOS's system Python links LibreSSL and fails the handshake with some
    CDNs; `curl` is present on both the macOS dev machines and the Windows
    runners, so use it as the fallback instead of dropping the control loader.
    """
    try:
        with urllib.request.urlopen(url, timeout=120) as response:
            return response.read()
    except Exception as error:  # noqa: BLE001 - any transport failure falls back
        print(f"urllib failed ({error}); retrying with curl")

    with tempfile.TemporaryDirectory() as workspace:
        target = os.path.join(workspace, "download.zip")
        result = subprocess.run(
            ["curl", "-sSL", "--fail", "--retry", "3", "-o", target, url],
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise SystemExit(f"could not download {url}: {result.stderr.strip()[:400]}")
        with open(target, "rb") as handle:
            return handle.read()


def fetch_old_sdk(version: str, arch: str, destination: str):
    """Download an old SDK from NuGet and return (static lib, loader dll)."""
    url = OLD_SDK_URL.format(version=version)
    print(f"downloading {url}")
    payload = _download(url)
    archive = zipfile.ZipFile(io.BytesIO(payload))
    wanted = {
        "lib": f"build/native/{arch}/WebView2LoaderStatic.lib",
        "dll": f"build/native/{arch}/WebView2Loader.dll",
    }
    paths = {}
    for key, member in wanted.items():
        target = os.path.join(destination, os.path.basename(member))
        with open(target, "wb") as handle:
            handle.write(archive.read(member))
        paths[key] = target
    return paths["lib"], paths["dll"]


# ---------------------------------------------------------------------------
# inspect
# ---------------------------------------------------------------------------

def describe_loader(label: str, lib_path: str, dll_path: str | None, runtime: tuple) -> dict:
    result = {
        "label": label,
        "lib": lib_path,
        "lib_sha256": sha256(lib_path),
        "file_version": pe_file_version(dll_path) if dll_path else None,
        "min_version": min_compatible_version(lib_path),
        "clears": None,
    }
    if result["min_version"] is not None:
        result["clears"] = runtime >= result["min_version"]
    print(f"\n[{label}]")
    print(f"  static lib   {lib_path}")
    print(f"  sha256       {result['lib_sha256']}")
    if result["file_version"]:
        print(f"  loader ver   {format_version(result['file_version'])}")
    else:
        print("  loader ver   unknown (no VS_FIXEDFILEINFO in the DLL)")
    if result["min_version"] is None:
        print(f"  {SYMBOL}  absent — this loader has no minimum-runtime gate")
    else:
        print(f"  {SYMBOL}  {format_version(result['min_version'])}")
        verdict = "passes" if result["clears"] else "REJECTED"
        print(f"  runtime      {format_version(runtime)} {verdict} the gate")
    return result


def cmd_inspect(args) -> int:
    runtime = parse_version(args.runtime_version)
    with tempfile.TemporaryDirectory() as workspace:
        loaders = []
        if args.crate_loader:
            label, lib, dll = crate_loader_paths(repo_root())
            loaders.append((label, lib, dll))
        if args.old_sdk:
            lib, dll = fetch_old_sdk(args.old_sdk, args.arch, workspace)
            loaders.append((f"Microsoft.Web.WebView2 {args.old_sdk} (old SDK)", lib, dll))
        for path in args.lib:
            loaders.append((os.path.basename(path), path, None))
        if not loaders:
            print("nothing to inspect: pass --crate-loader, --old-sdk or --lib", file=sys.stderr)
            return 2

        results = [describe_loader(label, lib, dll, runtime) for label, lib, dll in loaders]

    print()
    gated = [r for r in results if r["min_version"] is not None]
    if not gated:
        print(
            "verdict: no loader in this set carries a minimum-runtime gate; "
            "the loader cannot be rejecting the runtime on version grounds"
        )
        return 0
    rejected = [r for r in gated if not r["clears"]]
    if rejected:
        for r in rejected:
            print(
                f"verdict: {r['label']} requires runtime >= "
                f"{format_version(r['min_version'])}, the package bundles "
                f"{format_version(runtime)} — the loader gate DOES reject it"
            )
        return 1
    highest = max(r["min_version"] for r in gated)
    print(
        f"verdict: every loader accepts runtime {format_version(runtime)} "
        f"(highest gate seen: {format_version(highest)}); the loader is not "
        "the reason the client reports a missing runtime"
    )
    return 0


# ---------------------------------------------------------------------------
# probe (Windows only)
# ---------------------------------------------------------------------------

def _probe_one(loader: str, folder: str | None, env: str | None):
    """Call GetAvailableCoreWebView2BrowserVersionString from one loader."""
    previous = os.environ.get("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER")
    if env is None:
        os.environ.pop("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", None)
    else:
        os.environ["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = env
    try:
        module = ctypes.WinDLL(loader)
        function = getattr(module, EXPORT)
        function.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_void_p)]
        function.restype = ctypes.c_long
        buffer = ctypes.c_void_p()
        hresult = function(folder, ctypes.byref(buffer))
        text = None
        if hresult >= 0 and buffer.value:
            text = ctypes.wstring_at(buffer.value)
            ctypes.windll.ole32.CoTaskMemFree(buffer)
        return hresult & 0xFFFFFFFF, text
    finally:
        if previous is None:
            os.environ.pop("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", None)
        else:
            os.environ["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = previous


def cmd_probe_one(args) -> int:
    """One probe, in its own process.

    The loader resolves its environment parameters through process-wide state
    (the environment variable, a cached version.dll handle, telemetry init), so
    every cell of the matrix gets a fresh process instead of trusting the loader
    to re-read everything on the second call.
    """
    try:
        hresult, text = _probe_one(
            args.loader,
            args.folder or None,
            args.env or None,
        )
    except Exception as error:  # noqa: BLE001 - load/export failures are data, not crashes
        print(f"load-failed\t{error}")
        return 3
    print(f"0x{hresult:08X}\t{text or ''}")
    return 0


def summarize(results: dict, expected: str) -> list[str]:
    """Turn a probe matrix into verdict lines.

    `results` maps a loader label to [(case, hr, version)] rows. The cases that
    matter are the ones that mirror what the client does: the folder it was told
    about, resolved either from the argument or from the environment variable
    Tauri sets before creating the runtime.
    """
    def resolved(label):
        return [
            text
            for name, _hr, text in results[label]
            if name.endswith("env=fixed") and text
        ]

    lines = []
    ok = [label for label in results if resolved(label)]
    if not ok:
        lines.append(
            "verdict: no loader reported a version for the bundled folder — "
            "this is not a loader-version-gate symptom; read the HRESULTs above "
            "(0x80070002 = folder/client DLL not found, 0x8007007E = missing module)"
        )
        return lines
    for label in ok:
        lines.append(f"verdict: {label} reports {', '.join(resolved(label))} for the bundled folder")
    if expected:
        for label in results:
            hits = resolved(label)
            if any(text.startswith(expected) for text in hits):
                lines.append(f"verdict: {label} resolves the bundled {expected} runtime — no gate")
            elif hits:
                lines.append(f"verdict: {label} reports {hits} instead of {expected}")
    return lines


def cmd_probe(args) -> int:
    if sys.platform != "win32":
        print(
            "probe needs Windows: it loads WebView2Loader.dll and calls "
            f"{EXPORT}. Run it on the Win7 build job (or the Windows VM).",
            file=sys.stderr,
        )
        return 2

    folder = os.path.abspath(args.runtime_folder) if args.runtime_folder else None
    if folder and not os.path.isdir(folder):
        print(f"no such runtime folder: {folder}", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory() as workspace:
        loaders = []
        if args.crate_loader:
            label, _, dll = crate_loader_paths(repo_root())
            if not dll:
                print("the crate ships no WebView2Loader.dll", file=sys.stderr)
                return 2
            loaders.append((label, dll))
        if args.old_sdk:
            _, dll = fetch_old_sdk(args.old_sdk, args.arch, workspace)
            loaders.append((f"Microsoft.Web.WebView2 {args.old_sdk} (old SDK)", dll))
        for path in args.loader:
            loaders.append((os.path.basename(path), os.path.abspath(path)))
        if not loaders:
            print("nothing to probe: pass --crate-loader, --old-sdk or --loader", file=sys.stderr)
            return 2

        print(f"runtime folder: {folder}")
        expected = args.expect_version
        results = {}
        for label, dll in loaders:
            version = pe_file_version(dll)
            print(f"\n[{label}]")
            print(f"  loader       {dll}")
            print(f"  sha256       {sha256(dll)}")
            print(f"  loader ver   {format_version(version) if version else 'unknown'}")
            rows = []
            for folder_arg, env_arg, name in (
                (folder, None, "folder=fixed     env=unset"),
                (folder, folder, "folder=fixed     env=fixed"),
                (None, None, "folder=null      env=unset"),
                (None, folder, "folder=null      env=fixed"),
            ):
                completed = subprocess.run(
                    [
                        sys.executable,
                        os.path.abspath(__file__),
                        "probe-one",
                        "--loader",
                        dll,
                        "--folder",
                        folder_arg or "",
                        "--env",
                        env_arg or "",
                    ],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
                line = (completed.stdout or "").strip()
                if completed.returncode != 0 or not line:
                    detail = line or (completed.stderr or "").strip()[:200]
                    print(f"  {name}  probe failed: {detail}")
                    rows.append((name, None, None))
                    continue
                hresult, _, text = line.partition("\t")
                print(f"  {name}  hr={hresult}  version={text or '-'}")
                rows.append((name, hresult, text or None))
            results[label] = rows

    print()
    for line in summarize(results, expected):
        print(line)
    return 0


# ---------------------------------------------------------------------------
# self-test
# ---------------------------------------------------------------------------

def _archive_entry(name: bytes, body: bytes) -> bytes:
    return (
        name.ljust(16)[:16]
        + b"0".ljust(12)
        + b"0".ljust(6)
        + b"0".ljust(6)
        + b"0".ljust(8)
        + str(len(body)).encode().ljust(10)
        + b"`\n"
        + body
        + (b"\n" if len(body) % 2 else b"")
    )


def _synthetic_object(rdata: bytes) -> bytes:
    """A minimal COFF object with one long-named symbol pointing into .rdata."""
    name = b"?kMinimumCompatibleVersion@test@@3QBIB"
    sections = [
        # (name, virtual size, virtual address, raw size, raw pointer)
        (b".text", 4, 0, 4, 100),
        (b".rdata", len(rdata), 0, len(rdata), 104),
    ]
    symbol_table = 100 + 4 + len(rdata)
    header = struct.pack("<HHIIIHH", 0x8664, 2, 0, symbol_table, 1, 0, 0)
    table = b"".join(
        struct.pack(
            "<8sIIIIIIHHI",
            sec[0],  # Name
            sec[1],  # VirtualSize
            sec[2],  # VirtualAddress
            sec[3],  # SizeOfRawData
            sec[4],  # PointerToRawData
            0,  # PointerToRelocations
            0,  # PointerToLinenumbers
            0,  # NumberOfRelocations
            0,  # NumberOfLinenumbers
            0x40000040,  # Characteristics: initialized data, readable
        )
        for sec in sections
    )
    body = header + table + b"\x90\x90\x90\x90" + rdata
    strings = 4 + len(name) + 1
    # 8-byte name (zeroes + string-table offset), value, section, type, class, aux
    symbol = struct.pack("<IIihHBB", 0, 4, 0, 2, 0x20, 3, 0)
    return body + symbol + struct.pack("<I", strings) + name + b"\x00"


def cmd_self_test() -> int:
    problems = []

    # version helpers
    if parse_version("109.0.1518.78") != (109, 0, 1518, 78):
        problems.append("parse_version did not parse 109.0.1518.78")
    if format_version((86, 0, 616, 0)) != "86.0.616.0":
        problems.append("format_version did not render 86.0.616.0")
    if not parse_version("109.0.1518.78") >= parse_version("86.0.616.0"):
        problems.append("109 should clear the 86.0.616.0 gate")
    if parse_version("86.0.616.0") >= parse_version("109.0.1518.78"):
        problems.append("86.0.616.0 should not clear a 109 gate")

    # archive + COFF parsing, and the gate extraction
    expected = (86, 0, 616, 0)
    rdata = struct.pack("<4I", *expected)
    obj = _synthetic_object(rdata)
    member = b"obj_edge_embedded_browser_client_win_WebView2LoaderLib_loader_impl.obj"
    archive = (
        b"!<arch>\n"
        + _archive_entry(b"/", b"")
        + _archive_entry(b"//", member + b"\x00")
        + _archive_entry(b"/0", obj)
    )
    with tempfile.TemporaryDirectory() as workspace:
        lib = os.path.join(workspace, "WebView2LoaderStatic.lib")
        with open(lib, "wb") as handle:
            handle.write(archive)
        found = min_compatible_version(lib)
        if found != expected:
            problems.append(f"min_compatible_version returned {found}, expected {expected}")

        # A library with no such symbol (the pre-gate loaders) must report None.
        bare = os.path.join(workspace, "bare.lib")
        with open(bare, "wb") as handle:
            handle.write(b"!<arch>\n" + _archive_entry(b"/", b""))
        if min_compatible_version(bare) is not None:
            problems.append("min_compatible_version invented a gate for an empty archive")

        # VS_FIXEDFILEINFO parsing
        image = os.path.join(workspace, "loader.dll")
        fixed = VS_FIXEDFILEINFO + struct.pack(
            "<6I", 0x00010000, (1 << 16) | 0, (3800 << 16) | 47, 0, 0, 0
        )
        with open(image, "wb") as handle:
            handle.write(b"MZ" + b"\x00" * 64 + fixed)
        if pe_file_version(image) != (1, 0, 3800, 47):
            problems.append(f"pe_file_version returned {pe_file_version(image)}")

    # Loader path resolution. `webview2-com-sys` is vendored, so the vendored
    # copy must win and a tree with nothing unpacked in the registry (a fresh CI
    # runner) must still resolve — that lookup used to be registry-only and
    # failed the gate step with "is not unpacked under ...; run `cargo fetch`".
    previous_cargo_home = os.environ.get("CARGO_HOME")
    with tempfile.TemporaryDirectory() as workspace:
        try:
            repo = os.path.join(workspace, "repo")
            vendor_arch = os.path.join(repo, VENDOR_SYS, "x64")
            os.makedirs(vendor_arch)
            with open(os.path.join(repo, "Cargo.lock"), "w", encoding="utf-8") as handle:
                handle.write('[[package]]\nname = "webview2-com-sys"\nversion = "0.39.1"\n')
            with open(
                os.path.join(repo, VENDOR_SYS, "Cargo.toml"), "w", encoding="utf-8"
            ) as handle:
                handle.write('[package]\nname = "webview2-com-sys"\nversion = "0.39.2"\n')
            vendor_lib = os.path.join(vendor_arch, "WebView2LoaderStatic.lib")
            with open(vendor_lib, "wb") as handle:
                handle.write(archive)
            # An empty CARGO_HOME stands in for a runner that never fetched the
            # crates.io copy.
            os.environ["CARGO_HOME"] = os.path.join(workspace, "cargo-home")

            # The fixture deliberately mismatches Cargo.lock so the warning
            # branch is exercised too; capture it instead of leaking it into the
            # self-test output.
            buffer = io.StringIO()
            previous_stdout = sys.stdout
            sys.stdout = buffer
            try:
                label, lib, dll = crate_loader_paths(repo)
            finally:
                sys.stdout = previous_stdout
            if os.path.abspath(lib) != os.path.abspath(vendor_lib):
                problems.append(f"crate_loader_paths resolved {lib}, expected the vendored lib")
            if "vendored" not in label or "0.39.2" not in label:
                problems.append(f"crate_loader_paths label is wrong: {label!r}")
            if dll is not None:
                problems.append("crate_loader_paths reported a DLL that is not there")
            if "Cargo.lock pins" not in buffer.getvalue():
                problems.append("crate_loader_paths did not warn about the version skew")

            # With the vendored static lib gone it must fail loudly rather than
            # silently reporting a loader that is not linked.
            os.remove(vendor_lib)
            try:
                crate_loader_paths(repo)
            except SystemExit as error:
                if VENDOR_SYS not in str(error):
                    problems.append(
                        f"crate_loader_paths error does not name the vendor path: {error}"
                    )
            else:
                problems.append("crate_loader_paths found a loader with no vendored copy")
        finally:
            if previous_cargo_home is None:
                os.environ.pop("CARGO_HOME", None)
            else:
                os.environ["CARGO_HOME"] = previous_cargo_home

    # verdict logic: a loader that resolves the folder is credited, one that
    # fails is not, and a total failure is not blamed on a version gate.
    gated = {
        "new": [
            ("folder=fixed     env=unset", "0x80070002", None),
            ("folder=fixed     env=fixed", "0x80070002", None),
        ],
        "old": [("folder=fixed     env=fixed", "0x00000000", "109.0.1518.78")],
    }
    lines = summarize(gated, "109.0.1518.78")
    if not any("old resolves the bundled 109.0.1518.78" in line for line in lines):
        problems.append("summarize did not credit the loader that resolved the runtime")
    if any("new resolves" in line for line in lines):
        problems.append("summarize credited a loader that returned no version")

    healthy = {"new": [("folder=fixed     env=fixed", "0x00000000", "109.0.1518.78")]}
    if not any("no gate" in line for line in summarize(healthy, "109.0.1518.78")):
        problems.append("summarize did not report the no-gate verdict")

    dead = {"new": [("folder=fixed     env=fixed", "0x80070002", None)]}
    if "not a loader-version-gate symptom" not in " ".join(summarize(dead, "109.0.1518.78")):
        problems.append("summarize did not diagnose a folder-not-found failure")

    if problems:
        for problem in problems:
            print(f"diag-webview2-loader: {problem}")
        print(f"diag-webview2-loader: self-test FAILED ({len(problems)} problem(s))")
        return 1
    print("diag-webview2-loader: self-test OK (archive/COFF/PE parsers, gate comparison)")
    return 0


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    subparsers = parser.add_subparsers(dest="command", required=True)

    inspect = subparsers.add_parser("inspect", help="read the loader's minimum-version gate")
    inspect.add_argument("--crate-loader", action="store_true", help="include the loader webview2-com-sys ships today")
    inspect.add_argument("--old-sdk", default=None, help="also inspect this Microsoft.Web.WebView2 release")
    inspect.add_argument("--lib", action="append", default=[], help="extra WebView2LoaderStatic.lib to inspect")
    inspect.add_argument("--arch", default="x64", choices=["x64", "x86", "arm64"])
    inspect.add_argument("--runtime-version", default=DEFAULT_RUNTIME_VERSION)
    inspect.set_defaults(func=cmd_inspect)

    probe = subparsers.add_parser("probe", help="call the loader against the bundled runtime (Windows)")
    probe.add_argument("--runtime-folder", default=os.path.join("src-tauri", "webview2-fixed"))
    probe.add_argument("--crate-loader", action="store_true")
    probe.add_argument("--old-sdk", default=None)
    probe.add_argument("--loader", action="append", default=[], help="extra WebView2Loader.dll to probe")
    probe.add_argument("--arch", default="x64", choices=["x64", "x86", "arm64"])
    probe.add_argument("--expect-version", default=DEFAULT_RUNTIME_VERSION)
    probe.set_defaults(func=cmd_probe)

    subparsers.add_parser("self-test", help="verify the parsers on throwaway fixtures").set_defaults(
        func=lambda _args: cmd_self_test()
    )

    # Internal: one probe cell, spawned by `probe` so each call gets a fresh
    # process (see cmd_probe_one).
    one = subparsers.add_parser("probe-one", help=argparse.SUPPRESS)
    one.add_argument("--loader", required=True)
    one.add_argument("--folder", default="")
    one.add_argument("--env", default="")
    one.set_defaults(func=cmd_probe_one)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
