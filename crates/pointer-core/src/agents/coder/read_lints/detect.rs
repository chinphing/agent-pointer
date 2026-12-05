//! Detect which built-in lint stacks apply to a workspace root.
//!
//! 所有判定都经 [`Environment`]：headless / desktop 档位下工作区在容器里，宿主
//! `std::fs` 看不到这些路径。环境由工具入口（`run_read_lints`）从 `SessionCtx`
//! 取出来显式传下来，这里**不查**线程绑定，也不按部署档位回落宿主。

use crate::env::Environment;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinStack {
    NodeEslint,
    NodeOxlint,
    PythonRuff,
    RustClippy,
    GoGolangci,
    JavaMaven,
    JavaGradle,
    /// C# / .NET — `dotnet build` on a root `.sln` or `.csproj`.
    Dotnet,
    /// PHP — `composer exec phpstan` when PHPStan is configured.
    PhpStan,
    /// Ruby — `bundle exec rubocop --format=json` when RuboCop is configured.
    Rubocop,
    /// Swift — `swift build` log parsing.
    SwiftPm,
    /// Dart / Flutter — `dart analyze --format=json`.
    DartAnalyze,
}

pub fn config_file_path(root: &Path) -> PathBuf {
    root.join(".pointer").join("lint.toml")
}

/// 环境感知的读取：headless/desktop 档位下工作区在沙箱里，宿主 `fs` 看不到。
pub(super) fn env_read_text(env: &dyn Environment, path: &Path) -> Option<String> {
    env.read_to_string(path).ok()
}

/// 环境感知的存在性判定。
pub(super) fn env_is_file(env: &dyn Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_file).unwrap_or(false)
}

/// 符号链接解析也走环境：容器里的路径在宿主上解析不出来。
fn env_canonicalize(env: &dyn Environment, path: &Path) -> PathBuf {
    env.canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn package_json_path(root: &Path) -> PathBuf {
    root.join("package.json")
}

fn read_package_json(env: &dyn Environment, root: &Path) -> Option<serde_json::Value> {
    let p = package_json_path(root);
    let s = env_read_text(env, &p)?;
    serde_json::from_str(&s).ok()
}

fn has_eslint_signal(env: &dyn Environment, root: &Path) -> bool {
    if env_is_file(env, &root.join("eslint.config.js"))
        || env_is_file(env, &root.join("eslint.config.mjs"))
        || env_is_file(env, &root.join("eslint.config.cjs"))
        || env_is_file(env, &root.join("eslint.config.ts"))
        || env_is_file(env, &root.join(".eslintrc.js"))
        || env_is_file(env, &root.join(".eslintrc.cjs"))
        || env_is_file(env, &root.join(".eslintrc.json"))
        || env_is_file(env, &root.join(".eslintrc.yaml"))
        || env_is_file(env, &root.join(".eslintrc.yml"))
    {
        return true;
    }
    let Some(pkg) = read_package_json(env, root) else {
        return false;
    };
    for key in ["devDependencies", "dependencies", "peerDependencies"] {
        if let Some(o) = pkg.get(key).and_then(|x| x.as_object()) {
            if o.contains_key("eslint") {
                return true;
            }
        }
    }
    false
}

pub fn detect_node_eslint(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &package_json_path(root)) && has_eslint_signal(env, root)
}

fn has_oxlint_signal(env: &dyn Environment, root: &Path) -> bool {
    if env_is_file(env, &root.join(".oxlintrc.json"))
        || env_is_file(env, &root.join(".oxlintrc.jsonc"))
        || env_is_file(env, &root.join("oxlint.config.json"))
        || env_is_file(env, &root.join("oxlint.config.jsonc"))
    {
        return true;
    }
    let Some(pkg) = read_package_json(env, root) else {
        return false;
    };
    for key in ["devDependencies", "dependencies", "peerDependencies"] {
        if let Some(o) = pkg.get(key).and_then(|x| x.as_object()) {
            if o.contains_key("oxlint") {
                return true;
            }
        }
    }
    false
}

pub fn detect_node_oxlint(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &package_json_path(root)) && has_oxlint_signal(env, root)
}

/// Nearest directory from `cwd` up to `workspace` with `pnpm-lock.yaml` or `yarn.lock`.
pub fn find_node_lock_root(env: &dyn Environment, cwd: &Path, workspace: &Path) -> PathBuf {
    let workspace = env_canonicalize(env, workspace);
    let mut cur = env_canonicalize(env, cwd);
    loop {
        if env_is_file(env, &cur.join("pnpm-lock.yaml")) || env_is_file(env, &cur.join("yarn.lock"))
        {
            return cur;
        }
        if cur == workspace {
            return workspace;
        }
        if !cur.pop() {
            return workspace;
        }
    }
}

