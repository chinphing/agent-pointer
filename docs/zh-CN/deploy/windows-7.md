# Windows 7 客户端部署

Pointer 桌面客户端可以运行在 Windows 7 SP1 x64 上，但需要两个额外的系统组件和**专门构建的产物**。普通 Windows 10/11 安装包在 Win7 上装得上、跑不起来。

本文按"在任意一台新机器上从零装好"来写：先准备安装介质，再按顺序安装，最后排错。

---

## 1. 适用范围

| 项 | 要求 |
|---|---|
| 系统 | Windows 7 **SP1** x64 |
| 架构 | 仅 64 位（不支持 32 位 Win7） |
| 磁盘 | 约 500 MB（两个运行时 + 客户端） |
| 网络 | 目标机器**可以离线**，见第 3 节 |

> Windows 8 / 8.1 未验证。Windows 10 及以上直接用普通安装包，无需本文步骤。

---

## 2. 为什么需要特殊处理

三件事叠加，导致普通安装包在 Win7 上不可用：

1. **Rust 从 1.78 起不再支持 Win7**。`x86_64-pc-windows-msvc` 目标的标准库改用 Windows 8+ 的 futex 同步原语，产出的二进制在 Win7 上启动即报缺 DLL。必须用 `x86_64-win7-windows-msvc` 目标重新构建。
2. **WebView2 官方在线安装器在 Win7 上跑不起来**。微软已停止 Win7 支持，最后一个可用版本是 **109**，且该版本的独立安装包已从官网下架。
3. **Win7 不自带 UCRT**（通用 C 运行库），现代 Rust 产物依赖它。

---

## 3. 准备安装介质

目标机器可能没有外网，推荐**在一台能上网的机器上准备好三个文件，用 U 盘拷过去**。

### 3.1 文件清单

| 文件 | 大小（字节） | SHA-256 |
|---|---|---|
| `MicrosoftEdgeWebView2RuntimeInstallerX64.exe`（109.0.1518.61） | 145,778,984 | `e6acaa1fe257c03c4f49346c0c779450041301f0ea2eeebd6ea42f2bb2a405fb` |
| `vc_redist.x64.exe` | 25,635,768 | `cc0ff0eb1dc3f5188ae6300faef32bf5beeba4bdd6e8e445a9184072096b713b` |
| `pointer-app.exe`（Win7 专用构建） | 约 64,500,000 | 每次构建不同，见 3.4 |

> 我们实测跑通的是 109.0.1518.**78**（145,772,880 字节，SHA-256 `f2cc49863e221402d4664d9fa944a47f22543da2dcb363438c3e598789b9fd5b`）。下表给的是目前仍能取到的 **109.0.1518.61**，同属 109 分支，Win7 同样可用。两者任选其一，**别混用校验值**。

拷贝到目标机器后用 `certutil -hashfile <文件> SHA256` 核对，不一致就重新取。

### 3.2 获取 WebView2 109 运行时

**不要用官方 Evergreen 引导程序**（`MicrosoftEdgeWebView2Setup.exe`）。它在 Win7 上会失败：

```
Error 1723: Loading WebView2 failed - HTTP/1.1 403 Forbidden
Installation Aborted
```

原因有两个：Win7 的 TLS 栈过旧，且新版安装器调用了 Win7 没有的 `GetPackagesByPackageFamily`。

微软已下架 109 的独立安装包。**可直接下载的地址**（archive.org 归档，2026-11 验证有效）：

```
https://archive.org/download/patches_2023-01/110221-MicrosoftEdgeWebView2RuntimeInstallerX64_109.0.1518.61.exe
```

下载后务必核对 SHA-256 与 3.1 一致——这是唯一能确认"拿到的是 109 而不是被替换成新版"的办法。

如果该条目失效，按以下顺序另找：

