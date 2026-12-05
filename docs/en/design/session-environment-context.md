# File IO consolidation: one interface, one capability flag

English | [简体中文](../../zh-CN/design/session-environment-context.md)

> This file is the English version of §11 of the Chinese design doc *执行环境收口设计稿：ProcessCtx / SessionCtx*; the rest of that document is not translated yet.

## 11. File IO consolidation: one interface + one capability flag

**Decision**: all file IO goes through `Environment`. Callers never ask "is this the host". The one capability flag covers only what the interface cannot express, and it is whitelisted.

### 11.1 The capability flag

```rust
pub trait Environment {
    /// This environment's storage is the host filesystem itself (there is no second copy).
    /// Default false; only LocalEnv overrides it to true.
    /// Not inherited: a new implementation defaults to false.
    fn uses_host_filesystem(&self) -> bool { false }
}
```

`kind()` describes the tier (Local / Headless / Desktop); the flag describes where storage lives. `LocalEnv::for_user` is the Local tier but mounts only the user's two trees: same tier, different storage, so the two cannot share one check.

There are three production implementations: `LocalEnv` overrides to `true`; `EnvdBackedEnv` keeps the default `false` and serves both the Docker tier and the remote tier (`RemoteEnv` is `EnvdBackedEnv<RemoteControl>`).

### 11.2 Three calling rules

| # | Rule |
|---|---|
| R1 | All file IO goes through `env.*` (`read_file` / `write_file` / `create_dir_all` / `rename` / `remove_file` / `remove_dir_all` / `canonicalize` / `walk` / `metadata`…), never `std::fs`. A Local environment touches the host internally; callers do not notice |
| R2 | Do not branch on `uses_host_filesystem()` unless the call site is whitelisted (host git, the ripgrep fast path, LSP) |
| R3 | "No environment" must not exist. Every entry point resolves an environment, and a failed resolution is an error |

### 11.3 Getting an environment for background work

```rust
pub enum EnvUse { Turn, Background, Bootstrap }
pub fn user_env(user_id: &str, use_: EnvUse) -> Result<Arc<dyn Environment>>;
```

| Use | Local tier | Docker tier | Remote tier |
|---|---|---|---|
| `Turn` | `SessionEnv::open_local` | the session container | the remote session |
| `Background` | `SessionEnv::open_local` | **wait for the container**: reuse an existing one; error if none | reuse an existing remote |
| `Bootstrap` | `LocalEnv::for_user(layout)` | same | same (environment creation only) |

In the Docker tier, background work waits for the container (settled by the user) instead of falling back to the host view. Background work touches the user volume, so it belongs in that user's environment; when the volume is not on the host, the host view writes into nothing. The cost is that background sync may need the container to be up.

### 11.4 Materialising before the environment exists: explicit `Bootstrap`

In the environment creation flow, skills are materialised before the environment exists — the chicken-and-egg problem. The fix is an explicit `Bootstrap` use:

```
ensure_user_layout(uid, conv)
  → bootstrap = LocalEnv::for_user(layout.home, layout.data, workspace)   // uses_host_filesystem = true
  → materialize_all(&bootstrap)                                            // write through the interface
  → SessionEnv::try_new(real_env, scope)
```

`Bootstrap` has exactly three call sites, locked by a guard: `SessionEnv::open_local`, `settings_user_env`, and the user loop in `org_sync`.

### 11.5 Shape of the migration

```rust
// before
fn materialize_all_for_user(uid: &str) {
    let home = user_data_paths::user_home(uid)?;
    std::fs::create_dir_all(home.join(".pointer/skills/user"))?;
    std::fs::copy(src, dst)?;
}

// after
fn materialize_all(env: &dyn Environment) {
    let home = env.home_root();
    env.create_dir_all(&home.join(".pointer/skills/user"))?;
    env.copy_file(src, dst)?;
}
```

In the Local tier, `env.create_dir_all` is `std::fs::create_dir_all` underneath. Zero overhead, no branch, no second code path.

### 11.6 Guards

| Guard | Today | Target |
|---|---|---|
| 42 `UserVolume` rows in `HOST_ACCESS_EXEMPTIONS` | all exempt | delete rows step by step, target 0 |
| `uses_host_filesystem()` call sites | none | 3 whitelisted |
| `users/{key}` paths built outside `env/` | unchecked | forbidden; user-volume paths come only from `env.home_root()` / `data_root()` |

### 11.7 Why Hermes is the reference

Codex does not move computation into a container. Commands run in the user's environment, restricted only by a permission profile (`:read-only` / `:workspace` / `:danger-full-access`). It has no second storage, so it needs no such abstraction; the cost is that it cannot give each user an independent persistent data volume.

Hermes Agent has seven terminal backends, unified under `BaseEnvironment`, and one capability flag — `uses_host_filesystem` — separates "the host is the storage". File tools always go through `environment.execute()`; only a Local environment that declares the flag true takes the host fast path, and subclasses do not inherit it.

This project already has `Environment` (28 methods covering read, write, create, delete, rename, list, `walk`, `exec`), so no new abstraction is added. The work is the capability flag plus pulling the call sites in.

### 11.8 Steps

| Step | Work | Sites | Risk |
|---|---|---|---|
| 1 | Add the flag, three implementations, the guard | ~10 lines | none |
| 2 | `user_env()` entry point + `Bootstrap` whitelist | ~40 lines | none |
| 3 | Media write path (`media/store.rs`) | 35 | medium: the upload main path |
| 4 | Memory (`memory/store.rs`) | 9 | low, but failures are silent |
| 5 | Skills / plugins | 113 | medium: background threads |
| 6 | Workspace / the rest | 48 | high: touches git and file locks |
| 7 | Tighten the guard until `UserVolume` = 0 | — | — |