fn find_node_tool_project_root(
    env: &dyn Environment,
    start: &Path,
    workspace: &Path,
    detect: fn(&dyn Environment, &Path) -> bool,
) -> Option<PathBuf> {
    let workspace = env_canonicalize(env, workspace);
    let mut cur = if env_is_file(env, start) {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    loop {
        let cur_canon = env_canonicalize(env, &cur);
        if !cur_canon.starts_with(&workspace) {
            return None;
        }
        if detect(env, &cur_canon) {
            return Some(cur_canon);
        }
        if cur_canon == workspace {
            return None;
        }
        if !cur.pop() {
            return None;
        }
    }
}

fn node_tool_project_roots_from_filters(
    env: &dyn Environment,
    workspace: &Path,
    filters: &[PathBuf],
    detect: fn(&dyn Environment, &Path) -> bool,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for f in filters {
        let Some(pkg) = find_node_tool_project_root(env, f, workspace, detect) else {
            continue;
        };
        if !out.iter().any(|p| p == &pkg) {
            out.push(pkg);
        }
    }
    out
}

/// Monorepos: when workspace root has no ESLint, infer package roots from `paths` filters.
pub fn eslint_project_roots_from_filters(
    env: &dyn Environment,
    workspace: &Path,
    filters: &[PathBuf],
) -> Vec<PathBuf> {
    node_tool_project_roots_from_filters(env, workspace, filters, detect_node_eslint)
}

/// Monorepos: infer Oxlint package roots from `paths` filters.
pub fn oxlint_project_roots_from_filters(
    env: &dyn Environment,
    workspace: &Path,
    filters: &[PathBuf],
) -> Vec<PathBuf> {
    node_tool_project_roots_from_filters(env, workspace, filters, detect_node_oxlint)
}

pub fn pyproject_has_ruff_section(env: &dyn Environment, root: &Path) -> bool {
    let p = root.join("pyproject.toml");
    let Some(s) = env_read_text(env, &p) else {
        return false;
    };
    s.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("[tool.ruff]") || t.starts_with("[tool.ruff.")
    })
}

pub fn detect_python_ruff(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("ruff.toml")) || pyproject_has_ruff_section(env, root)
}

pub fn detect_rust_clippy(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("Cargo.toml"))
}

pub fn detect_go(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("go.mod"))
}

/// Prefer Maven when `pom.xml` exists; otherwise Gradle when build scripts exist.
pub fn pick_java_stack(env: &dyn Environment, root: &Path) -> Option<BuiltinStack> {
    if env_is_file(env, &root.join("pom.xml")) {
        return Some(BuiltinStack::JavaMaven);
    }
    if env_is_file(env, &root.join("build.gradle"))
        || env_is_file(env, &root.join("build.gradle.kts"))
    {
        return Some(BuiltinStack::JavaGradle);
    }
    None
}

pub fn detect_java_maven(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("pom.xml"))
}

pub fn detect_java_gradle(env: &dyn Environment, root: &Path) -> bool {
    !env_is_file(env, &root.join("pom.xml"))
        && (env_is_file(env, &root.join("build.gradle"))
            || env_is_file(env, &root.join("build.gradle.kts")))
}

fn root_has_dotnet_marker(env: &dyn Environment, root: &Path) -> bool {
    let Ok(entries) = env.list_dir(root) else {
        return false;
    };
    entries
        .iter()
        .any(|e| e.name.ends_with(".sln") || e.name.ends_with(".csproj"))
}

pub fn detect_dotnet(env: &dyn Environment, root: &Path) -> bool {
    root_has_dotnet_marker(env, root)
}

pub fn detect_phpstan(env: &dyn Environment, root: &Path) -> bool {
    if !env_is_file(env, &root.join("composer.json")) {
        return false;
    }
    if env_is_file(env, &root.join("phpstan.neon"))
        || env_is_file(env, &root.join("phpstan.dist.neon"))
    {
        return true;
    }
    let Some(s) = env_read_text(env, &root.join("composer.json")) else {
        return false;
    };
    s.contains("phpstan/phpstan") || s.contains("\"phpstan\"") || s.contains("'phpstan'")
}

pub fn detect_rubocop(env: &dyn Environment, root: &Path) -> bool {
    if !env_is_file(env, &root.join("Gemfile")) {
        return false;
    }
    if env_is_file(env, &root.join(".rubocop.yml")) || env_is_file(env, &root.join(".rubocop_todo.yml"))
    {
        return true;
    }
    env_read_text(env, &root.join("Gemfile")).is_some_and(|s| s.contains("rubocop"))
}

pub fn detect_swift_pm(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("Package.swift"))
}

pub fn detect_dart_pub(env: &dyn Environment, root: &Path) -> bool {
    env_is_file(env, &root.join("pubspec.yaml"))
}

