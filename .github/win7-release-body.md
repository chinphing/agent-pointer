Win7 / Chrome63 兼容线（tag 形态 `v<版本>-win7[-rc<NN>]`）。客户端构建目标是
`x86_64-win7-windows-msvc`（Tier 3，`-Z build-std`），前端按 Chrome 63 能解析的
目标构建。常规三端包在 `v*` 的 Release 里，两者互不覆盖。

文件名里的 `win7` 标在版本号前面，用来和 `v*` 正式版的
`Pointer-<口味>-<版本>-…` 一眼区分；`community` / `official` 是打包口味：
community 不绑定任何控制面，official 在编译期注入 readflowai 域名。

**客户端（Windows 7 x64）**

- `Pointer-community-win7-<版本>-x64-setup.exe`：社区版在线安装包，目标机器上要
  已有 WebView2 运行时。社区版自备模型 Base URL 与 API Key。
- `Pointer-community-win7-<版本>-x64-offline-setup.exe`：社区版离线安装包，内置
  WebView2 109 固定版运行时与 UCRT，Windows 7 裸机可直接安装。
- `Pointer-official-win7-<版本>-x64-setup.exe`：官方版在线安装包，绑定 readflowai
  控制面，需要 Pointer 账号。
- `Pointer-official-win7-<版本>-x64-offline-setup.exe`：官方版离线安装包，同上，
  自带运行时。

**服务端（Ubuntu）**

- `pointer-server-community-win7-<版本>-linux-x64.zip` /
  `pointer-server-community-win7-<版本>-amd64.deb`
- `pointer-server-official-win7-<版本>-linux-x64.zip` /
  `pointer-server-official-win7-<版本>-amd64.deb`

企业内网域名请在本地或企业 CI 构建。
