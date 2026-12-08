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
- deb packaging: `scripts/build-server-deb.mjs` uses `POINTER_PACKAGE_VERSION` (falls back to `package.json`)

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

## The win7 / Chrome63 line

The compatibility line is a **separate release line**: its tags are shaped `v<version>-win7[-rc<NN>]`, they trigger `release-win7-chrome63.yml`, and the artifacts keep the `win7` marker. Version injection is the same mechanism as the `v*` line — only the `-win7` marker differs.

The `win7` marker sits **after the version and before `rc`**, and artifact names are composed in the same order as the tag:

| Role | Value |
|------|-------|
| Tag (pre-release) | `v0.1.3-win7-rc05` (rc number zero-padded the same way) |
| Tag (stable) | `v0.1.3-win7` |
| Client installers | `Pointer-<flavor>-0.1.3-win7-rc05-x64-setup.exe` / `…-x64-offline-setup.exe` |
| Server zip | `pointer-server-<flavor>-0.1.3-win7-rc05-<platform>.zip` |
| Server deb | `pointer-server-<flavor>-0.1.3-win7-rc05-<arch>.deb` |

The version string inside artifact names is the **tag minus its `v` prefix** (`v0.1.3-win7-rc05` → `0.1.3-win7-rc05`). That is not the same thing as the in-package version `POINTER_PACKAGE_VERSION` (`0.1.3-rc05`, **never containing `win7`**): the latter is written into the Tauri overlay's `version` and the deb `DEBIAN/control` `Version:`, so it has to stay valid semver — a `win7` in there would break it. `scripts/lib/win7-artifact-version.mjs` derives the two separately:

```js
win7ArtifactVersion('0.1.3-rc05') // → '0.1.3-win7-rc05'
win7ArtifactVersion('0.1.3')      // → '0.1.3-win7'
```

```bash
# pre-release on the compatibility line: v0.1.3-win7-rc05
./scripts/release-tag.sh --rc --win7

# stable tag on that line: v0.1.3-win7 (still published as a pre-release on GitHub)
./scripts/release-tag.sh --win7
```

`--win7` only changes the tag shape: rc counting, two-digit padding, the stable-tag collision check, and the "previous rc already points at HEAD" check all reuse the same implementation. The two lines count **independently** — an existing `v0.1.3-rc07` does not affect the next `v0.1.3-win7-rc05`. Counting also accepts the legacy shape `win7-v0.1.3-rc04`, so switching formats cannot collide.

### Why `release.yml` has to exclude these tags

Both lines **share the `v` prefix**, so `v0.1.3-win7-rc05` matches `release.yml`'s `v*.*.*`; without an exclusion a single push would publish the three-platform stable builds as well. Its tag filter therefore carries a negative rule:

```yaml
tags:
  - 'v*.*.*'
  - '!v*-win7*'   # must come after the positive rule, or it is ignored
```

Negation is **order-sensitive**: putting `!` before the rule it excludes does nothing. Conversely `release-win7-chrome63.yml` only matches `v*-win7*`, so a plain `v*` tag never triggers it.

How the version reaches the artifacts:

1. The first step of each build job in the two reusable workflows (`Resolve version from tag`) drops the `v` prefix and then removes the `-win7` marker from the middle of the version (`v0.1.3-win7-rc05` → `0.1.3-rc05`), and validates the result is still `X.Y.Z` or `X.Y.Z-rcNN`.
2. The result is written to `POINTER_PACKAGE_VERSION` (`$GITHUB_ENV`, shared by the later steps of the same job) — **which never contains `win7`**. `release-win7-chrome63.yml` no longer splits out a leading job and passes a `package_version` input: `workflow_call` does not share `env`, so such a job only buys one more parameter to maintain; each build job resolves once, in the same run and from the same tag, so the results are identical by construction.
3. The client appends a temp `version`-only overlay to `tauri bundle --config` (this line does not go through `scripts/tauri-build.mjs`: the Tauri CLI rejects the Tier 3 target, so it compiles with `cargo build` and packages with `npx tauri bundle`).
4. The server zip is named by `rename-release-assets.mjs` from `POINTER_PACKAGE_VERSION`.
5. The version segment in artifact names is derived by the two reusable workflows through `scripts/lib/win7-artifact-version.mjs` (`0.1.3-rc05` → `0.1.3-win7-rc05`), one shared implementation instead of the same concatenation in two shells; `win7` appears exactly once (between the version and `rc`), and both pipelines assert it.

A broken injection chain turns the build red instead of silently falling back to the baseline:

| Guard | Where |
|-------|-------|
| Version parsed back out of the installer name must equal `POINTER_PACKAGE_VERSION` | `Stage the release assets` in `win7-client-build.yml` |
| The zip and deb names must carry `POINTER_PACKAGE_VERSION` | `Stage the release assets` in `build-linux-server.yml` |
| The version segment in artifact names must equal the resolved `ARTIFACT_VERSION` | both `Stage the release assets` steps |
| Artifact names must not carry `win7` twice | both `Stage the release assets` steps |

Manual runs (`win7-client.yml` / `build-linux-server.yml` "Run workflow") are not tag-triggered, so `Resolve version from tag` takes the fallback branch and reads the manifest baseline (`0.1.3`); names are still composed in the new shape: `…-0.1.3-win7-…`.

**Debian ordering**: a pre-release deb is `0.1.3-rc05`, and dpkg treats that suffix as a revision — so it sorts *above* the stable `0.1.3`. Installing the stable build over an rc therefore needs `sudo dpkg -i --allow-downgrades`. Writing `0.1.3~rc05` would sort below, but artifact names mirror the git tag, so the `-rc05` spelling stays.
