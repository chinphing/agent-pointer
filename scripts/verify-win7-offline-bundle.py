#!/usr/bin/env python3
"""Check that the Windows 7 offline package really carries everything it needs.

Why this exists
---------------
The offline installer is the only package that works on a machine with no
network and no administrator rights, and it fails in a way that is easy to miss
during a build:

* Windows 7 has no UCRT. `pointer-app.exe` imports `api-ms-win-crt-*.dll`, and
  the bundled `msedgewebview2.exe` (plus the VC runtime DLLs it ships) imports
  the same set. Without `ucrtbase.dll` next to each of them the process dies
  before any of our code runs.
* `webview2-com` requests the WebView2 runtime version it was generated from
  (145.x). The bundled fixed runtime is 109.x, and WebView2 refuses to start
  when the installed runtime is older than the requested one — the app then
  reports "Could not find the webview runtime" even though the files are all
  there.
* `webview2-com-sys` links a static `WebView2LoaderStatic.lib` built from the
  SDK it shipped with (0.39.1 -> loader 1.0.3800.47). On Windows 7 that loader
  returns `ERROR_NOT_SUPPORTED` from
  `GetAvailableCoreWebView2BrowserVersionString`, which is the same "Could not
  find the WebView2 Runtime" failure, before the target-version override above
  is ever consulted. The vendored crate carries the loader from SDK 1.0.902.49
  instead, and its bytes are pinned here so a `cargo update`/re-vendor cannot
  silently bring the broken one back.

All of them are silent at build time: the bundle still succeeds and the
installer is still produced. So every one of them is asserted here instead, and
CI runs this script at the points where the artifacts exist.

Subcommands
-----------
    repo            wiring in this repository: bundler config, the vendored
                    crate, and the workflow that has to pass the override
    stage           the two staged UCRT directories, before bundling
    binary <exe>    the target WebView2 version baked into a built executable
                    (`--expect-version` for the offline build, `--forbid-version`
                    for the online build)
    installer <exe> the files inside a built NSIS installer (needs 7-Zip)
    self-test       exercise the checks above against throwaway fixtures, so the
                    script itself can be verified on any platform

`repo` and `self-test` need nothing but Python, and are what a developer runs
locally. `stage`, `binary` and `installer` only make sense with real build
output.

Usage
-----
    python3 scripts/verify-win7-offline-bundle.py repo
    python3 scripts/verify-win7-offline-bundle.py self-test
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile

# The app-local UCRT set: `ucrtbase.dll` plus the forwarder DLLs the Windows SDK
# ships in Redist/<version>/ucrt/DLLs/x64. These are the names the compiler emits
# in the import table, so a missing one is a hard startup failure.
REQUIRED_UCRT = [
    "ucrtbase.dll",
    "api-ms-win-crt-conio-l1-1-0.dll",
    "api-ms-win-crt-convert-l1-1-0.dll",
    "api-ms-win-crt-environment-l1-1-0.dll",
    "api-ms-win-crt-filesystem-l1-1-0.dll",
    "api-ms-win-crt-heap-l1-1-0.dll",
    "api-ms-win-crt-locale-l1-1-0.dll",
    "api-ms-win-crt-math-l1-1-0.dll",
    "api-ms-win-crt-multibyte-l1-1-0.dll",
    "api-ms-win-crt-private-l1-1-0.dll",
    "api-ms-win-crt-process-l1-1-0.dll",
    "api-ms-win-crt-runtime-l1-1-0.dll",
    "api-ms-win-crt-stdio-l1-1-0.dll",
    "api-ms-win-crt-string-l1-1-0.dll",
    "api-ms-win-crt-time-l1-1-0.dll",
    "api-ms-win-crt-utility-l1-1-0.dll",
]

# The two staged copies, and what each one has to be able to start:
#   webview2-fixed/  msedgewebview2.exe and the runtime's own DLLs
#   ucrt-x64/        pointer-app.exe, bundled to the install root
STAGE_DIRS = [
    ("src-tauri/webview2-fixed", True),
    ("src-tauri/ucrt-x64", False),
]

# The reusable workflow that holds the actual build + packaging steps. The
# `win7-client.yml` entry point is only a `workflow_call` shell now, so pointing
# here at it made `repo` fail with "could not locate the offline/online
# packaging steps" and killed the job before anything was packaged.
WORKFLOW = ".github/workflows/win7-client-build.yml"
WIN7_CONFIG = "src-tauri/tauri.win7-fixed.conf.json"
VENDOR_OPTIONS = "vendor/webview2-com/src/options.rs"
OVERRIDE_ENV = "POINTER_WEBVIEW2_TARGET_VERSION"

# The vendored `webview2-com-sys` copy, and the SDK its loader binaries come
# from. The rest of the crate is upstream 0.39.1 verbatim; only these six files
# (x64/x86 x static lib + import lib + DLL) are swapped.
VENDOR_SYS = "vendor/webview2-com-sys"
LOADER_SDK = "1.0.902.49"
PINNED_LOADER_SHA256 = {
    ("x64", "WebView2LoaderStatic.lib"): "aa5c26670f1b18d0fa2a56ac3f1ae30110c332a8bfbd555a7be3e548d1b0da3d",
    ("x64", "WebView2Loader.dll.lib"): "61fefc3ed0e0f899fc6f9ad8903f45a5d1b8f568deea655975bdbca967e8f71b",
    ("x64", "WebView2Loader.dll"): "fdf978ba706578b05967d7f0181f462147864a5aa74f36016a62cb3d3dbe6909",
    ("x86", "WebView2LoaderStatic.lib"): "328b573a4d342007078140eb7fa4fb3aeaba804e29dae1361c9733b115580ad2",
    ("x86", "WebView2Loader.dll.lib"): "34457e6ae9715ca7a3585c3198ba8979091b710810abf73837e733f872b5be51",
    ("x86", "WebView2Loader.dll"): "49c0650616eadfa63394558cd1d3ed9f64918d5ed38ab3ef32ad0249283df0ef",
}

# Strings that only the loaders from SDK 1.0.1054.31 and newer carry. Those are
# the ones that fail on Windows 7 / Server 2012 R2 with ERROR_NOT_SUPPORTED
# (MicrosoftEdge/WebView2Feedback#2025); the 1.0.902.49 loader does not contain
# them. Their presence in the vendored library, or in a built executable, means
# the loader swap was lost — a re-vendor, a `cargo update`, or a dropped
# `[patch.crates-io]` entry.
NEW_LOADER_MARKERS = (
    b"WebView2: Failed to find an installed",
    b"Failed to find the Web",
)

VS_FIXEDFILEINFO = b"\xbd\x04\xef\xfe"  # dwSignature 0xFEEF04BD, little endian


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def pe_file_version(path: str) -> tuple[int, int, int, int] | None:
    with open(path, "rb") as handle:
        data = handle.read()
    offset = data.find(VS_FIXEDFILEINFO)
    if offset < 0:
        return None
    _, _, ms, ls = struct.unpack_from("<4I", data, offset)
    return (ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF)


def repo_root() -> str:
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def fail(problems: list[str], title: str) -> int:
    for problem in problems:
        print(f"verify-win7-offline-bundle: {problem}")
    print(f"verify-win7-offline-bundle: {title} FAILED ({len(problems)} problem(s))")
    return 1


def read_text(path: str) -> str:
    with open(path, "r", encoding="utf-8") as handle:
        return handle.read()


# ---------------------------------------------------------------------------
# repo
# ---------------------------------------------------------------------------


def check_config(root: str, problems: list[str]) -> None:
    path = os.path.join(root, WIN7_CONFIG)
    if not os.path.isfile(path):
        problems.append(f"{WIN7_CONFIG} is missing")
        return
    try:
        config = json.loads(read_text(path))
    except ValueError as error:
        problems.append(f"{WIN7_CONFIG} is not valid JSON: {error}")
        return

    bundle = config.get("bundle") or {}
    install_mode = (bundle.get("windows") or {}).get("webviewInstallMode") or {}
    if install_mode.get("type") != "fixedRuntime":
        problems.append(
            f"{WIN7_CONFIG}: webviewInstallMode.type is "
            f"{install_mode.get('type')!r}, expected 'fixedRuntime'"
        )
    if install_mode.get("path") != "./webview2-fixed/":
        problems.append(
            f"{WIN7_CONFIG}: webviewInstallMode.path is "
            f"{install_mode.get('path')!r}, expected './webview2-fixed/'"
        )

    # `resources` has to lift the UCRT directory to the resource root: on
    # Windows that is the install directory, which is where the loader looks for
    # the DLLs `pointer-app.exe` imports. A nested target ("ucrt-x64/": "ucrt-x64/")
    # would leave them one directory away and change nothing.
    resources = bundle.get("resources")
    if not isinstance(resources, dict):
        problems.append(
            f"{WIN7_CONFIG}: bundle.resources must be a map so the UCRT files "
            f"can be placed in the install root, got {type(resources).__name__}"
        )
        return
    placed = [
        source
        for source, target in resources.items()
        if source.strip("./").startswith("ucrt-x64") and str(target).strip("./") == ""
    ]
    if not placed:
        problems.append(
            f"{WIN7_CONFIG}: no bundle.resources entry copies a 'ucrt-x64' "
            f"directory to the install root; got {resources!r}"
        )


def check_cargo(root: str, problems: list[str]) -> None:
    path = os.path.join(root, "Cargo.toml")
    if not os.path.isfile(path):
        problems.append("Cargo.toml is missing")
        return
    text = read_text(path)

    patch = re.search(r"^\[patch\.crates-io\](.*?)(?=^\[|\Z)", text, re.S | re.M)
    if not patch:
        problems.append("Cargo.toml has no [patch.crates-io] section")
    else:
        for crate in ("webview2-com", "webview2-com-sys"):
            if not re.search(
                rf'{crate}\s*=\s*\{{\s*path\s*=\s*"vendor/{crate}"\s*\}}', patch.group(1)
            ):
                problems.append(
                    f"Cargo.toml [patch.crates-io] does not point {crate} at "
                    f"vendor/{crate}"
                )

    workspace = re.search(r"^\[workspace\](.*?)(?=^\[|\Z)", text, re.S | re.M)
    if not workspace:
        problems.append("Cargo.toml has no [workspace] section")
    else:
        for crate in ("webview2-com", "webview2-com-sys"):
            if not re.search(
                rf'exclude\s*=\s*\[[^\]]*"vendor/{crate}"', workspace.group(1)
            ):
                problems.append(
                    f"Cargo.toml [workspace] does not exclude vendor/{crate}; a path "
                    "dependency inside the workspace directory becomes a member"
                )


def check_vendor(root: str, problems: list[str]) -> None:
    path = os.path.join(root, VENDOR_OPTIONS)
    if not os.path.isfile(path):
        problems.append(f"{VENDOR_OPTIONS} is missing (vendored crate deleted?)")
        return
    text = read_text(path)
    if f'option_env!("{OVERRIDE_ENV}")' not in text:
        problems.append(
            f"{VENDOR_OPTIONS} does not read {OVERRIDE_ENV}; the bundled 109 "
            "runtime would be rejected by the SDK's 145 target version"
        )
    if "target_compatible_browser_version: default_target_compatible_browser_version()" not in text:
        problems.append(
            f"{VENDOR_OPTIONS}: CoreWebView2EnvironmentOptions::default() does not "
            "use default_target_compatible_browser_version()"
        )


def check_loader(root: str, problems: list[str]) -> None:
    """Pin the vendored loader bytes and reject the post-1.0.902 feature strings."""
    for (arch, name), expected in PINNED_LOADER_SHA256.items():
        path = os.path.join(root, VENDOR_SYS, arch, name)
        if not os.path.isfile(path):
            problems.append(
                f"{VENDOR_SYS}/{arch}/{name} is missing; the loader from SDK "
                f"{LOADER_SDK} was not vendored"
            )
            continue
        actual = sha256_file(path)
        if actual != expected:
            problems.append(
                f"{VENDOR_SYS}/{arch}/{name} is not the SDK {LOADER_SDK} loader "
                f"(sha256 {actual}, expected {expected})"
            )
        if name.endswith(".dll"):
            continue
        with open(path, "rb") as handle:
            data = handle.read()
        for marker in NEW_LOADER_MARKERS:
            if marker in data:
                problems.append(
                    f"{VENDOR_SYS}/{arch}/{name} contains the newer-loader marker "
                    f"{marker!r}; that loader rejects the bundled 109 runtime on "
                    "Windows 7"
                )

    loader_dll = os.path.join(root, VENDOR_SYS, "x64", "WebView2Loader.dll")
    if os.path.isfile(loader_dll):
        version = pe_file_version(loader_dll)
        expected_version = tuple(int(part) for part in LOADER_SDK.split("."))
        if version != expected_version:
            problems.append(
                f"{VENDOR_SYS}/x64/WebView2Loader.dll reports version {version}, "
                f"expected {expected_version}"
            )


def check_workflow(root: str, problems: list[str]) -> None:
    path = os.path.join(root, WORKFLOW)
    if not os.path.isfile(path):
        problems.append(f"{WORKFLOW} is missing")
        return
    text = read_text(path)

    # The override must be scoped to the offline packaging step. Setting it at
    # job level (or leaving it around for the online build) would change the
    # online installer's behavior, which has to keep the SDK default.
    offline_step = text.find("name: Package offline NSIS installer")
    online_step = text.find("name: Package NSIS installer")
    if offline_step < 0 or online_step < 0 or online_step < offline_step:
        problems.append(
            f"{WORKFLOW}: could not locate the offline/online packaging steps"
        )
        return

    matches = list(re.finditer(rf"^\s*{OVERRIDE_ENV}:\s*(\S+)\s*$", text, re.M))
    if not matches:
        problems.append(f"{WORKFLOW} never sets {OVERRIDE_ENV}")
        return
    if len(matches) > 1:
        problems.append(
            f"{WORKFLOW} sets {OVERRIDE_ENV} {len(matches)} times; it must only "
            "apply to the offline build"
        )
        return
    offset = matches[0].start()
    if not offline_step < offset < online_step:
        problems.append(
            f"{WORKFLOW}: {OVERRIDE_ENV} is not inside the offline packaging step"
        )
    override = matches[0].group(1)

    # The override and the runtime that gets downloaded are two separate
    # literals. A version bump that touches only one of them produces a package
    # whose runtime is older than its own target version — the exact failure
    # this whole script exists to catch.
    cab = re.search(r"FixedVersionRuntime\.([0-9][0-9.]*)\.x64\.cab", text)
    if not cab:
        problems.append(
            f"{WORKFLOW}: could not find the FixedVersionRuntime cab URL to "
            "cross-check the target version"
        )
    elif cab.group(1) != override:
        problems.append(
            f"{WORKFLOW}: {OVERRIDE_ENV} is {override} but the bundled runtime is "
            f"{cab.group(1)}"
        )

    for staged, _ in STAGE_DIRS:
        if staged not in text:
            problems.append(
                f"{WORKFLOW} never stages the UCRT files into {staged}"
            )
    if "scripts/verify-win7-offline-bundle.py" not in text:
        problems.append(
            f"{WORKFLOW} does not run scripts/verify-win7-offline-bundle.py"
        )


def cmd_repo(root: str) -> int:
    problems: list[str] = []
    check_config(root, problems)
    check_cargo(root, problems)
    check_vendor(root, problems)
    check_loader(root, problems)
    check_workflow(root, problems)
    if problems:
        return fail(problems, "repo wiring")
    print(
        "verify-win7-offline-bundle: repo wiring OK "
        "(fixedRuntime + UCRT at install root, vendored webview2-com + webview2-com-sys "
        f"loader {LOADER_SDK}, workflow scoped to the offline build)"
    )
    return 0


# ---------------------------------------------------------------------------
# stage
# ---------------------------------------------------------------------------


def cmd_stage(root: str) -> int:
    problems: list[str] = []
    for relative, needs_runtime in STAGE_DIRS:
        directory = os.path.join(root, relative)
        if not os.path.isdir(directory):
            problems.append(f"{relative} is missing; the UCRT was never staged")
            continue
        present = {name.lower() for name in os.listdir(directory)}
        for name in REQUIRED_UCRT:
            if name.lower() not in present:
                problems.append(f"{relative} is missing {name}")
        if needs_runtime and "msedgewebview2.exe" not in present:
            problems.append(
                f"{relative} is missing msedgewebview2.exe; the fixed runtime "
                "download or extraction failed"
            )
    if problems:
        return fail(problems, "staged UCRT")
    print(
        "verify-win7-offline-bundle: staged UCRT OK "
        f"({len(REQUIRED_UCRT)} files in each of "
        f"{', '.join(relative for relative, _ in STAGE_DIRS)})"
    )
    return 0


# ---------------------------------------------------------------------------
# binary
# ---------------------------------------------------------------------------


def cmd_binary(path: str, expect: str | None, forbid: str | None) -> int:
    if not os.path.isfile(path):
        return fail([f"no such file: {path}"], "binary")
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:2] != b"MZ":
        return fail([f"{path} is not a PE image (no MZ header)"], "binary")

    problems: list[str] = []
    # `target_compatible_browser_version` is a Rust `String`, so the override is
    # stored as a plain UTF-8 literal in the image. The SDK default comes from a
    # `w!()` wide literal, so it is UTF-16 and cannot collide with this search.
    if expect:
        needle = expect.encode("ascii")
        offset = data.find(needle)
        if offset < 0:
            problems.append(
                f"{path} does not contain the target WebView2 version {expect}; "
                f"{OVERRIDE_ENV} was not in effect when webview2-com was compiled"
            )
        else:
            print(
                f"verify-win7-offline-bundle: {os.path.basename(path)} carries "
                f"target version {expect} at offset {offset:#x}"
            )
    if forbid:
        needle = forbid.encode("ascii")
        offset = data.find(needle)
        if offset >= 0:
            problems.append(
                f"{path} contains the offline target version {forbid} at offset "
                f"{offset:#x}; the online build inherited the offline override"
            )
    # The vendored loader is static, so its strings end up in the executable. A
    # marker here means the linked loader came from a newer SDK again — either
    # `[patch.crates-io]` was dropped or `vendor/` was re-synced from crates.io.
    # This is the only check that sees the loader actually linked into the app.
    for marker in NEW_LOADER_MARKERS:
        offset = data.find(marker)
        if offset >= 0:
            problems.append(
                f"{path} contains the newer-loader marker {marker!r} at offset "
                f"{offset:#x}; the SDK {LOADER_SDK} loader from {VENDOR_SYS} was "
                "not linked"
            )
    if problems:
        return fail(problems, "binary")
    if not expect and not forbid:
        return fail(["nothing to check: pass --expect-version or --forbid-version"], "binary")
    print(f"verify-win7-offline-bundle: {os.path.basename(path)} OK")
    return 0


# ---------------------------------------------------------------------------
# installer
# ---------------------------------------------------------------------------


def find_seven_zip() -> str | None:
    candidates = [
        os.environ.get("SEVEN_ZIP"),
        "7z",
        "7za",
        "7zz",
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
    ]
    for candidate in candidates:
        if not candidate:
            continue
        found = shutil.which(candidate) or (candidate if os.path.isfile(candidate) else None)
        if found:
            return found
    return None


def cmd_installer(path: str) -> int:
    if not os.path.isfile(path):
        return fail([f"no such file: {path}"], "installer")
    seven_zip = find_seven_zip()
    if not seven_zip:
        return fail(
            [
                "7-Zip was not found; set SEVEN_ZIP to the 7z executable. "
                "The installer cannot be inspected without it."
            ],
            "installer",
        )

    # `-ba` drops the header so every line is `<size> <date> <time> <attr> <crc> <name>`.
    result = subprocess.run(
        [seven_zip, "l", "-ba", path],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        return fail(
            [f"{seven_zip} could not list {path}: {(result.stderr or '').strip()[:500]}"],
            "installer",
        )

    entries = [line.replace("\\", "/").strip().lower() for line in result.stdout.splitlines()]
    entries = [entry for entry in entries if entry]

    def has_in(suffix: str, under: str) -> bool:
        return any(entry.endswith(suffix) and under in entry for entry in entries)

    def has_outside(suffix: str, under: str) -> bool:
        return any(entry.endswith(suffix) and under not in entry for entry in entries)

    problems: list[str] = []
    checks = [
        (
            "webview2-fixed/msedgewebview2.exe",
            has_in("webview2-fixed/msedgewebview2.exe", "webview2-fixed/"),
        ),
        (
            "webview2-fixed/api-ms-win-crt-runtime-l1-1-0.dll",
            has_in("webview2-fixed/api-ms-win-crt-runtime-l1-1-0.dll", "webview2-fixed/"),
        ),
        (
            "api-ms-win-crt-runtime-l1-1-0.dll next to pointer-app.exe",
            has_outside("api-ms-win-crt-runtime-l1-1-0.dll", "webview2-fixed/"),
        ),
        (
            "ucrtbase.dll next to pointer-app.exe",
            has_outside("ucrtbase.dll", "webview2-fixed/"),
        ),
    ]
    for label, ok in checks:
        if not ok:
            problems.append(f"{path} does not contain {label}")
    if problems:
        return fail(problems, "installer")
    print(
        f"verify-win7-offline-bundle: {os.path.basename(path)} carries the fixed "
        f"runtime and both UCRT copies ({len(entries)} archive entries)"
    )
    return 0


# ---------------------------------------------------------------------------
# self-test
# ---------------------------------------------------------------------------


def write_ucrt(directory: str, skip: str | None = None) -> None:
    os.makedirs(directory, exist_ok=True)
    for name in REQUIRED_UCRT:
        if name == skip:
            continue
        with open(os.path.join(directory, name), "wb") as handle:
            handle.write(b"MZ")


def run_self(
    args: list[str], expect_code: int, label: str, expect_text: str | None = None
) -> list[str]:
    result = subprocess.run(
        [sys.executable, os.path.abspath(__file__), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != expect_code:
        return [
            f"self-test: {label} exited {result.returncode}, expected {expect_code}\n"
            f"  stdout: {result.stdout.strip()[:400]}\n"
            f"  stderr: {result.stderr.strip()[:400]}"
        ]
    output = result.stdout + result.stderr
    if expect_text and expect_text not in output:
        return [
            f"self-test: {label} did not report {expect_text!r}\n"
            f"  output: {output.strip()[:400]}"
        ]
    return []


def cmd_self_test() -> int:
    problems: list[str] = []
    with tempfile.TemporaryDirectory() as workspace:
        fixed = os.path.join(workspace, "src-tauri", "webview2-fixed")
        ucrt = os.path.join(workspace, "src-tauri", "ucrt-x64")
        write_ucrt(fixed)
        with open(os.path.join(fixed, "msedgewebview2.exe"), "wb") as handle:
            handle.write(b"MZ")
        write_ucrt(ucrt)

        problems += run_self(["--repo-root", workspace, "stage"], 0, "stage/complete")
        os.remove(os.path.join(ucrt, "api-ms-win-crt-runtime-l1-1-0.dll"))
        problems += run_self(["--repo-root", workspace, "stage"], 1, "stage/missing-dll")
        write_ucrt(ucrt)
        os.remove(os.path.join(fixed, "msedgewebview2.exe"))
        problems += run_self(["--repo-root", workspace, "stage"], 1, "stage/no-runtime")
        with open(os.path.join(fixed, "msedgewebview2.exe"), "wb") as handle:
            handle.write(b"MZ")

        offline = os.path.join(workspace, "offline.exe")
        with open(offline, "wb") as handle:
            handle.write(b"MZ" + b"\x00" * 32 + b"109.0.1518.78" + b"\x00")
        problems += run_self(
            ["binary", offline, "--expect-version", "109.0.1518.78"], 0, "binary/offline"
        )
        problems += run_self(
            ["binary", offline, "--forbid-version", "109.0.1518.78"], 1, "binary/leak"
        )
        online = os.path.join(workspace, "online.exe")
        with open(online, "wb") as handle:
            handle.write(b"MZ" + b"\x00" * 32)
        problems += run_self(
            ["binary", online, "--forbid-version", "109.0.1518.78"], 0, "binary/online"
        )
        problems += run_self(
            ["binary", online, "--expect-version", "109.0.1518.78"], 1, "binary/no-override"
        )
        problems += run_self(["binary", os.path.join(workspace, "nope.exe")], 1, "binary/missing")

        # A loader from SDK 1.0.1054+ leaves this marker in the image; the
        # vendored 1.0.902.49 one does not. The binary check has to see it.
        stale = os.path.join(workspace, "stale-loader.exe")
        with open(stale, "wb") as handle:
            handle.write(b"MZ" + b"\x00" * 16 + NEW_LOADER_MARKERS[0] + b"\x00")
        problems += run_self(
            ["binary", stale, "--forbid-version", "109.0.1518.78"],
            1,
            "binary/new-loader",
            expect_text="newer-loader marker",
        )

        # `repo` against a synthetic tree that carries the real vendored loader,
        # so the SHA256 pins and the marker scan are exercised, not just the
        # wiring regexes.
        repo = os.path.join(workspace, "repo")
        copied = True
        for arch in ("x64", "x86"):
            destination = os.path.join(repo, VENDOR_SYS, arch)
            os.makedirs(destination, exist_ok=True)
            for name in (
                "WebView2LoaderStatic.lib",
                "WebView2Loader.dll.lib",
                "WebView2Loader.dll",
            ):
                source = os.path.join(repo_root(), VENDOR_SYS, arch, name)
                if not os.path.isfile(source):
                    problems.append(
                        f"self-test: cannot exercise the loader pins, {source} is missing"
                    )
                    copied = False
                    continue
                shutil.copyfile(source, os.path.join(destination, name))

        def write_fixture(relative: str, text: str) -> None:
            path = os.path.join(repo, relative)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)

        write_fixture(
            "Cargo.toml",
            '[workspace]\nexclude = ["vendor/webview2-com", "vendor/webview2-com-sys"]\n'
            "\n[patch.crates-io]\n"
            'webview2-com = { path = "vendor/webview2-com" }\n'
            'webview2-com-sys = { path = "vendor/webview2-com-sys" }\n',
        )
        write_fixture(
            WIN7_CONFIG,
            json.dumps(
                {
                    "bundle": {
                        "windows": {
                            "webviewInstallMode": {
                                "type": "fixedRuntime",
                                "path": "./webview2-fixed/",
                            }
                        },
                        "resources": {"ucrt-x64/": ""},
                    }
                }
            ),
        )
        write_fixture(
            VENDOR_OPTIONS,
            'option_env!("POINTER_WEBVIEW2_TARGET_VERSION")\n'
            "target_compatible_browser_version: default_target_compatible_browser_version()\n",
        )
        write_fixture(
            WORKFLOW,
            "name: Package offline NSIS installer\n"
            "  POINTER_WEBVIEW2_TARGET_VERSION: 109.0.1518.78\n"
            "  url: Microsoft.WebView2.FixedVersionRuntime.109.0.1518.78.x64.cab\n"
            "  src-tauri/webview2-fixed\n"
            "  src-tauri/ucrt-x64\n"
            "  python scripts/verify-win7-offline-bundle.py stage\n"
            "name: Package NSIS installer\n",
        )

        if copied:
            problems += run_self(["--repo-root", repo, "repo"], 0, "repo/complete")
            static_lib = os.path.join(repo, VENDOR_SYS, "x64", "WebView2LoaderStatic.lib")
            with open(static_lib, "ab") as handle:
                handle.write(b"\x00")
            problems += run_self(
                ["--repo-root", repo, "repo"],
                1,
                "repo/loader-tampered",
                expect_text="is not the SDK 1.0.902.49 loader",
            )
            with open(static_lib, "ab") as handle:
                handle.write(NEW_LOADER_MARKERS[0])
            problems += run_self(
                ["--repo-root", repo, "repo"],
                1,
                "repo/new-loader",
                expect_text="newer-loader marker",
            )
            os.remove(os.path.join(repo, VENDOR_SYS, "x86", "WebView2Loader.dll"))
            problems += run_self(
                ["--repo-root", repo, "repo"],
                1,
                "repo/loader-missing",
                expect_text="is missing",
            )

        # A fake 7z keeps the listing parser testable off Windows.
        fake_listing = os.path.join(workspace, "listing.txt")
        installer = os.path.join(workspace, "setup.exe")
        with open(installer, "wb") as handle:
            handle.write(b"MZ")
        fake_7z = os.path.join(workspace, "7z")
        with open(fake_7z, "w", encoding="utf-8") as handle:
            handle.write('#!/bin/sh\ncat "' + fake_listing + '"\n')
        os.chmod(fake_7z, 0o755)

        def installer_entries(root_level_ucrt: bool) -> str:
            lines = [
                "    1234 2024-01-01 00:00:00 ....A 00000000 $INSTDIR\\pointer-app.exe",
                "    1234 2024-01-01 00:00:00 ....A 00000000 $INSTDIR\\webview2-fixed\\msedgewebview2.exe",
                "    1234 2024-01-01 00:00:00 ....A 00000000 $INSTDIR\\webview2-fixed\\api-ms-win-crt-runtime-l1-1-0.dll",
            ]
            if root_level_ucrt:
                lines.append(
                    "    1234 2024-01-01 00:00:00 ....A 00000000 $INSTDIR\\api-ms-win-crt-runtime-l1-1-0.dll"
                )
                lines.append(
                    "    1234 2024-01-01 00:00:00 ....A 00000000 $INSTDIR\\ucrtbase.dll"
                )
            return "\n".join(lines) + "\n"

        previous = os.environ.get("SEVEN_ZIP")
        os.environ["SEVEN_ZIP"] = fake_7z
        try:
            with open(fake_listing, "w", encoding="utf-8") as handle:
                handle.write(installer_entries(True))
            problems += run_self(["installer", installer], 0, "installer/complete")
            with open(fake_listing, "w", encoding="utf-8") as handle:
                handle.write(installer_entries(False))
            problems += run_self(["installer", installer], 1, "installer/no-root-ucrt")
        finally:
            if previous is None:
                os.environ.pop("SEVEN_ZIP", None)
            else:
                os.environ["SEVEN_ZIP"] = previous

    if problems:
        return fail(problems, "self-test")
    print(
        "verify-win7-offline-bundle: self-test OK "
        "(stage, binary, installer, repo/loader verdicts)"
    )
    return 0


# ---------------------------------------------------------------------------
# entry point
# ---------------------------------------------------------------------------


def main(argv: list[str]) -> int:
    args = argv[1:]
    root = repo_root()
    if "--repo-root" in args:
        index = args.index("--repo-root")
        try:
            root = os.path.abspath(args[index + 1])
        except IndexError:
            raise SystemExit("usage: --repo-root <dir>")
        del args[index:index + 2]

    command = args[0] if args else "repo"
    rest = args[1:]

    if command == "repo":
        return cmd_repo(root)
    if command == "stage":
        return cmd_stage(root)
    if command == "self-test":
        return cmd_self_test()
    if command == "binary":
        expect = forbid = None
        paths = []
        index = 0
        while index < len(rest):
            if rest[index] == "--expect-version" and index + 1 < len(rest):
                expect = rest[index + 1]
                index += 2
            elif rest[index] == "--forbid-version" and index + 1 < len(rest):
                forbid = rest[index + 1]
                index += 2
            else:
                paths.append(rest[index])
                index += 1
        if len(paths) != 1:
            raise SystemExit(
                "usage: binary <exe> --expect-version <v> | --forbid-version <v>"
            )
        return cmd_binary(paths[0], expect, forbid)
    if command == "installer":
        if len(rest) != 1:
            raise SystemExit("usage: installer <exe>")
        return cmd_installer(rest[0])

    raise SystemExit(
        f"usage: {os.path.basename(argv[0])} [repo|stage|self-test|"
        f"binary <exe>|installer <exe>] [--repo-root <dir>]"
    )


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
