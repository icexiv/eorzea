# Wine / Prefix / DXVK

本文档讲解 eorzea 在 Linux/macOS 下运行游戏的 Wine 层：Wine 解析、prefix 管理、DXVK、环境变量与日志。配置字段见 [`config.md`](config.md)，NixOS 特殊处理见 [`notes/nixos.md`](notes/nixos.md)。

## Wine 解析（`WineTool::resolve`）

由 `startup_type` 决定使用哪个 Wine：

| `startup_type` | 行为 |
|----------------|------|
| `auto`（默认） | 依次尝试：`custom_path` → XIVLauncher 托管（`~/.xlcore/beta/wine/bin/wine64`）→ 系统 wine（PATH 中 `wine64`，回退 `wine`）→ 自动下载 |
| `managed` | XIVLauncher 托管路径 → 本项目已下载的（`~/.eorzea/tools/wine/bin/wine64`）→ 下载 |
| `custom` | 使用 `custom_path`（必须是 wine 可执行文件，或含 `wine64`/`wine` 的目录/`bin` 目录） |
| `system` | 只用 PATH 中的系统 wine，找不到则报错 |

自动下载的 Wine 来自 CN 镜像（Linux 为 `wine-xiv-staging-fsync`，macOS 为 xom 构建），解压到 `~/.eorzea/tools/wine/`。

macOS 前置条件：xom wine 为 x86_64 构建，Apple Silicon 需安装 Rosetta 2（`softwareupdate --install-rosetta`）。启用 Dalamud 不需要额外安装 `p7zip`：release 的 `.7z` 由内置的纯 Rust 解压负责。

解析完成后会执行一次 `wine64 --version` 探针（probe），提前暴露不可执行/版本不对的问题。

## Prefix 管理

- 默认 prefix 为 `~/.eorzea/prefix`，可用配置项 `prefix` 覆盖。
- 每次启动前 `ensure_prefix()`：
  - prefix 不存在 → 用 `WINEARCH=win64` 执行 `wineboot --init` 创建（设 `WINEDLLOVERRIDES=mscoree=n` 屏蔽 wine-mono 弹窗，Dalamud 使用自己托管的 .NET runtime），随后运行 `cmd /c dir %userprofile%/Documents` 强制初始化完成（对齐 C# `EnsurePrefix()`；否则后台 services 未就绪时经 Dalamud Injector 启动会失败）；
  - 已存在 → 读取 `system.reg` 头部的 `#arch=` 行判断架构，是 `win32` 或无法识别时**删除重建**为 64 位。
- FFXIV 与 Dalamud 都要求 64 位环境，因此架构检查是强制的。

## DXVK

FFXIV 是 DX11 游戏，wined3d 渲染错误且性能差，DXVK 默认开启（`dxvk.enabled = true`）。

Linux 在设置页的 Wine 区域选择 DXVK 版本，保存后下次启动生效。也可以使用 `eoz config set dxvk.provider gplasync` 切换，使用 `eoz config set dxvk.provider async` 回退。请先退出使用同一 prefix 的游戏。

| 平台 | `provider` | `version` | 来源 |
|---|---|---|---|
| Linux 默认 | `async` | `1.10.1` | CN 镜像 |
| Linux | `gplasync` | `3.0-1` | Ph42oN / GitLab |
| Linux | `upstream` | `3.0` | doitsujin / GitHub |
| macOS 默认 | `async` | `1.10.3-20230507` | CN 镜像的 macOS repack |

每个来源当前各有一个受支持的版本。手工修改 TOML 时可省略 `version`，也可以显式固定版本。CLI 切换或移除 provider 时会清除旧版本号。

```toml
[dxvk]
enabled = true
provider = "gplasync"
version = "3.0-1"
```