1. **archive.org 其他补丁合集**。检索 `MicrosoftEdgeWebView2RuntimeInstallerX64`，在条目的文件列表里找文件名含 `109.0.1518` 的那个。
2. **NuGet 固定版本包** `Microsoft.WebView2.FixedVersionRuntime.109.0.1518.*`。这是给应用自带运行时用的，解压后是完整运行时目录而非安装器，可替代使用（把解压目录放在应用旁边并设置 `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER` 环境变量）。注意多个 109 的子版本在 NuGet 上已 404。
3. **微软更新目录** `https://www.catalog.update.microsoft.com/Search.aspx?q=edge-109` 有 109.0.1518.52/.55/.78/.95/.115/.140 的 x86/x64/ARM64 包。但这些是**增量更新包**，只能升级已装的 Edge，**不能全新安装**，不能单独用于部署。

**拿到 109 的独立安装包后请存档留用**——这是整个部署里最难获取的一环，且会随时间越来越难找。

### 3.3 获取 VC++ 运行库

官方直链，长期有效：

```
https://aka.ms/vs/17/release/vc_redist.x64.exe
```

安装过程中会执行 `Windows7_MSU_x64` ��一项——那就是 UCRT 补丁。

### 3.4 获取 Pointer Win7 专用产物

普通 release 产物**不能**在 Win7 上运行，必须用 Win7 目标重新构建的版本。

两种获取方式：

- **从 CI 取**：`.github/workflows/win7-client.yml` 的产物 `pointer-win7-client`，解压得到 `pointer-app.exe` 和 NSIS 安装包。
- **从 CI 取离线包**：同一个工作流的产物 `pointer-win7-client-offline`，是一个自带 WebView2 运行时的 NSIS 安装包，装完不需要再单独装 WebView2，见 6.5。
- **本地构建**：见第 6 节。

---

## 4. 安装顺序

**顺序很重要。** 先运行库、再 WebView2、最后客户端。

### 4.1 UCRT / VC++ 运行库

双击 `vc_redist.x64.exe` → 勾选许可协议 → Install。

全程在模拟环境中约 5–8 分钟。**看到 `Windows7_MSU_x64` 时不要中断**——中断会让运行库处于不完整状态，客户端启动时报 `0xc000007b` 或 `0xc0000005`。

> 用 6.5 的离线安装包时这一步和 4.2 都可以跳过：包内自带 UCRT 和 WebView2 109。

### 4.2 WebView2 109

双击 `MicrosoftEdgeWebView2RuntimeInstallerX64.exe`，窗口显示 `Installation complete.` 即成功。

验证：

```
reg query "HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" /v pv
```

应返回 `109.0.1518.x`。

### 4.3 Pointer 客户端

- 安装包：运行 `Pointer-*-x64-setup.exe`，安装到 `C:\Users\<用户>\AppData\Local\Pointer`
- 或免安装：直接把 `pointer-app.exe` 放到任意目录运行

---

## 5. 验证

按顺序确认：

1. `C:\Windows\System32\ucrtbase.dll` 存在
2. 注册表 WebView2 版本为 `109.0.1518.x`
3. 双击 `pointer-app.exe`，**无错误弹窗**
4. 主窗口出现，侧栏可见 `New task` / `Skills` / `Connections`
5. 任务管理器中除 `pointer-app.exe` 外应有多个 `msedgewebview2.exe` 进程——没有则说明 WebView2 未初始化
6. 跑一次 computer-use 任务（截图 + 点击），确认 GDI 截图返回的是正常画面而不是全黑

---

## 6. 构建 Win7 产物

### 6.1 CI

工作流：`.github/workflows/win7-client.yml`，只构建 Windows，约 20 分钟，产物 `pointer-win7-client`。

同一个工作流还会出一个 `pointer-win7-client-offline`（见 6.5）。它多一步下载并打包 200MB 的 WebView2 固定版运行时，整体时间更长。

两个包都是「编译 → 打补丁 → 拷到宿主目录 → 只打包」，打包后再跑一次 `scripts/patch-win7-imports.py --check` 断言补丁还在（见 6.3）。

### 6.2 构建要点

以下每一项都对应一个实际踩过的坑：

