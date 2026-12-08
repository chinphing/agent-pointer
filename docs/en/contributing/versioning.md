# Version management

English | [简体中文](../../zh-CN/contributing/versioning.md)

The application version has a single source of truth: the repository root **`VERSION`** file (currently e.g. `0.1.2`).

When having an AI / agent bump the version: change only `VERSION`, then **you must** run `npm run version:sync` (see `.cursor/rules/versioning.mdc`). Do not hand-edit version literals elsewhere.

## Bumping the version

1. Edit the root `VERSION` (only this one place)
2. Run the sync:

```bash
npm run version:sync
```

3. Confirm there is no drift:

```bash
npm run version:check
```

## Where it is synced to

| Target | Purpose |
|------|------|
| `package.json` / `package-lock.json` | npm / frontend package version |
| `src-tauri/tauri.conf.json` | Tauri installer and `getVersion()`; `build.rs` injects `POINTER_APP_VERSION` |
| `Cargo.toml` `[workspace.package].version` | The Rust crates inherit it via `version.workspace = true` |
| `src/lib/appVersion.ts` | Frontend fallback display (generated file, do not hand-edit) |

For other references use derived values instead of hard-coding literals again:

- Rust runtime: `pointer_core::client_env::app_version()` (prefers `POINTER_APP_VERSION`)
- Rust crates: `env!("CARGO_PKG_VERSION")`
- deb packaging: `scripts/build-server-deb.mjs` reads `package.json`

Example version numbers in design documents (e.g. auto-update use cases) may keep their historical digits; they need not be updated every time.

## Release flow

**The source manifests hold a fixed baseline; the artifact version follows the tag.**

| Role | Source | When it changes |
|------|--------|-----------------|
| Source baseline | `VERSION` (fanned out by `npm run version:sync`) | Only when the baseline is bumped, e.g. `0.1.3` |
| Release number | git tag | Every release, e.g. `v0.1.3-rc07` |
| Artifact version | CI overrides from the tag | Automatic |

**Do not hand-edit version numbers for a release.** Touch `VERSION` only when bumping the baseline, and do it through the script:

```bash
# pre-release: v0.1.3-rc07
./scripts/release-tag.sh --rc

# stable: v0.1.3
./scripts/release-tag.sh

# bump the baseline to 0.1.4 and cut v0.1.4-rc01
./scripts/release-tag.sh --bump patch --rc

# print the tag that would be created, change nothing
./scripts/release-tag.sh --rc --dry-run
```

The script only creates an annotated tag locally. It does **not** push. Once you are sure:

```bash
git push origin <tag>
```

The `Release` workflow builds from the tag only after that push.

### Where the artifact version comes from

The `Resolve version from tag` step in the `Release` workflow strips the leading `v` and writes it to `POINTER_PACKAGE_VERSION`:

- `scripts/tauri-build.mjs` appends a `--config` to `tauri build` that overrides `version` in `tauri.conf.json`
- `scripts/rename-release-assets.mjs` names the server zip / deb and the updater bundles
- `scripts/build-server-deb.mjs` writes the same value into `DEBIAN/control`, so `dpkg -s pointer-server` reports the version the file name shows

So the installer is `Pointer_0.1.3-rc07_aarch64.dmg` while `VERSION` stays `0.1.3`.

A pre-release `.deb` is `0.1.3-rc07`, which Debian sorts *above* `0.1.3` (the suffix is a revision, not a pre-release). Installing the final `0.1.3` over an rc therefore needs `sudo dpkg -i --allow-downgrades`. A `~` (`0.1.3~rc07`) would sort below, but the release names mirror the git tag.

`CARGO_PKG_VERSION` still carries the baseline version. It only feeds the User-Agent / MCP clientInfo / OTLP telemetry, none of which users see.

### What the script refuses

| Check | Fix |
|-------|-----|
| Dirty working tree | Commit or `git stash` first |
| `VERSION` disagrees with the manifests | Run `npm run version:sync` first |
| Local branch behind `origin` | `git pull` first |
| Stable mode: `v{base}` already exists | Run `--bump` first |
| rc mode: `v{base}` already exists | Baseline already released; `--bump` the baseline first |
| The previous rc tag already points at HEAD | No new commits; commit something first |

`--dry-run` only previews the tag name (no network, no writes). Anything that would block a real run is printed to stderr as `BLOCKED:`, and the exit code stays 0.

### Bump the baseline right after a stable release

After `v0.1.3` ships, the next pre-release needs a new baseline:

```bash
./scripts/release-tag.sh --bump patch --rc   # → v0.1.4-rc01
```

Otherwise `v0.1.3` already exists and rc mode is refused — one baseline cannot be both released and pre-released.

### How rc builds upgrade to stable

Semver gives `0.1.3-rc07 < 0.1.3`, so a pre-release user is upgraded to the stable build by the updater automatically. No manual step.
