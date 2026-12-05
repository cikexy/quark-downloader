# 夸克分享下载器

[![build](https://github.com/cikexy/quark-downloader/actions/workflows/build.yml/badge.svg)](https://github.com/cikexy/quark-downloader/actions/workflows/build.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

用 Rust + Tauri 2 写的跨平台桌面下载工具（macOS / Windows）。输入夸克分享链接，用夸克 App 扫码登录自己的账号，然后把分享里的文件以多线程分段方式直接下载到本机。

**不需要把文件转存到自己的网盘**，非会员账号也能用。

## 功能

- 粘贴 `https://pan.quark.cn/s/...` 分享链接，自动识别提取码和子目录
- 夸克 App 扫码登录，不保存账号密码
- 免转存直链下载：优先使用分享社交令牌取链，失败自动回退旧接口
- 多线程分段下载（4 / 8 / 12 / 16 连接可选）
- 断点续传：中断或退出后再次开始会从已下载位置继续
- 每个文件按 16 MiB 分段、HTTP 206 + `Content-Range` 严格校验
- 同名文件不覆盖；临时文件与成品隔离
- 实时进度、速度、暂停、重试
- Cookie 只保存在本机用户配置目录，权限 `0600`

## 环境要求

### 通用

- Rust 1.77+（`rustup`）
- Node.js 18+（仅用于 Tauri CLI，可不用）
- 可访问夸克域名与 CDN 的网络

### macOS

- 需要 Xcode Command Line Tools：`xcode-select --install`
- 系统 WebView 自带，无需额外安装

### Windows

- 需要 [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)（Windows 10/11 一般已自带）
- 需要 MSVC 工具链（安装 Visual Studio Build Tools 的“使用 C++ 的桌面开发”）

## 运行

```bash
cd quark-downloader
npm install          # 安装 Tauri CLI（仅首次）
npm run dev          # 开发模式启动
```

不想用 Node，也可以只靠 Cargo：

```bash
cd src-tauri
cargo run
```

## 打包

```bash
# 当前系统
npm run build

# 只打 macOS .app
npm run build:app
```

产物在 `src-tauri/target/release/bundle/`。

> macOS 未签名版本首次打开需要在“系统设置 → 隐私与安全性”里点“仍要打开”。
> 分发给别人需要 Apple Developer 签名/公证；Windows 同理需要代码签名证书。

## 自动构建

推送到 `main`、提交 Pull Request 或手动触发时，GitHub Actions 会构建三个平台：

- macOS Apple Silicon（`.app` / `.dmg`）
- macOS Intel（`.app` / `.dmg`）
- Windows x64（`.msi` / `.exe`）

打开仓库的 **Actions → build → 最新一次运行 → Artifacts** 即可下载。构建产物保留 14 天。
Windows 构建在 GitHub 的 Windows runner 上完成，不需要本地 Windows 机器。

推送 `v*` 标签（例如 `v0.1.0`）会触发 `release` 工作流，自动把 `.dmg` / `.msi` / `.exe`
发布到 [Releases](https://github.com/cikexy/quark-downloader/releases) 页面：

```bash
git tag v0.1.0
git push origin v0.1.0
```

## 使用

1. 点右上角 **扫码登录**，用夸克 App 扫码并在手机上确认。
2. 粘贴分享链接，必要时填写提取码，点 **解析文件**。
3. 勾选要下载的文件，选择下载目录和并发连接数。
4. 点 **开始下载**，在“下载任务”里查看进度、暂停或重试。

默认下载目录：

- macOS：`~/Downloads/Quark`
- Windows：`%USERPROFILE%\Downloads\Quark`

## 下载机制

1. `share/sharepage/token` 获取分享 `stoken`
2. `share/sharepage/detail` 递归列出目录（限制层级与文件数）
3. 优先请求 `drive-social-api.quark.cn` 的社交下载令牌，再调用 `file/download` 获取签名直链；失败回退旧接口
4. 直链必须是 HTTPS 且域名以 `.drive.quark.cn` 结尾，重定向每一跳都重新校验
5. 文件切成固定大小分段，每段独立 `Range` 请求、独立临时文件，按顺序合并
6. 合并前校验每段长度和总大小，再原子改名到目标路径

临时目录：`<下载目录>/.quark-parts/<fid>/`。下载中不要删除；暂停后可以保留用于续传。

## 数据与安全

- Cookie 文件：
  - macOS：`~/Library/Application Support/quark-downloader/cookie.txt`
  - Windows：`%APPDATA%\quark-downloader\cookie.txt`
- Cookie 写入权限 `0600`（macOS/Linux），不写入日志，不发送到 WebView
- 二维码在本机生成，不经过第三方二维码服务
- 分享 `stoken`、`share_fid_token`、签名直链只在 Rust 内存中使用，不返回前端
- 全部请求只发往夸克域名；不读取、不上传其它文件

## 权限说明

- **macOS**：首次往“下载 / 桌面 / 文稿”写入时，系统会弹窗询问文件夹访问权限，点允许即可。应用没有沙盒，不需要额外 entitlement。
- **Windows**：不需要管理员权限；只需 WebView2 运行时。
- **账号**：只需要夸克 App 扫码授权，不需要提供密码、Cookie 或短信验证码。
- **网络**：需要允许应用访问 `*.quark.cn`、`*.drive.quark.cn`。

## 已知限制

- 非会员速度受夸克服务端、线路和临时 CDN 状态影响，不承诺达到客户端会员速度。
- 夸克接口可能变更；若取链失败，先确认分享是否有效、账号是否仍登录。
- 目前不支持“转存到我的网盘”、分享文件夹整体打包、代理设置。
- 一个任务队列同时只跑一批文件；每个文件内部使用所选连接数并发。
- 未做内容哈希校验，只校验文件大小（与现有生产脚本一致）。

## 目录结构

```text
quark-downloader/
├── ui/                      # 静态前端（原生 HTML/CSS/JS，无需打包器）
│   ├── index.html
│   ├── app.js
│   └── style.css
├── preview/                 # 仅本地 UI 预览（mock 数据，不打包进应用）
│   └── preview.html
├── src-tauri/
│   ├── src/
│   │   ├── main.rs          # Tauri 命令与状态
│   │   ├── quark.rs         # 夸克 API、扫码登录、取链
│   │   ├── download.rs      # 多线程分段下载、续传、合并
│   │   ├── share_url.rs     # 分享链接解析
│   │   ├── store.rs         # 本机 Cookie 存储
│   │   └── model.rs
│   ├── examples/
│   │   └── selftest.rs      # 真实接口只读自测
│   ├── capabilities/
│   ├── icons/
│   ├── Cargo.toml
│   └── tauri.conf.json
└── package.json
```

## 自测

```bash
cd src-tauri

# 单元测试
cargo test

# 真实接口只读检查（不打印 Cookie / 令牌 / 直链 / 文件名）
cargo run --example selftest -- "https://pan.quark.cn/s/xxxxxxxx"
cargo run --example selftest -- "https://pan.quark.cn/s/xxxxxxxx" --cookie /path/to/cookie.txt --probe

# 真实下载最小的一个文件到临时目录，成功后自动清理（会消耗流量）
cargo run --example selftest -- "https://pan.quark.cn/s/xxxxxxxx" --cookie /path/to/cookie.txt --download-test
```

## 许可证

[MIT](LICENSE)