| 配置 | 原因 |
|---|---|
| nightly 工具链 + `rust-src` | `-Z build-std` 需要从源码编译标准库 |
| `RUSTUP_TOOLCHAIN=nightly` | `rust-toolchain.toml` 里写死了 `channel = "stable"`，会覆盖 nightly |
| `ilammy/msvc-dev-cmd` | `cl.exe` 默认不在 PATH，`aws-lc-sys` 等 C 依赖需要它 |
| 屏蔽 Git 的 `link.exe` | Git for Windows 自带 POSIX 版 `link.exe`，会抢占 MSVC 链接器，报 "returned an unexpected error" |
| `--cfg target_vendor="pc"` + `-A explicit_builtin_cfgs_in_flags` | 目标三元组里 vendor 是 `win7`，`ctor` 等 crate 只认 `pc`，不加会报 "not supported on the current target" |
| 手工补 `-L native=<windows_*_msvc/lib>` | `windows_x86_64_msvc` 的构建脚本把三元组写死，不为新目标输出库搜索路径，否则报 `LNK1181` |
| `--features tauri/custom-protocol` | 不开这个特性，应用会去连 `http://127.0.0.1:1420` 开发服务器，界面显示"连接被拒" |
| 构建前剥离 `xcap` 的 `wgc` 特性 | WGC 后端依赖 WinRT（Win10+）。剥离后 xcap 自动回退到 GDI 后端 |
| `/DELAYLOAD:api-ms-win-core-winrt-error-l1-1-0.dll` + `delayimp.lib` | `windows-core` 的错误上报函数 Win7 上没有替代，delay-load 让启动时不解析它，见 6.3 |
| 构建后运行 `scripts/patch-win7-imports.py` | 见 6.3 |
| 编译离线包时设 `POINTER_WEBVIEW2_TARGET_VERSION=109.0.1518.78` | `webview2-com` 的 `CoreWebView2EnvironmentOptions::default()` 要求 SDK 生成时的运行时版本（145），比包里的 109 新，WebView2 直接拒绝启动。见 6.5 |

### 6.3 Windows 8 导入项补丁

即使标准库已经是 Win7 兼容的，第三方 crate 仍会静态导入少量 Windows 8+ 函数。Windows 加载器在进程启动时解析**所有**静态导入，缺一个就报：

```
pointer-app.exe - Entry Point Not Found
The procedure entry point EventSetInformation could not be located in advapi32.dll
```

目前已知的缺失分两种，处理方式不同。

**函数缺失，但同一个 DLL 里有替代**：`EventSetInformation`（ETW，Windows 8 新增）属于这一类。代码里没有任何地方调用它——它是被 MSVC 导入库的分组机制带进来的：只要 `EventRegister` 这类符号被需要，整个 `advapi32.dll` 成员都会被链接。把名字改成同 DLL 里的 `EventRegister` 即可。

**整个 DLL 在 Win7 上不存在**：`combase.dll` 属于这一类。Windows 8 把 COM 任务分配器（`CoTaskMemAlloc` / `CoTaskMemFree`）和自由线程封送器（`CoCreateFreeThreadedMarshaler`）从 ole32 拆了出去，Win7 没有这个 DLL，但 `ole32.dll` 一直导出这三个函数。把导入描述符里的 DLL 名改成 `ole32.dll` 就行，函数名一个都不用动。

`api-ms-win-core-winrt-error-l1-1-0.dll` 两种办法都不适用：Win7 上没有任何 DLL 导出 `RoOriginateErrorW`。它用 delay-load 处理——编译时加两个链接参数，加载器启动时就不解析它，只有真走到错误分支才会去找：

```toml
# .cargo/config.toml，CI 里由 "Mark the target as a Windows vendor" 生成
[target.x86_64-win7-windows-msvc]
rustflags = [
  '-C', 'link-arg=/DELAYLOAD:api-ms-win-core-winrt-error-l1-1-0.dll',
  '-C', 'link-arg=delayimp.lib',
]
```

`delayimp.lib` 提供 delay-load helper，必须和 `/DELAYLOAD` 一起加。

**为什么不在源码里定义这个符号**：试过，`LNK2005` 重复定义。`/FORCE:MULTIPLE` 虽然能链接通过，但导入表里那一项仍然存在，Win7 上照样起不来。

