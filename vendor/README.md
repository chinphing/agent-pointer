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

## webview2-com-sys 0.39.1

### 为什么要改

`webview2-com-sys` 把 `WebView2LoaderStatic.lib` 静态链进 `pointer-app.exe`，而这份 loader
是生成该 crate 时用的 SDK 自带的：

| 位置 | loader 文件版本 |
|---|---|
| `webview2-com-sys 0.39.1`（crates.io 原版） | `1.0.3800.47` |
| 本目录的副本 | `1.0.902.49` |

Win7 SP1 真机上用 PowerShell P/Invoke 直接调
`GetAvailableCoreWebView2BrowserVersionString`，对同一份 109.0.1518.78 固定运行时目录：

| loader 来源 | HRESULT | 版本串 |
|---|---|---|
| `webview2-com-sys 0.39.1` 自带（`1.0.3800.47`） | `0x80070032` ERROR_NOT_SUPPORTED | 空 |
| NuGet `Microsoft.Web.WebView2/1.0.1518.46` | `0x80070032` | 空 |
| **NuGet `Microsoft.Web.WebView2/1.0.902.49`** | **`0x00000000`** | **`109.0.1518.78`** |

运行时文件版本资源正常、UCRT 已装、`WEBVIEW2_BROWSER_EXECUTABLE_FOLDER` 也设了，所以问题在
loader 本身，不在路径或运行时。社区同类项目（dbx）记录了同一个坑：loader **1.0.1054.31 及更新
版本**在 Win7 / Server 2012 R2 上返回 `ERROR_NOT_SUPPORTED`
（MicrosoftEdge/WebView2Feedback#2025），他们固定用 SDK **1.0.902.49** 的静态 loader。

注意别被 `kMinimumCompatibleVersion` 误导：新旧 loader 里这个常量都是 `86.0.616.0`，
`scripts/diag-webview2-loader.py inspect` 对两者都读出同一个值——门槛不是原因。

### 改了什么

只替换 6 个二进制文件，其余与上游 0.39.1 逐字节一致：

- `x64/` 与 `x86/` 下的 `WebView2LoaderStatic.lib`、`WebView2Loader.dll.lib`、
  `WebView2Loader.dll`，全部取自 NuGet `Microsoft.Web.WebView2/1.0.902.49` 的
  `build/native/<arch>/`；
- `arm64/` 保持上游 0.39.1 的文件。Win7 没有 arm64，替换只会影响 Windows on ARM 构建，
  而我们没有验证过那条路径，所以不动。

静态链接只用 `WebView2LoaderStatic.lib`，另外两个文件是 `build.rs` 顺带拷贝的；同源替换是为了
三份文件版本一致，避免以后有人误用旧 DLL 去对照。

### 钉住 SHA256 与特征串

`scripts/verify-win7-offline-bundle.py` 的 `repo` 子命令用 `PINNED_LOADER_SHA256` 钉死这 6 个
文件的 SHA256，并断言：

- 静态库 / 导入库里**不出现**新版 loader 的特征串
  （`WebView2: Failed to find an installed`、`Failed to find the Web`）——
  以后有人把 loader 重新 vendor 成新版时，先被这里拦住；
- `x64/WebView2Loader.dll` 的文件版本是 `1.0.902.49`；
- `binary` 子命令在构建出的 exe 里做同样的特征串检查。静态 loader 的字符串会进镜像，
  这是唯一能证明「真正链进 app 的确实是 902 loader」的检查。

`self-test` 会拿本目录的真实文件搭一棵假仓库，验证上面几条既能通过、也能在篡改后报错。
升级 SDK 时同步改 `LOADER_SDK` 与 `PINNED_LOADER_SHA256`。

### EventSetInformation 现状

`1.0.3800.47` 的 loader 导入 `EventSetInformation`（Win7 的 advapi32 没有这个函数）；
`1.0.902.49` 的静态库里已经没有这个符号（二进制里搜不到，只导入 ole32）。但
`scripts/patch-win7-imports.py` **仍然要保留**：`windows` crate 的 advapi32 导入成员本身就带
这个符号，链接时照样会被拉进来。CI 里打包后的 `--check` 会继续兜住这件事。

### 怎么升级

上游发新版本时，按 `webview2-com` 同样的流程整目录覆盖，然后：

1. 从 NuGet 下 `Microsoft.Web.WebView2/<SDK 版本>`，把 `build/native/{x64,x86}/` 下的三个文件
   拷进 `x64/`、`x86/`；
2. 更新根 `Cargo.toml` 的 `[patch.crates-io]` 与 `[workspace] exclude`（路径不变）；
3. 更新 `scripts/verify-win7-offline-bundle.py` 的 `LOADER_SDK` 与 `PINNED_LOADER_SHA256`；
4. `cargo metadata --offline` 确认 `Cargo.lock` 里 `webview2-com-sys` 已无 `source`/`checksum`；
5. 跑 `python3 scripts/verify-win7-offline-bundle.py repo` 和 `self-test`。

## 相关

- 离线包打包流程：`.github/workflows/win7-client.yml`
- 校验脚本：`scripts/verify-win7-offline-bundle.py`（`binary` 子命令断言离线 exe 里
  确实带了 109、在线 exe 里确实没有；`repo` 断言 vendor 的 loader 是钉住的那份）
- loader 诊断：`scripts/diag-webview2-loader.py`（读 `kMinimumCompatibleVersion`，
  Windows 上可实际调用 loader 探测）
- 部署文档：`docs/zh-CN/deploy/windows-7.md`
