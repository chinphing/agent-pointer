# vendor/

本目录存放**手工改过**的第三方 crate，由根 `Cargo.toml` 的 `[patch.crates-io]` 接上。
不改动上游代码就不要往这里放东西——能用 crates.io 原版的地方一律用原版。

## webview2-com 0.39.1

### 为什么要改

`CoreWebView2EnvironmentOptions::default()`（`src/options.rs`）把
`TargetCompatibleBrowserVersion` 设成生成 bindings 时的 SDK 版本：

| 位置 | 值 |
|---|---|
| `webview2-com 0.39.1` | `145.0.3800.47` |
| Win7 离线包自带的固定版运行时 | `109.0.1518.78` |

WebView2 的规则是「安装的运行时不能比这个值旧」。109 比 145 旧，这份运行时不会被采用，
客户端启动即失败，报的是「找不到 WebView2 运行时」——现场看到的就是运行时文件明明都在、
`WEBVIEW2_BROWSER_EXECUTABLE_FOLDER` 也设了，仍然报这个错：

```
Failed to setup app: error encountered during setup hook: main window build:
runtime error: Could not find the webview runtime, make sure it is installed
```

Windows 7 只能用 109（110 起不再支持 Win7），而这个 SDK 默认值又不能通过
`tauri.conf.json` 或 wry 的 API 改，所以只能改 crate 本身。

### 改了什么

`src/options.rs` 只动一处：`Default` 里取版本号改走
`default_target_compatible_browser_version()`：

```rust
match option_env!("POINTER_WEBVIEW2_TARGET_VERSION") {
    Some(version) if !version.trim().is_empty() => version.trim().to_string(),
    _ => /* 上游行为：SDK 常量 */,
}
```

- **不设该环境变量**：和上游完全一致，用 SDK 常量。在线包、日常开发构建都走这条。
- **设了**：用给定的版本，Win7 离线包编译时设成 `109.0.1518.78`。

`option_env!` 是编译期取值，cargo 会把它记进该 crate 的 dep-info，所以
「设了 → 不设」「不设 → 设」两个方向都会触发重编，同一份 target 目录里来回切不会串。

`src/options.rs` 里 `default_version` 这个测试改成跟解析结果比较（原来直接跟 SDK 常量比，
设了环境变量就会红）。

### 怎么升级

上游发了新版本（比如 `webview2-com 0.40`）时：

1. 从 `~/.cargo/registry/src/<registry>/webview2-com-<版本>/` 整个拷过来覆盖本目录，
   删掉 `.cargo-ok`、`.cargo_vcs_info.json`、`Cargo.lock`。
2. 在 `src/options.rs` 里重新套用上面那处改动（`Default` + `default_version` 测试）。
3. 改根 `Cargo.toml` 的 `[patch.crates-io]`（路径不变，版本号由 crate 自己的
   `Cargo.toml` 决定）与 `[workspace] exclude`（不用改）。
4. 本机能验的两步：`cargo metadata --offline` 确认 `Cargo.lock` 里 `webview2-com` 已无
   `source`/`checksum`；在 `vendor/webview2-com/` 下跑
   `cargo check --offline --target x86_64-pc-windows-msvc`，设与不设
   `POINTER_WEBVIEW2_TARGET_VERSION` 各一次，确认两个分支都能编过（这个 crate 只能在
   Windows 目标下编，host 上编不了）。最后按 Win7 流程验证离线包。

上游若自己支持了目标版本配置，优先删掉这个 vendor 副本。

### 相关

- 离线包打包流程：`.github/workflows/win7-client.yml`
- 校验脚本：`scripts/verify-win7-offline-bundle.py`（`binary` 子命令断言离线 exe 里
  确实带了 109、在线 exe 里确实没有）
- 部署文档：`docs/zh-CN/deploy/windows-7.md`