所以采用构建后改写导入名：`scripts/patch-win7-imports.py` 把导入表里的名字就地改成 Win7 上能解析的名字——函数名改成同 DLL 的替代函数，DLL 名改成导出同样函数的旧库。两种改写都保持字节长度不变，不需要修 RVA。脚本在改写后会**再检查一遍**，名字若仍存在就让构建失败。

`--check` 只读跑同一套检查：函数名在原始字节里匹配，DLL 名从 PE 导入目录里读——字节匹配分不清静态导入和 delay-load 描述符，而只有静态导入才会在进程启动时被解析。

打补丁的**位置**比补丁本身更容易出错。重新编译（`TAURI_CONFIG` 变了就会重新链接）会覆盖掉导入表里的改动，所以「先打补丁，再编译出包」等于白打：exe 被重新生成，导入表退回原样，CI 全绿，装到 Win7 上启动即报入口点找不到。两个包都按「编译 → 打补丁 → 拷到宿主目录 → 只打包」出：

```bash
# 编译（先按 6.2 配好 .cargo/config.toml；打包不传 --target，原因见 6.4 第二步）
cargo build --release -p pointer-app --features tauri/custom-protocol \
  -Z build-std=std,panic_abort --target "$WIN7_TARGET"
python scripts/patch-win7-imports.py "target/$WIN7_TARGET/release/pointer-app.exe"
# 打包的是宿主目录里的那一份
mkdir -p target/release
cp "target/$WIN7_TARGET/release/pointer-app.exe" target/release/pointer-app.exe
npx tauri bundle --bundles nsis --no-binary-patching \
  --config src-tauri/tauri.personal.conf.json
python scripts/patch-win7-imports.py --check target/release/pointer-app.exe
```

`tauri bundle` 只收集资源、生成安装包，不碰编译器，补丁能原样进包。最后一行 `--check` 是只读断言：列出还残留的导入名，有残留就 exit 1，不改文件。它挡的是「打包步骤哪天又开始重新链接 exe」这类静默回归。

### 6.4 本地构建

本地构建分三步：准备工具链、确认打包方式（不传 `--target`）、编译并打补丁。第一步只做一次。

**第一步：装 nightly 工具链并让它生效**

```bash
rustup toolchain install nightly --component rust-src
export RUSTUP_TOOLCHAIN=nightly
```

PowerShell 里对应 `$env:RUSTUP_TOOLCHAIN = "nightly"`。

`rust-toolchain.toml` 写死了 `channel = "stable"`。不设这个变量，装好的 nightly 会被覆盖回 stable，`-Z build-std` 直接报错。

**第二步：不需要注册 target**

`x86_64-win7-windows-msvc` 是 Tier 3 目标，rustup 不分发它，`rustup target add` 必然失败。

也不要试图手工建一个 `lib/rustlib/<triple>` 目录去骗过 Tauri CLI：CLI 打包时用 `rustup target list` 校验 `--target`，而这条命令读的是工具链 manifest，不扫 sysroot 目录，手工建目录不会让目标出现在列表里。

所以打包一律不传 `--target`：用 `cargo build --target` 编译（cargo 接受任意三元组），把产物拷到宿主目录 `target/release/`，再让 `tauri bundle` 打宿主那份。具体命令见 6.3 和 6.5。

**第三步：编译并打补丁**

```bash
# 按 6.2 配置 .cargo/config.toml 与 xcap 特性
cargo build --release -p pointer-app \
  --features tauri/custom-protocol \
  -Z build-std=std,panic_abort \
  --target x86_64-win7-windows-msvc
python3 scripts/patch-win7-imports.py target/x86_64-win7-windows-msvc/release/pointer-app.exe
```

这里产出的是免安装的 `pointer-app.exe`。要出安装包不要在这个 exe 上接着跑 `tauri build`：它既会因为 Tier 3 目标校验直接失败，也会重新链接 exe 把补丁冲掉。安装包的顺序见 6.3——先编译、再打补丁、拷到宿主目录、最后只打包。