/// Default discovery order: lighter / faster tools before heavier compiles.
pub fn detect_builtin_stacks(env: &dyn Environment, root: &Path) -> Vec<BuiltinStack> {
    let mut v = Vec::new();
    if detect_node_eslint(env, root) {
        v.push(BuiltinStack::NodeEslint);
    }
    if detect_node_oxlint(env, root) {
        v.push(BuiltinStack::NodeOxlint);
    }
    if detect_python_ruff(env, root) {
        v.push(BuiltinStack::PythonRuff);
    }
    if detect_rust_clippy(env, root) {
        v.push(BuiltinStack::RustClippy);
    }
    if detect_go(env, root) {
        v.push(BuiltinStack::GoGolangci);
    }
    if let Some(j) = pick_java_stack(env, root) {
        v.push(j);
    }
    if detect_dotnet(env, root) {
        v.push(BuiltinStack::Dotnet);
    }
    if detect_phpstan(env, root) {
        v.push(BuiltinStack::PhpStan);
    }
    if detect_rubocop(env, root) {
        v.push(BuiltinStack::Rubocop);
    }
    if detect_swift_pm(env, root) {
        v.push(BuiltinStack::SwiftPm);
    }
    if detect_dart_pub(env, root) {
        v.push(BuiltinStack::DartAnalyze);
    }
    v
}

/// Map a file extension to the built-in stacks that can lint it.
///
/// Covers the top 20+ programming languages.  Extensions that map to an
/// empty slice represent languages without a built-in stack — when all
/// paths consist of such extensions the fallback in [`filter_stacks_by_paths`]
/// returns the full detected stack list.
fn stacks_for_extension(ext: &str) -> &'static [BuiltinStack] {
    // ── Languages with built-in lint stacks ──────────────────────────
    match ext {
        // Rust
        "rs" => &[BuiltinStack::RustClippy],

        // JavaScript / TypeScript / JSX / TSX / Vue / Svelte / Astro
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "vue" | "svelte" | "astro" => {
            &[BuiltinStack::NodeEslint, BuiltinStack::NodeOxlint]
        }

        // Python
        "py" | "pyi" => &[BuiltinStack::PythonRuff],

        // Go
        "go" => &[BuiltinStack::GoGolangci],

        // Java / Kotlin / Groovy (JVM)
        "java" => &[BuiltinStack::JavaMaven, BuiltinStack::JavaGradle],
        "kt" | "kts" | "groovy" => &[BuiltinStack::JavaGradle],

        // C# / .NET
        "cs" => &[BuiltinStack::Dotnet],

        // PHP
        "php" => &[BuiltinStack::PhpStan],

        // Ruby
        "rb" => &[BuiltinStack::Rubocop],

        // Swift
        "swift" => &[BuiltinStack::SwiftPm],

        // Dart
        "dart" => &[BuiltinStack::DartAnalyze],

        // ── Languages without a built-in stack ───────────────────────
        // (empty slice → filtered out; filter_stacks_by_paths fallback
        //  returns all stacks when everything is filtered)

        // C / C++
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" => &[],

        // Objective-C
        "m" | "mm" => &[],

        // Scala
        "scala" | "sc" => &[],

        // R
        "r" | "R" => &[],

        // Shell
        "sh" | "bash" | "zsh" => &[],

        // Lua
        "lua" => &[],

        // Perl
        "pl" | "pm" => &[],

        // Zig
        "zig" => &[],

        // Elixir
        "ex" | "exs" => &[],

        // Haskell
        "hs" => &[],

        // Clojure
        "clj" | "cljs" | "cljc" => &[],

        // Erlang
        "erl" => &[],

        // Julia
        "jl" => &[],

        // Nim
        "nim" => &[],

        // Terraform
        "tf" | "tfvars" => &[],

        // Solidity
        "sol" => &[],

        // SQL
        "sql" => &[],

        // Markdown / MDX
        "md" | "mdx" => &[],

        // YAML
        "yaml" | "yml" => &[],

        // TOML
        "toml" => &[],

        // JSON
        "json" => &[],

        // CSS / SCSS / SASS / Less
        "css" | "scss" | "sass" | "less" => &[],

        // HTML
        "html" | "htm" => &[],

        // GraphQL
        "graphql" | "gql" => &[],

        // Protobuf
        "proto" => &[],

        // Everything else (unknown extension)
        _ => &[],
    }
}

/// When `paths` is non-empty, keep only built-in stacks whose language
/// matches at least one path extension.  Falls back to the full list when
/// any path has no recognisable extension (e.g. a directory) or when
/// filtering would remove everything.
pub fn filter_stacks_by_paths(stacks: Vec<BuiltinStack>, paths: &[PathBuf]) -> Vec<BuiltinStack> {
    if paths.is_empty() {
        return stacks;
    }

    // Collect the union of all stacks that any path extension maps to.
    let mut relevant: Vec<BuiltinStack> = Vec::new();
    let mut has_non_extension_path = false;

    for p in paths {
        match p.extension().and_then(|e| e.to_str()) {
            Some(ext) => {
                for s in stacks_for_extension(ext) {
                    if !relevant.contains(s) {
                        relevant.push(*s);
                    }
                }
            }
            None => {
                // Directory or extensionless path — play it safe.
                has_non_extension_path = true;
            }
        }
    }

    if has_non_extension_path {
        return stacks;
    }

    let filtered: Vec<BuiltinStack> = stacks
        .iter()
        .filter(|s| relevant.contains(s))
        .copied()
        .collect();

    // If the filter removed everything but we started with something,
    // keep the original list — better to run extra linters than none.
    if filtered.is_empty() {
        stacks
    } else {
        filtered
    }
}