- 启动器先初始化或检查 win64 prefix，再按所选版本逐个校验 DLL 的 SHA-256。文件正确就直接复用，仅在需要时更新 prefix 根目录的 `.dxvk-installed`。
- 切换版本、文件丢失或被 wineboot 覆盖时，优先从 `~/.eorzea/tools/dxvk/<发布包名>/` 修复。缓存缺失或校验失败时重新下载，核对归档 SHA-256 后解压，再校验 DLL。下载或校验失败会中止启动。
- x64 文件部署到 `drive_c/windows/system32`，x32 部署到 `drive_c/windows/syswow64`。Linux 管理 d3d9、d3d10core、d3d11 和 dxgi，macOS 管理 d3d10core 和 d3d11。关闭 DXVK 会跳过部署，保留缓存与已安装文件。
- 与 DLL override 的关系：`dxvk.enabled = true` 时 `WINEDLLOVERRIDES` 中 `d3d9,d3d11,d3d10core,dxgi=n`（native，指 DXVK）；`= false` 时为 `=b`（builtin，回退 wined3d）。macOS 只覆盖 `d3d11` 且 `dxgi=n,b`。

## 环境变量（`build_launch_env`）

启动游戏进程时设置（对齐 C# `CompatibilityTools.RunInPrefix`）：

| 变量 | 值 / 来源 |
|------|-----------|
| `WINEPREFIX` | 解析后的 prefix 路径 |
| `WINEARCH` | `win64` |
| `WINEDLLOVERRIDES` | `msquic=,mscoree=n,b;d3d9,d3d11,d3d10core,dxgi=n`（DXVK 开；macOS 略有不同） |
| `WINEESYNC` / `WINEFSYNC` / `WINEMSYNC` | `esync` / `fsync` / `msync` 开启时为 `1`（msync 仅 macOS） |
| `WINEDEBUG` | `debug_vars` 配置（如 `+seh`、`-all`） |
| `DXVK_STATE_CACHE_PATH`（1.x）或 `DXVK_SHADER_CACHE_PATH`（3.0） / `DXVK_CONFIG_FILE` | `C:\` / `C:\ffxiv_dx11.conf`（DXVK 开启时） |
| `DXVK_HUD` / `DXVK_FRAME_RATE` | `dxvk.hud` / `dxvk.frame_limit` 配置 |
| `LD_PRELOAD` | `gamemode` 开启时追加 `libgamemodeauto.so.0`（仅 Linux；macOS 忽略并告警） |
| `XL_WINEONLINUX` / `XL_WINEONMAC` | `true`（平台标记，供 Dalamud 等识别） |

`config.toml` 的 `[env]` 表（`env.FOO = "bar"`）在最后应用，可覆盖以上任意项。启用 Dalamud 且托管了 .NET runtime 时，还会设置 `DALAMUD_RUNTIME` 与 `DOTNET_ROOT`（经 `winepath` 转换的 Windows 路径）。

## 日志

- 每次启动的 wine/游戏输出重定向到 `~/.eorzea/logs/game-{unix_ts}.log`，不污染终端；CLI 启动成功后会打印该路径。
- 登录完成后，GUI 日志按时间记录各阶段，CLI 交互模式显示每一步耗时。缓存和下载阶段只在需要时出现。看到“等待 Injector 返回游戏 PID”表示 Injector 进程已创建，仍在等待它确认游戏进程。
- 启动器自身的结构化日志走 `tracing`：CLI 默认显示警告和错误，`-v` 开启 info 级，可用 `RUST_LOG=debug eoz launch` 看全部细节（wine 解析、prefix 检查、DXVK 复制等）。

## 故障排查

- **游戏内报 5003「帐号认证发生了错误」**：游戏路径含非 ASCII 字符（启动前有预检，会直接拒绝）；或 `sdo/sdologin/sdologinentry64.dll` 不是 ottercorp 修改版（启动时会自动下载替换，原版备份为 `sdologinentry64.sdo.dll`）。
- **`import_dll Library dxgi.dll not found` / Dalamud.Boot 加载失败**：prefix 里的 DXVK 被 wineboot 覆盖回了 builtin。重新启动会自动校验和修复。若仍失败，检查日志里的下载、校验和文件权限错误。
- **prefix 每次启动都重建**（反复出现 `configuration in prefix is being updated`）：检查 `system.reg` 头部是否有 `#arch=win64`；此问题已在 `detect_prefix_arch` 改为扫描头部多行后修复。
- **系统 wine 不可用（NixOS 等）**：见 [`notes/nixos.md`](notes/nixos.md) 的系统 wine / nix-ld / steam-run 三条路径。
- **想看 wine 内部日志**：`eoz config set debug_vars "+seh"`（或 `-all` 之外的任意 channel），输出在游戏日志文件中。