必须在 Windows 构建机上执行（MSVC 工具链），或在 Linux/macOS 上按 Rust 官方 `platform-support/win7-windows-msvc` 文档配置 `clang-cl` + `lld-link` + `xwin` 交叉编译。

### 6.5 离线版安装包

目标机器完全不能上网时用这个包。它把 WebView2 109 固定版运行时一起装进安装目录，客户端启动时不依赖系统里装的 WebView2。

**为什么不能用 offlineInstaller 模式**

Tauri 的 `offlineInstaller` 嵌入的是微软的 Evergreen 离线安装器。那个安装器要求 Windows 10 及以上，在 Win7 上直接失败，和 3.2 里在线引导程序是同一个问题。固定版运行时（`fixedRuntime`）是唯一能在 Win7 上落地的形式。

**为什么必须锁 109.0.1518.78**

109 是最后一个支持 Win7 的 WebView2 版本，110 起不再支持。固定版运行时按版本号独立发布，客户端只认配置里指定的那一份；随手换成更新的版本，Win7 上起不来。选 `.78` 是因为它是在 Win7 SP1 x64 上实测跑通的子版本（见 3.1）。

**客户端也要同意用 109**

只把 109 放进去还不够。`webview2-com` 的 `CoreWebView2EnvironmentOptions::default()` 会把 `TargetCompatibleBrowserVersion` 设成生成 bindings 时的 SDK 版本（0.39.1 是 145），而 WebView2 的规则是「装着的运行时不能比这个值旧」。109 比 145 旧，这份运行时不会被采用，现场看到的就是启动直接失败：

```
Failed to setup app: error encountered during setup hook: main window build:
runtime error: Could not find the webview runtime, make sure it is installed
```

现场表现是「运行时文件明明都在、`WEBVIEW2_BROWSER_EXECUTABLE_FOLDER` 也设了，仍然报这个错」。

这个默认值没有配置项可改，所以 `webview2-com` 被 vendor 到 `vendor/webview2-com/`（根 `Cargo.toml` 用 `[patch.crates-io]` 接上），支持在编译期用环境变量 `POINTER_WEBVIEW2_TARGET_VERSION` 覆盖它。离线包的编译步骤设成 `109.0.1518.78`，在线包不设、行为与上游一致。细节见 `vendor/README.md`。

**还要自带 UCRT**

Win7 没有 UCRT。109 运行时自带 `vcruntime140.dll` / `msvcp140.dll` 等 VC 运行库，但**不带** `ucrtbase.dll` 和 `api-ms-win-crt-*.dll`，而它自带的那些 VC DLL 全部依赖后者，`msedgewebview2.exe` 因此在裸 Win7 上起不来——运行时文件齐全也不够。我们自己的 `pointer-app.exe` 同样导入 `api-ms-win-crt-*`。

目标机器没有管理员权限、也不联 Windows Update，所以离线包把 Windows SDK 里的 app-local UCRT（`ucrtbase.dll` + 15 个 `api-ms-win-crt-*-l1-1-0.dll`）复制两份进包：

