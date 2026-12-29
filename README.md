<div align="center">

# RustWallhub

**喜欢就收进来，云端替你留一份。帖子没了、硬盘坏了，图还在。**  
**Save what you love. Keep a copy in your own cloud. When posts vanish or drives die, your wallpapers stay.**

硬盘会坏、原帖会 404、系统会重装——本地收集库落盘入库，原图再自动备份到你自己的 OSS 云，每一张收藏都有第二个家。  
Drives fail, posts 404, systems get wiped — your Collection library persists locally and backs up originals to your own OSS bucket, giving every piece you keep a second home.

![Tauri](https://img.shields.io/badge/Tauri-2.13-24C8DB?logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-nightly-orange?logo=rust&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3-4FC08D?logo=vuedotjs&logoColor=white)
![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20Linux-blue)

[简体中文](#zh) · [English](#en)

</div>

---

<a id="zh"></a>

## 简体中文

### 为什么选择 RustWallhub

- **给收藏癖一座私有云粮仓**：本地散落的壁纸「导入」或「扫描」进收集库（按哈希去重，不跟你已有的库存重复），原图自动增量备份到**你自己的阿里云 OSS 桶**（独立 `custom-backup/` 前缀，手写 V1 签名、无第三方云 SDK）。硬盘坏了、原帖 404 了、系统重装了——本地清空，云端粮仓还在，「从云端拉取」直接抱回来。
- **收得多，更要不乱**：Wallhaven 精细搜图跨页勾选下载，Reddit 按 subreddit 抓原图；收集库与在线图库互不串味，「全部记录」又能一键合并三库看清家底。
- **不喜欢的绝不半夜诈尸**：淘汰的图进系统回收站（可恢复，绝不直接永久抹掉），数据库留档防止手滑重复下载；云端那份备份留着当保险，但恢复时**绝不把你不喜欢的图偷偷塞回来**。
- **打开就是一张干净的图库**：三库共用同套卡片网格与分页，缩略图按需生成 WebP；自动识别系统当前壁纸并高亮（只读，不乱改你的壁纸设置）；暗色 / 亮色两套精心调校的主题。

### 收集库与 OSS 备份怎么运作

- **目录与数据库独立**：图片默认放在 `~/Pictures/背景`（`custom_save_dir`）；独立数据库 `{db_dir}/custom_images.db` 与 Wallhaven/Reddit 库并排，互不污染。
- **云端目录清晰隔离**：原图存 `{custom_oss_prefix}/images/<文件名>`，数据库快照存 `{custom_oss_prefix}/custom_images.db`，不会碰你原有的数据库同步快照。
- **恢复规则透明**：上传只传 `love=1` 且未备份的原图；拉取只恢复 `love=1` 且本地缺失的文件、合并元数据，不删除本地现有文件。
- **配置入口**：在「数据库」页的云同步面板填好 OSS Endpoint、Bucket 和 AccessKey 即可直接复用；收集目录、`custom_oss_prefix`、`custom_auto_backup`（默认开启）在配置文件里调整。

### 快速开始

环境要求：**Rust nightly**（仓库 `rust-toolchain.toml` 已指定并带 `rustfmt`/`clippy`）、**Deno 2.x**、Linux 需安装 WebKitGTK 4.1 等 [Tauri 系统依赖](https://v2.tauri.app/start/prerequisites/)。Windows MSVC 已内置配置好 `rust-lld` 链接器。

```bash
deno install                 # 安装前端依赖
cargo tauri dev              # 启动完整桌面应用（开发请用这条，不要直接裸跑 debug 二进制）
deno task build              # 前端类型检查 + 生产构建
cargo tauri build            # 打包正式安装包
```

### 测试与质量门禁

```bash
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cd ..

deno task build
deno task test:unit
npx playwright install chromium   # 首次运行渲染自检前安装一次浏览器
deno task test:render             # 打桩 IPC 真实渲染 6 个主视图，拦截白屏与未解析组件
```

- 真实 OSS 端到端测试默认跳过（`#[ignore]`），已配好凭据时可单独执行（使用独立测试前缀并自动清理，不动真实数据）：
  `cargo test --manifest-path src-tauri/Cargo.toml --lib e2e_custom_oss_flow -- --ignored --nocapture`
- 新增图标若显示为空白，需重新生成 MDI 图标子集（`scripts/generate_mdi_subset.py`，支持 `--css`/`--font` 指定官方字体文件，可用 `uv run --with fonttools --with brotli` 运行）。

### 数据库与配置速查

`db_dir` 统一派生三个数据库文件：`wallhaven_images.db`、`reddit_images.db`、`custom_images.db`。

| 配置项 | 默认值 | 说明 |
|--------|--------|------|
| `wallhaven_save_dir` / `reddit_save_dir` | `~/Pictures/背景/wallhaven` / `.../reddit` | 两个在线来源的原图目录 |
| `custom_save_dir` | `~/Pictures/背景` | 收集库目录（扫描只读根层，不递归子目录） |
| `custom_oss_prefix` / `custom_auto_backup` | `custom-backup` / `true` | 收集库 OSS 前缀与自动备份开关 |
| `download_concurrency` / `request_timeout` | `6` / `30` | 下载并发（1–100）与请求超时秒数（5–120） |
| `thumbnail_dpr` | `2` | 缩略图最低清晰度档（1=240 / 2=480 / 3=720） |
| `proxy_url` | `""` | HTTP/HTTPS 代理，留空直连 |

配置文件路径：Windows `%APPDATA%\rustwallhub\config.json`，Linux `~/.config/rustwallhub/config.json`。密钥仅存本地，请勿提交到公开仓库。

### Linux 使用要点

- **当前壁纸读取**：支持 Noctalia v5/v4、awww/swww 及缓存兜底；读不到时不做高亮，不影响其他功能。
- **AppImage 运行**：`chmod +x rustwallhub_*.AppImage` 后执行；缺 FUSE 时装 `fuse2` 或加 `--appimage-extract-and-run`。应用会自动撤销 AppImage 强加的 `GDK_BACKEND=x11`，保住 Wayland 下的中文输入法与键盘输入。
- **装进启动器**：执行 `./rustwallhub_*.AppImage --install-desktop`（卸载用 `--uninstall-desktop`）。
- **非整数缩放**：WebKitGTK 不支持分数缩放协议，在 niri 1.25x/1.5x 下发虚时，到「设置 → 外观 → 界面缩放」里补偿（80%–200%）。
- **自动更新前提**：必须从 AppImage 启动（`.deb` 请用包管理器升级），且 AppImage 所在目录对用户可写（推荐 `~/Applications`）。
- **NVIDIA 专有驱动**：自动按会话类型注入 `__NV_DISABLE_EXPLICIT_SYNC=1`（Wayland）或 `WEBKIT_DISABLE_DMABUF_RENDERER=1`（X11），已手动设置的环境变量不会被覆盖。
- **niri 浮动窗口规则**（先用 `niri msg windows` 确认 app-id）：
  ```kdl
  window-rule {
      match app-id="rustwallhub"
      open-floating true
      default-column-width { proportion 0.8; }
  }
  ```

### 项目结构与发布

```
src/                 Vue 3 + Vuetify 4 前端（views / components / stores / utils）
src-tauri/src/       Rust 后端（commands/custom.rs 收集库、db/ 三库与缓存、oss.rs V1 签名、thumbnail.rs）
scripts/             MDI 图标子集生成、自托管字体拉取脚本
.github/workflows/   ci.yml（全门禁）与 release.yml（双平台构建 + 签名 + latest.json）
```

发布新版本时同步修改 `src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`package.json` 三处版本号，提交后推 `v*` 标签。`.github/workflows/release.yml`（nightly 工具链）会自动构建 **Windows（NSIS `.exe` / `.msi`）** 与 **Ubuntu 24.04（`.deb` / `.AppImage`）**，签名上传到 GitHub Release 并生成 `latest.json` 供应用内自动更新。

---

<a id="en"></a>

## English

### Why RustWallhub

- **A private cloud vault for your hoard**: sweep scattered local gems into a dedicated Collection library (hash-deduplicated against your existing stock), and back originals up to **your own Alibaba Cloud OSS bucket** (isolated `custom-backup/` prefix, built-in V1 signer, zero cloud SDKs). Dead drive, 404 source post, fresh OS install — click *Pull from Cloud* and your hoard walks back in.
- **Collect greedily, organize cleanly**: fine-grained Wallhaven search with cross-page batch downloads, subreddit grabs with gallery support, and a Collection library that never cross-contaminates your online libraries — yet merges cleanly in *All Records* whenever you want the full inventory.
- **No zombie wallpapers at 3 AM**: disliked images go to the system trash (recoverable, never permanently wiped on the spot) and stay in the database so they aren't re-downloaded by accident. Their cloud backups stay safe as insurance, but pulling from the cloud **never sneaks discarded ones back into your library**.
- **A clean library UI**: shared card grid, pagination, and on-demand WebP thumbnails across sources; highlights the wallpaper currently set on your desktop (read-only — never changes your wallpaper); polished dark and light themes.

### How Collection & OSS Backup Works

- **Separate storage**: files live in `custom_save_dir` (default `~/Pictures/背景`) and metadata in its own database `{db_dir}/custom_images.db`, independent from the Wallhaven and Reddit databases.
- **Isolated OSS layout**: originals go to `{custom_oss_prefix}/images/<filename>` and database snapshots to `{custom_oss_prefix}/custom_images.db` — never mixed with your main-library sync snapshots.
- **Predictable restore rules**: uploads only send items with `love=1` that aren't backed up yet. Pull restores only `love=1` originals missing locally, merges metadata, and never deletes local files.
- **Setup**: enter OSS Endpoint, Bucket, and AccessKey in the sync panel on the **Database** page to share the OSS credentials. `custom_save_dir`, `custom_oss_prefix`, and `custom_auto_backup` (default `true`) live in the config file.

### Quick Start

Prerequisites: **Rust nightly** (pinned via `rust-toolchain.toml` with `rustfmt`/`clippy`), **Deno 2.x**, and WebKitGTK 4.1 system packages on Linux ([Tauri prerequisites](https://v2.tauri.app/start/prerequisites/)). Windows MSVC builds use the bundled `rust-lld` linker out of the box.

```bash
deno install                 # install frontend dependencies
cargo tauri dev              # run full desktop app (use this, not the bare debug binary)
deno task build              # type-check + production frontend bundle
cargo tauri build            # build release installers
```

### Testing & Quality Gates

```bash
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cd ..

deno task build
deno task test:unit
npx playwright install chromium   # one-time setup before render check
deno task test:render             # stubs IPC and renders all 6 main views to catch blank screens
```

- A real-OSS end-to-end test is `#[ignore]`d by default. With OSS credentials configured, run it explicitly (it uses an isolated prefix and cleans up after itself):
  `cargo test --manifest-path src-tauri/Cargo.toml --lib e2e_custom_oss_flow -- --ignored --nocapture`
- If newly added icons render blank, regenerate the MDI icon subset (`scripts/generate_mdi_subset.py`, accepts `--css` and `--font`; run via `uv run --with fonttools --with brotli`).

### Databases & Key Configuration

`db_dir` derives all three SQLite files: `wallhaven_images.db`, `reddit_images.db`, and `custom_images.db`.

| Key | Default | Description |
|-----|---------|-------------|
| `wallhaven_save_dir` / `reddit_save_dir` | `~/Pictures/背景/wallhaven` / `.../reddit` | Original image folders for online sources |
| `custom_save_dir` | `~/Pictures/背景` | Collection folder (scan reads top level only, non-recursive) |
| `custom_oss_prefix` / `custom_auto_backup` | `custom-backup` / `true` | Collection OSS prefix and auto-backup toggle |
| `download_concurrency` / `request_timeout` | `6` / `30` | Download concurrency (1–100) and HTTP timeout in seconds (5–120) |
| `thumbnail_dpr` | `2` | Minimum thumbnail tier (1=240 / 2=480 / 3=720) |
| `proxy_url` | `""` | HTTP/HTTPS proxy, empty for direct connection |

Config file location: `%APPDATA%\rustwallhub\config.json` on Windows, `~/.config/rustwallhub/config.json` on Linux. Credentials stay on disk locally — never commit them.

### Linux Notes

- **Current wallpaper detection**: reads Noctalia v5/v4, awww/swww caches, and fallbacks. If undetectable, highlighting is simply omitted.
- **AppImage**: run with `chmod +x`. On missing FUSE, install `fuse2` or pass `--appimage-extract-and-run`. The app unsets the AppImage's forced `GDK_BACKEND=x11` so keyboard and IME input work properly on Wayland.
- **Desktop entry**: run `./rustwallhub_*.AppImage --install-desktop` (and `--uninstall-desktop` to remove).
- **Fractional scaling**: WebKitGTK (GTK3) lacks fractional scale support on compositors like niri; use **Settings → Appearance → UI Scale** (80%–200%) to compensate.
- **In-app updates**: require running from an AppImage (upgrade `.deb` via your package manager) stored in a user-writable directory such as `~/Applications`.
- **NVIDIA proprietary driver**: automatically applies `__NV_DISABLE_EXPLICIT_SYNC=1` on Wayland or `WEBKIT_DISABLE_DMABUF_RENDERER=1` on X11 without overriding variables you set yourself.

### Structure & Releases

```
src/                 Vue 3 + Vuetify 4 frontend (views, components, stores, utils)
src-tauri/src/       Rust backend (commands/custom.rs, db/ storage & caches, oss.rs, thumbnail.rs)
scripts/             MDI icon subset generator and self-hosted font fetcher
.github/workflows/   ci.yml (full gates) and release.yml (multi-OS signed builds + latest.json)
```

Bump the version together in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml`, and `package.json`, then push a `v*` tag. `.github/workflows/release.yml` (nightly toolchain) builds **Windows (NSIS `.exe` / `.msi`)** and **Ubuntu 24.04 (`.deb` / `.AppImage`)**, signs artifacts, publishes the GitHub Release, and updates `latest.json` for in-app updates.

---

**License**: MIT