| 位置 | 给谁用 |
|---|---|
| `<安装目录>\webview2-fixed\` | `msedgewebview2.exe` 及其子进程 |
| `<安装目录>\`（安装根目录） | `pointer-app.exe` |

安装根目录那份靠 `tauri.win7-fixed.conf.json` 的 `bundle.resources`：把 `src-tauri/ucrt-x64/` 目录映射到资源根目录，Windows 上资源根目录就是安装目录。

装了离线包就不必再单独装 `vc_redist.x64.exe`（4.1 只对免安装/在线包两种用法必要）。

两处都靠 CI 断言而不是靠自觉：打包前 `scripts/verify-win7-offline-bundle.py stage` 检查两份暂存目录里的 UCRT 是否齐全；打包后 `installer` 子命令用 7-Zip 列出安装包内容，要求 `webview2-fixed\api-ms-win-crt-runtime-l1-1-0.dll` 和安装根目录下的 `api-ms-win-crt-runtime-l1-1-0.dll`、`ucrtbase.dll` 都在。同一脚本的 `binary` 子命令还要求离线 exe 里带 109、在线 exe 里没有。本机可以只跑 `repo`（配置接线）和 `self-test`（脚本自身的判定）。

**包有多大**

固定版运行时解包后约 197MB，安装包因此比在线版大 100MB 上下。这是把运行时装进包里的固定成本，和构建配置无关。

**覆盖配置**

`src-tauri/tauri.win7-fixed.conf.json` 只加一项，其余字段仍来自 `tauri.conf.json`：

```json
{
  "bundle": {
    "windows": {
      "webviewInstallMode": {
        "type": "fixedRuntime",
        "path": "./webview2-fixed/"
      }
    }
  }
}
```

`path` 相对 `src-tauri/`。Tauri CLI 会把这个目录自动加进 bundle resources，安装到 `<安装目录>\webview2-fixed\`，客户端再从这里加载运行时，不需要额外的 resources 条目。

**本地打包**

先按 6.4 完成前两步，再按下面三条命令走：

```powershell
# 1. 取固定版运行时并解包（cab 里是一层同名目录，要放的是目录内容）
curl.exe -L -o webview2-fixed.cab https://github.com/westinyang/WebView2RuntimeArchive/releases/download/109.0.1518.78/Microsoft.WebView2.FixedVersionRuntime.109.0.1518.78.x64.cab
expand.exe -F:* webview2-fixed.cab webview2-fixed-extract
New-Item -ItemType Directory -Force src-tauri\webview2-fixed
Copy-Item -Recurse webview2-fixed-extract\Microsoft.WebView2.FixedVersionRuntime.109.0.1518.78.x64\* src-tauri\webview2-fixed\

# 2. 编译时把固定版路径写进程序
$env:TAURI_CONFIG = Get-Content src-tauri\tauri.win7-fixed.conf.json -Raw
cargo build --release -p pointer-app --features tauri/custom-protocol `
  -Z build-std=std,panic_abort --target x86_64-win7-windows-msvc

# 3. 打补丁，拷到宿主目录，只打包、不重新编译，最后断言补丁还在
python scripts/patch-win7-imports.py target\x86_64-win7-windows-msvc\release\pointer-app.exe
New-Item -ItemType Directory -Force target\release
Copy-Item target\x86_64-win7-windows-msvc\release\pointer-app.exe target\release\pointer-app.exe
npx tauri bundle --bundles nsis --no-binary-patching `
  --config src-tauri\tauri.personal.conf.json `
  --config src-tauri\tauri.win7-fixed.conf.json
python scripts/patch-win7-imports.py --check target\release\pointer-app.exe
```

`TAURI_CONFIG` 是编译期的配置合并入口，运行时加载哪个 WebView2 由它决定。`tauri bundle` 只收集资源、生成安装包，不碰编译器，所以第 3 步打上的补丁会原样进包。

`tauri bundle` 不带 `--target`：CLI 会用 `rustup target list` 校验三元组，Tier 3 目标永远不在那份列表里（见 6.4 第二步）。它打的是宿主目录 `target\release\` 下的 exe，所以第 3 步先把打过补丁的那份拷过去。

bash 下把第 2 步的赋值换成 `export TAURI_CONFIG="$(cat src-tauri/tauri.win7-fixed.conf.json)"`，`New-Item` / `Copy-Item` 换成 `mkdir -p target/release` 和 `cp ... target/release/pointer-app.exe`，行尾续行符换成 `\`。

不要用 `tauri build` 一步出包：它会因为 Tier 3 目标校验直接失败；即使校验放行，重新链接也会把刚打好的补丁冲掉，产出的安装包在 Win7 上启动即报入口点找不到。

**签名校验**

cab 来自社区归档，不是微软的下载页。唯一能证明它没被替换的锚点是包里的 `msedgewebview2.exe`：Authenticode 签名有效、签发者是 Microsoft、版本号是 109。CI 里这三项任何一项不通过就中断构建，因为一个被换过的运行时在 Win7 上会以任意方式失败，事后极难定位。

**装完怎么确认**

安装目录下要有 `webview2-fixed\msedgewebview2.exe`。系统里没装 WebView2 也能启动，任务管理器里能看到 `msedgewebview2.exe` 子进程。把系统里的 WebView2 卸掉再启动一次，界面仍正常，说明用的是包内那份。

**这个目录不入库**

`src-tauri/webview2-fixed/` 和 `src-tauri/ucrt-x64/` 都已在 `.gitignore` 里，CI 每次现下现取。在线包不受影响：覆盖配置只在离线打包时显式传入，普通 `npm run tauri:build` 看不到它。

---

## 7. 已知限制

### 7.1 截图后端降级为 GDI

Win7 产物使用 GDI 截图（`BitBlt`），而不是 Windows 10+ 的 WGC。**已在 Win7 SP1 x64 上实测可用**：截图、点击等 computer-use 操作正常。

| 项 | Win10/11（WGC） | Win7（GDI） |
|---|---|---|
| 截图速度 | 快（GPU） | 慢，1080p 约 30–60 ms |
| 硬件加速窗口 | 能截 | **可能全黑**（DirectX 游戏、部分播放器） |
| 被遮挡窗口 | 能截 | 截到的是遮挡物 |
| 多显示器 | 支持 | 支持 |

对"截桌面给视觉模型看"这类用途影响有限；如果用户要在全屏游戏里用 computer-use，GDI 不满足。

### 7.2 其他

- **不支持 32 位 Win7**。
- **透明窗口依赖 DWM 合成**。Win7 若运行在基本主题或非 WDDM 显卡驱动下，窗口可能完全透明（进程正常、界面不可见）。
- **WebView2 停留在 109**，Chromium 内核落后当前版本约两年。前端若用到较新 Web API 会不可用。

---

## 8. 排错对照

| 现象 | 原因 | 处理 |
|---|---|---|
| `api-ms-win-core-synch-l1-2-0.dll` 缺失 | UCRT 没装，或产物是用普通目标构建的 | 装 4.1；确认产物来自 `win7-client.yml` |
| `0xc000007b` | 运行库装了一半（安装被中断） | 重跑 `vc_redist.x64.exe` 让它装完 |
| `0xc0000005` | 访问冲突，通常也是运行库不完整 | 同上；必要时 `sfc /scannow` |
| `api-ms-win-core-winrt-l1-1-0.dll` 缺失 | 产物启用了 WGC 截图后端 | 构建时剥离 `xcap` 的 `wgc` 特性 |
| `EventSetInformation` 找不到入口点 | 产物没跑补丁脚本 | 见 6.3 |
| `combase.dll` 缺失 | 产物没跑补丁脚本（`combase.dll` 未改名为 `ole32.dll`） | 见 6.3 |
| `api-ms-win-core-winrt-error-l1-1-0.dll` 缺失 | 产物没加 `/DELAYLOAD` 链接参数 | 见 6.3 |
| 界面显示 `127.0.0.1 refused to connect` | 产物没开 `custom-protocol` | 构建加 `--features tauri/custom-protocol` |
| WebView2 安装报 `Error 1723 / 403 Forbidden` | 用了在线引导程序 | 改用 109 独立离线包，见 3.2 |
| WebView2 装完版本不是 109 | 拿到了新版安装包 | 用 SHA-256 核对，重新取 |
| 进程在跑但看不到窗口 | 透明窗口 + 无 DWM 合成 | 改用 Aero 主题，或安装支持 WDDM 的显卡驱动 |
| 弹 `Could not find the WebView2 Runtime`，但运行时文件都在 | 客户端要求的目标运行时版本（145）比包里的 109 新 | 用 6.5 的离线包；自建产物要确认编译时设了 `POINTER_WEBVIEW2_TARGET_VERSION` |
| `msedgewebview2.exe` 起不来，事件日志报缺 `api-ms-win-crt-*` | 包里没带 UCRT（只装了 WebView2 109） | 用 6.5 的离线包，或按 4.1 装运行库 |
