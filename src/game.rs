use crate::config::WineSettings;
#[cfg(not(target_os = "windows"))]
use crate::wine::{WineTool, build_launch_env};
use eorzea_auth::SdoArea;
use std::path::PathBuf;
use tracing::{debug, error, info, instrument, warn};

fn mask_sensitive(value: &str) -> String {
    if value.len() <= 8 {
        "***".to_string()
    } else {
        format!("{}***{}", &value[..4], &value[value.len() - 4..])
    }
}

/// 游戏启动配置。
#[derive(Debug, Clone)]
pub struct GameLaunchConfig {
    /// 游戏可执行文件路径（`ffxiv_dx11.exe` 的完整路径）。
    pub game_path: PathBuf,
    /// 登录获得的 session ID（`DEV.TestSID`）。
    pub session_id: String,
    /// SDO 账号 ID（`XL.SndaId`）。
    pub snda_id: String,
    /// 选中的大区信息。
    pub area: SdoArea,
    /// 所有可用大区列表（用于构建 `XL.LobbyHosts`）。
    pub areas: Vec<SdoArea>,
    /// 最大资料片等级（国服固定为 1）。
    pub max_expansion: i32,
    /// DC 跨服传送端口（`XL.DcTraveler`）。
    pub dc_travel_port: Option<i32>,
    /// 是否重置配置（`resetConfig`，通常为 0）。
    pub reset_config: i32,
    /// 额外启动参数。
    pub additional_args: String,
    /// Injector 启动配置（兼容字段名）；None 表示原版 DLL + shim 途径。
    pub dalamud: Option<DalamudLaunchConfig>,
}

/// Dalamud 启动配置（启用时由 Injector 创建游戏进程）。
#[derive(Debug, Clone)]
pub struct DalamudLaunchConfig {
    /// 只执行 ArgFixer，不加载游戏内 Dalamud。
    pub without_dalamud: bool,
    /// Injector 可执行文件路径（`Hooks/<AssemblyVersion>/Dalamud.Injector.exe`，Unix 路径）。
    pub injector_exe: PathBuf,
    /// 发行目录（Injector 工作目录）。
    pub install_dir: PathBuf,
    /// `dalamudConfig.json` 路径。
    pub config_path: PathBuf,
    /// Dalamud 日志路径。
    pub log_path: PathBuf,
    /// 插件目录。
    pub plugin_dir: PathBuf,
    /// assets 目录。
    pub asset_dir: PathBuf,
    /// Windows x64 .NET runtime 根目录（`host/fxr`、`shared/...`）。
    ///
    /// `None` 表示未托管 runtime，此时不设置 `DALAMUD_RUNTIME`。
    pub runtime_dir: Option<PathBuf>,
    /// 加载方式（entrypoint / inject）。
    pub load_method: crate::dalamud::model::DalamudLoadMethod,
    pub delay_initialize_ms: u32,
    pub no_plugins: bool,
    pub no_third_party_plugins: bool,
}

/// 游戏启动结果。
#[derive(Debug)]
pub struct GameLaunchResult {
    /// 启动的子进程（direct 模式为游戏进程；Injector 模式为 Injector 进程）。
    pub child: std::process::Child,
    /// 完整的启动命令行。
    pub command: String,
    /// wine/游戏输出日志文件路径（如有）。
    pub log_path: Option<PathBuf>,
    /// 游戏进程 PID（Injector 模式由 Injector 报告；direct 模式为 child.pid()。
    /// 非 Windows 上为 Wine PID，Windows 上为原生 PID）。
    pub wine_pid: Option<u32>,
}

impl GameLaunchResult {
    /// 通过 Injector 启动时，子进程是 Injector，游戏 PID 由它报告。
    pub fn game_pid(&self) -> u32 {
        self.wine_pid.unwrap_or_else(|| self.child.id())
    }
}

/// 默认游戏运行日志路径：`~/.eorzea/logs/game-{unix_ts}.log`。
pub fn default_game_log_path() -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dirs::home_dir()
        .map(|h| h.join(format!(".eorzea/logs/game-{ts}.log")))
        .unwrap_or_else(|| PathBuf::from(format!("game-{ts}.log")))
}

/// 构建国服启动参数列表（**逐参数**，不经过 shell 字符串拆分）。
///
/// 参考 C# `SdoLauncher.LaunchGameSdo()` 的参数构造方式。
#[instrument(skip(config))]
pub fn build_sdo_launch_args_vec(config: &GameLaunchConfig) -> Vec<String> {
    let mut args = vec![
        format!("-AppID={}", 100001900),
        format!("-AreaID={}", config.area.area_id),
        format!("Dev.LobbyHost01={}", config.area.area_lobby),
        "Dev.LobbyPort01=54994".to_string(),
        format!("Dev.GMServerHost={}", config.area.area_gm),
        format!("Dev.SaveDataBankHost={}", config.area.area_config_upload),
        format!("resetConfig={}", config.reset_config),
        format!("DEV.MaxEntitledExpansionID={}", config.max_expansion),
        format!("DEV.TestSID={}", config.session_id),
        format!("XL.SndaId={}", config.snda_id),
        // C# MainPage 传 areasInfo=""（空），游戏从服务器获取服务器列表
        "XL.LobbyHosts=".to_string(),
        // C# 总是传 XL.DcTraveler（无 DC 传送时为 0）
        format!("XL.DcTraveler={}", config.dc_travel_port.unwrap_or(0)),
    ];

    if !config.additional_args.is_empty() {
        args.extend(parse_additional_args(&config.additional_args));
    }

    args
}

/// 构建国服启动参数字符串（仅用于展示/兼容旧调用方；启动请使用 [`build_sdo_launch_args_vec`]）。
#[instrument(skip(config))]
pub fn build_sdo_launch_args(config: &GameLaunchConfig) -> String {
    let result = build_sdo_launch_args_vec(config).join(" ");
    let masked = result
        .replace(&config.session_id, &mask_sensitive(&config.session_id))
        .replace(&config.snda_id, &mask_sensitive(&config.snda_id));
    debug!("constructed launch args: {}", masked);

    result
}

/// 把 additional_args 拆成 argv，支持单/双引号和反斜杠转义。
///
/// 游戏参数值可能包含空格（如路径），不能用 `split_whitespace()`。
fn parse_additional_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut token_started = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    match chars.peek().copied() {
                        Some(next) if next == '"' || next == '\\' => {
                            current.push(next);
                            chars.next();
                        }
                        _ => current.push(c),
                    }
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    token_started = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                    token_started = true;
                }
                c if c.is_whitespace() => {
                    if token_started {
                        out.push(std::mem::take(&mut current));
                        token_started = false;
                    }
                }
                _ => {
                    current.push(c);
                    token_started = true;
                }
            },
        }
    }
    if token_started {
        out.push(current);
    }
    out
}

#[cfg(test)]
fn build_lobby_hosts(areas: &[SdoArea]) -> String {
    areas
        .iter()
        .map(|a| format!("{}:54994", a.area_lobby))
        .collect::<Vec<_>>()
        .join("|")
}

/// 准备原版 + shim 登录途径（兼容入口）；Injector 途径不应调用此函数。
#[instrument]
pub async fn ensure_login_entry(game_path: &std::path::Path) -> Result<(), GameLaunchError> {
    let game_root = game_path
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or_else(|| std::path::Path::new("."));
    crate::sdo_entry::prepare(game_root, |_, _| {}).await?;
    Ok(())
}

/// 启动游戏进程。
///
/// macOS/Linux 通过 Wine 运行，Windows 直接运行。
/// `wine` 参数决定使用哪个 Wine（及 prefix、esync/fsync、DXVK 等设置）。
#[instrument(skip_all)]
pub async fn launch_game(
    config: &GameLaunchConfig,
    wine: &WineSettings,
    mut on_step: impl FnMut(String),
) -> Result<GameLaunchResult, GameLaunchError> {
    // 低频阶段逐条交给调用端，阻塞 worker 不持有 UI 或终端的回调。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let work = prepare_and_spawn(config, wine, move |label| {
        info!("{label}");
        let _ = tx.send(label.to_owned());
    });
    let forward = async {
        while let Some(label) = rx.recv().await {
            on_step(label);
        }
    };
    let (result, ()) = tokio::join!(work, forward);
    result
}

async fn prepare_and_spawn(
    config: &GameLaunchConfig,
    wine: &WineSettings,
    step: impl Fn(&str) + Clone + Send + 'static,
) -> Result<GameLaunchResult, GameLaunchError> {
    info!(
        game_path = %config.game_path.display(),
        wine_type = ?wine.startup_type,
        "launching game"
    );

    #[cfg(not(target_os = "windows"))]
    validate_wine_game_path(&config.game_path)?;

    let game_root = config.game_path.parent().and_then(|p| p.parent());
    if game_root.is_some_and(crate::game_files::update::has_pending_update) {
        return Err(GameLaunchError::UpdateInProgress);
    }

    // Injector 的 ArgFixer 不加载 SDO DLL，不应部署或要求另一条途径的文件。
    if config.dalamud.is_none() {
        step("检查盛趣登录 DLL");
        let root = config
            .game_path
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf();
        crate::blocking::run(move || crate::sdo_entry::validate_installation(&root)).await??;
    }

    #[cfg(not(target_os = "windows"))]
    let tool = {
        step("查找 Wine 运行环境");
        let tool = WineTool::resolve(wine, step.clone()).await.map_err(|e| {
            error!(error = %e, "failed to resolve Wine");
            GameLaunchError::Wine(format!("{e}"))
        })?;
        let report = step.clone();
        let tool = crate::blocking::run(move || {
            report("检测 Wine 版本");
            let version = tool.probe().map_err(|e| {
                error!(error = %e, "wine probe failed");
                GameLaunchError::Wine(format!("wine probe failed: {e}"))
            })?;
            info!(%version, path = %tool.wine64_path.display(), prefix = %tool.prefix_path.display(), "Wine 检测完成");
            report(if tool.prefix_path.exists() { "检查 Wine prefix" } else { "初始化 Wine prefix" });
            tool.ensure_prefix()
                .map_err(|e| GameLaunchError::Wine(format!("Wine prefix setup failed: {e}")))?;
            Ok::<_, GameLaunchError>(tool)
        })
        .await??;
        if wine.dxvk.enabled {
            tool.ensure_dxvk(&wine.dxvk, step.clone())
                .await
                .map_err(|e| {
                    error!(error = %e, "DXVK setup failed");
                    GameLaunchError::Wine(format!("DXVK setup failed: {e}"))
                })?;
            info!("DXVK 已就绪");
        }
        tool
    };

    let config = config.clone();
    #[cfg(not(target_os = "windows"))]
    let wine = wine.clone();
    crate::blocking::run(move || {
        spawn_game(
            &config,
            #[cfg(not(target_os = "windows"))]
            &wine,
            #[cfg(not(target_os = "windows"))]
            tool,
            step,
        )
    })
    .await?
}

/// 包含 prefix 初始化、winepath 和 Injector 结果等待，只能在阻塞 worker 中调用。
fn spawn_game(
    config: &GameLaunchConfig,
    #[cfg(not(target_os = "windows"))] wine: &WineSettings,
    #[cfg(not(target_os = "windows"))] tool: WineTool,
    step: impl Fn(&str),
) -> Result<GameLaunchResult, GameLaunchError> {
    let args = build_sdo_launch_args(config);
    let arg_list = build_sdo_launch_args_vec(config);
    let game_path = &config.game_path;
    let working_dir = game_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let log_path = default_game_log_path();

    info!(working_dir = %working_dir.display(), "determined working directory");

    let masked_args = args
        .replace(&config.session_id, &mask_sensitive(&config.session_id))
        .replace(&config.snda_id, &mask_sensitive(&config.snda_id));
    info!(command = %format!("{} {}", game_path.display(), masked_args), "full launch command");

    #[cfg(target_os = "windows")]
    {
        // 启用 Dalamud → 通过原生 Injector 创建游戏；否则直接运行。
        // 对应 C# WindowsDalamudRunner：路径直接传递，无需 winepath 转换。
        if let Some(d) = &config.dalamud {
            // Injector 会在 game 进程内创建这些目录；但插件/配置目录缺失会导致
            // 部分版本直接失败，这里预先创建，避免首启报错难以排查。
            for dir in [
                d.config_path.parent(),
                d.log_path.parent(),
                Some(d.plugin_dir.as_path()),
                Some(d.asset_dir.as_path()),
            ]
            .into_iter()
            .flatten()
            {
                std::fs::create_dir_all(dir).map_err(GameLaunchError::Io)?;
            }

            // 托管了 Windows .NET runtime 时设置 DALAMUD_RUNTIME 与 DOTNET_ROOT，
            // 让 Injector.exe 的 .NET apphost 直接找到 hostfxr。原生路径直接传递。
            let mut env: Vec<(String, String)> = Vec::new();
            if let Some(runtime_dir) = &d.runtime_dir {
                let runtime_win = runtime_dir.to_string_lossy().to_string();
                env.push(("DALAMUD_RUNTIME".to_string(), runtime_win.clone()));
                env.push(("DOTNET_ROOT".to_string(), runtime_win));
            }

            let start = crate::dalamud::model::DalamudStartInfo {
                game_path: game_path.to_string_lossy().to_string(),
                working_directory: d.install_dir.to_string_lossy().to_string(),
                configuration_path: d.config_path.to_string_lossy().to_string(),
                logging_path: d.log_path.to_string_lossy().to_string(),
                plugin_directory: d.plugin_dir.to_string_lossy().to_string(),
                asset_directory: d.asset_dir.to_string_lossy().to_string(),
                client_language: 4,
                delay_initialize_ms: d.delay_initialize_ms,
                no_plugins: d.no_plugins,
                no_third_party_plugins: d.no_third_party_plugins,
            };
            step("启动 Dalamud Injector");
            let launch = crate::dalamud::runner::launch_through_injector_native(
                &d.injector_exe,
                &start,
                d.load_method,
                &arg_list,
                d.without_dalamud,
                &env,
                || step("等待 Injector 返回游戏 PID"),
            )
            .map_err(|e| {
                error!(error = %e, "failed to launch through Dalamud Injector");
                GameLaunchError::Dalamud(e.to_string())
            })?;

            info!(
                game_pid = launch.wine_pid,
                "game spawned through Dalamud Injector"
            );
            return Ok(GameLaunchResult {
                child: launch.injector,
                command: format!("{} {}", d.injector_exe.display(), args),
                log_path: Some(log_path),
                wine_pid: Some(launch.wine_pid),
            });
        }

        let mut cmd = std::process::Command::new(game_path);
        cmd.args(&arg_list).current_dir(working_dir);
        redirect_to_log(&mut cmd, &log_path);
        step("创建游戏进程");
        let child = cmd.spawn().map_err(|e| {
            error!(error = %e, "failed to spawn game process");
            GameLaunchError::Io(e)
        })?;

        let pid = child.id();
        info!(pid, "game process spawned");

        Ok(GameLaunchResult {
            child,
            command: format!("{} {}", game_path.display(), args),
            log_path: Some(log_path),
            wine_pid: Some(pid),
        })
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut env = build_launch_env(wine, &tool);

        // 启用 Dalamud → 通过 Injector 创建游戏；否则直接 wine 运行
        if let Some(d) = &config.dalamud {
            step("用 winepath 转换游戏和 Injector 路径");
            // Injector 会在 game 进程内创建这些目录；但插件/配置目录缺失会导致
            // 部分版本直接失败，这里预先创建，避免首启报错难以排查。
            for dir in [
                d.config_path.parent(),
                d.log_path.parent(),
                Some(d.plugin_dir.as_path()),
                Some(d.asset_dir.as_path()),
            ]
            .into_iter()
            .flatten()
            {
                std::fs::create_dir_all(dir).map_err(GameLaunchError::Io)?;
            }

            let mut paths = vec![
                game_path.as_path(),
                &d.install_dir,
                &d.config_path,
                &d.log_path,
                &d.plugin_dir,
                &d.asset_dir,
            ];
            paths.extend(d.runtime_dir.as_deref());
            let converted = crate::dalamud::runner::convert_paths(&tool, &paths)
                .map_err(|e| GameLaunchError::Wine(e.to_string()))?;
            let [
                game,
                working,
                config_path,
                log,
                plugins,
                assets,
                runtime @ ..,
            ] = converted.as_slice()
            else {
                return Err(GameLaunchError::Wine("missing winepath output".into()));
            };

            // 可选的 runtime 位于末尾，覆盖自定义环境中的同名项。
            if let [runtime_win] = runtime {
                env.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("DALAMUD_RUNTIME")
                        && !k.eq_ignore_ascii_case("DOTNET_ROOT")
                });
                env.push(("DALAMUD_RUNTIME".to_string(), runtime_win.clone()));
                // 让 Injector.exe 的 .NET apphost 直接找到 hostfxr，不依赖 wine-mono。
                env.push(("DOTNET_ROOT".to_string(), runtime_win.clone()));
            }

            let start = crate::dalamud::model::DalamudStartInfo {
                game_path: game.clone(),
                working_directory: working.clone(),
                configuration_path: config_path.clone(),
                logging_path: log.clone(),
                plugin_directory: plugins.clone(),
                asset_directory: assets.clone(),
                client_language: 4,
                delay_initialize_ms: d.delay_initialize_ms,
                no_plugins: d.no_plugins,
                no_third_party_plugins: d.no_third_party_plugins,
            };
            step("启动 Dalamud Injector");
            let launch = crate::dalamud::runner::launch_through_injector(
                &tool,
                &d.injector_exe,
                &start,
                d.load_method,
                &arg_list,
                d.without_dalamud,
                &env,
                || step("等待 Injector 返回游戏 PID"),
            )
            .map_err(|e| {
                error!(error = %e, "failed to launch through Dalamud Injector");
                GameLaunchError::Dalamud(e.to_string())
            })?;

            info!(
                wine_pid = launch.wine_pid,
                "game spawned through Dalamud Injector"
            );
            return Ok(GameLaunchResult {
                child: launch.injector,
                command: format!("{:?} {:?} {}", tool.wine64_path, d.injector_exe, args),
                log_path: Some(log_path),
                wine_pid: Some(launch.wine_pid),
            });
        }

        step("通过 Wine 创建游戏进程");
        let child = tool
            .run(game_path, &arg_list, working_dir, &env, Some(&log_path))
            .map_err(|e| {
                error!(error = %e, "failed to run game through Wine");
                GameLaunchError::Io(e)
            })?;

        let pid = child.id();
        info!(pid, "game process spawned through Wine");

        Ok(GameLaunchResult {
            child,
            command: format!("{:?} {:?} {}", tool.wine64_path, game_path, args),
            log_path: Some(log_path),
            wine_pid: Some(pid),
        })
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn validate_wine_game_path(path: &std::path::Path) -> Result<(), GameLaunchError> {
    if path.to_string_lossy().is_ascii() {
        return Ok(());
    }

    Err(GameLaunchError::UnsupportedWinePath(path.to_path_buf()))
}

#[derive(Debug, thiserror::Error)]
pub enum GameLaunchError {
    #[error("SDO 登录入口未就绪：{0}")]
    LoginEntry(#[from] crate::sdo_entry::EntryError),
    #[error("游戏有未完成的更新，请先恢复并完成补丁应用")]
    UpdateInProgress,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Wine error: {0}")]
    Wine(String),
    #[error("Dalamud error: {0}")]
    Dalamud(String),
    #[error(
        "Wine game path contains non-ASCII characters: {0}. Move the game to an ASCII-only path"
    )]
    UnsupportedWinePath(PathBuf),
}

#[cfg(test)]
pub(crate) fn mock_injector_config(root: &std::path::Path) -> DalamudLaunchConfig {
    DalamudLaunchConfig {
        without_dalamud: true,
        injector_exe: root.join("not-installed/injector.exe"),
        install_dir: root.join("not-installed"),
        config_path: root.join("dalamud.json"),
        log_path: root.join("dalamud.log"),
        plugin_dir: root.join("plugins"),
        asset_dir: root.join("assets"),
        runtime_dir: None,
        load_method: crate::dalamud::model::DalamudLoadMethod::EntryPoint,
        delay_initialize_ms: 0,
        no_plugins: true,
        no_third_party_plugins: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_area(id: &str, name: &str, lobby: &str, gm: &str, config: &str) -> SdoArea {
        SdoArea {
            area_id: id.to_string(),
            area_stat: 1,
            area_order: 1,
            area_name: name.to_string(),
            area_type: 1,
            area_lobby: lobby.to_string(),
            area_gm: gm.to_string(),
            area_patch: format!("patch{}", lobby),
            area_config_upload: config.to_string(),
        }
    }

    /// 假 Wine 必须等调用线程放行；同步等待回到 UI 线程会让此测试失败。
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn launch_keeps_executor_responsive_during_wine_probe() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("xlrs-launch-worker-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sdo/sdologin")).unwrap();
        std::fs::write(dir.join("sdo/sdologin/sdologinentry64.dll"), b"ottercorp").unwrap();
        let script = dir.join("wine64");
        std::fs::write(
            &script,
            r#"#!/bin/sh
: > "$0.started"
i=0
while [ ! -f "$0.release" ]; do
    i=$((i + 1))
    if [ "$i" -ge 200 ]; then exit 3; fi
    sleep 0.01
done
exit 2
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let area = make_area("1", "test", "lobby", "gm", "config");
        let config = GameLaunchConfig {
            game_path: dir.join("game/ffxiv_dx11.exe"),
            session_id: "ticket123".into(),
            snda_id: "snda456".into(),
            areas: vec![area.clone()],
            area,
            max_expansion: 1,
            dc_travel_port: None,
            reset_config: 0,
            additional_args: String::new(),
            dalamud: Some(mock_injector_config(&dir)),
        };
        let wine = WineSettings {
            startup_type: crate::config::WineStartupType::Custom,
            custom_path: Some(script),
            ..Default::default()
        };
        let ui = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !dir.join("wine64.started").exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::fs::write(dir.join("wine64.release"), b"")
                    .await
                    .unwrap();
            })
            .await
            .unwrap();
        };
        let mut steps = Vec::new();
        let (result, ()) = tokio::join!(launch_game(&config, &wine, |label| steps.push(label)), ui);
        assert_eq!(steps, ["查找 Wine 运行环境", "检测 Wine 版本"]);
        let _ = std::fs::remove_dir_all(&dir);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("exit status: 2"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn launch_reports_injector_steps_in_order() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let script = root.join("wine64");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
    --version) echo wine-test ;;
    winepath)
        [ "$2" = --windows ] || exit 2
        echo "$#" >> "$WINEPREFIX/calls"
        shift 2
        printf 'Z:%s\n' "$@"
        ;;
    */injector.exe)
        [ "$4" = "--game=Z:$WINEPREFIX/game/ffxiv_dx11.exe" ] || exit 3
        [ "$9" = "--dalamud-asset-directory=Z:$WINEPREFIX/assets" ] || exit 4
        if [ -d "$WINEPREFIX/net runtime" ]; then
            [ "$DALAMUD_RUNTIME" = "Z:$WINEPREFIX/net runtime" ] || exit 5
            [ "$DOTNET_ROOT" = "$DALAMUD_RUNTIME" ] || exit 6
        fi
        echo '{"pid":4242}'
        ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(root.join("not-installed")).unwrap();
        std::fs::write(root.join("system.reg"), "#arch=win64").unwrap();
        let mut wine = WineSettings {
            startup_type: crate::config::WineStartupType::Custom,
            custom_path: Some(script),
            prefix: Some(root.to_owned()),
            ..Default::default()
        };
        wine.dxvk.enabled = false;
        let mut config = GameLaunchConfig {
            game_path: root.join("game/ffxiv_dx11.exe"),
            session_id: "ticket123".into(),
            snda_id: "snda456".into(),
            areas: vec![],
            area: make_area("1", "test", "lobby", "gm", "config"),
            max_expansion: 1,
            dc_travel_port: None,
            reset_config: 0,
            additional_args: String::new(),
            dalamud: Some(mock_injector_config(root)),
        };
        for runtime in [None, Some(root.join("net runtime"))] {
            if let Some(path) = &runtime {
                std::fs::create_dir(path).unwrap();
            }
            config.dalamud.as_mut().unwrap().runtime_dir = runtime;
            let mut steps = Vec::new();
            let mut result = launch_game(&config, &wine, |step| steps.push(step))
                .await
                .unwrap();
            result.child.wait().unwrap();
            assert_eq!(result.game_pid(), 4242);
            assert_eq!(
                steps,
                [
                    "查找 Wine 运行环境",
                    "检测 Wine 版本",
                    "检查 Wine prefix",
                    "用 winepath 转换游戏和 Injector 路径",
                    "启动 Dalamud Injector",
                    "等待 Injector 返回游戏 PID"
                ]
            );
        }
        // 每次启动只调用一次 winepath，两个固定参数后跟 6 或 7 条路径。
        assert_eq!(
            std::fs::read_to_string(root.join("calls")).unwrap(),
            "8\n9\n"
        );
    }

    #[test]
    fn test_build_sdo_launch_args() {
        let area = make_area(
            "1",
            "陆行鸟",
            "ffxivlobby01.ff14.sdo.com",
            "ffxivgm01.ff14.sdo.com",
            "ffxivsdb01.ff14.sdo.com",
        );
        let areas = vec![area.clone()];

        let config = GameLaunchConfig {
            game_path: PathBuf::from("/path/to/ffxiv_dx11.exe"),
            session_id: "ticket123".to_string(),
            snda_id: "snda456".to_string(),
            area,
            areas,
            max_expansion: 1,
            dc_travel_port: Some(57001),
            reset_config: 0,
            additional_args: String::new(),
            dalamud: None,
        };

        let args = build_sdo_launch_args(&config);

        assert!(args.contains("-AppID=100001900"));
        assert!(args.contains("-AreaID=1"));
        assert!(args.contains("DEV.TestSID=ticket123"));
        assert!(args.contains("XL.SndaId=snda456"));
        assert!(args.contains("XL.DcTraveler=57001"));
        assert!(args.contains("Dev.LobbyHost01=ffxivlobby01.ff14.sdo.com"));
        // C# MainPage 传 areasInfo=""（空），对齐后不携带服务器列表
        assert!(args.contains("XL.LobbyHosts="));
    }

    #[test]
    fn test_parse_additional_args_preserves_quoted_spaces() {
        assert_eq!(
            parse_additional_args("-foo=bar -path=\"C:\\Games\\FFXIV\\game\" --opt='a b'"),
            vec!["-foo=bar", "-path=C:\\Games\\FFXIV\\game", "--opt=a b"]
        );
        assert!(parse_additional_args("").is_empty());
    }

    #[test]
    fn test_build_lobby_hosts() {
        let areas = vec![
            make_area("1", "A", "lobby1.sdo.com", "gm1.sdo.com", "cfg1.sdo.com"),
            make_area("6", "B", "lobby5.sdo.com", "gm5.sdo.com", "cfg5.sdo.com"),
        ];
        let hosts = build_lobby_hosts(&areas);
        assert_eq!(hosts, "lobby1.sdo.com:54994|lobby5.sdo.com:54994");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_validate_wine_game_path() {
        assert!(
            validate_wine_game_path(std::path::Path::new(
                "/home/user/Games/ffxiv/game/ffxiv_dx11.exe"
            ))
            .is_ok()
        );
        assert!(
            validate_wine_game_path(std::path::Path::new(
                "/home/user/Games/最终幻想XIV/game/ffxiv_dx11.exe"
            ))
            .is_err()
        );
    }
}

/// 将命令的 stdout/stderr 重定向到日志文件（Windows 直启分支用）。
#[cfg(target_os = "windows")]
fn redirect_to_log(cmd: &mut std::process::Command, log_path: &PathBuf) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(file) = std::fs::File::create(log_path) {
        if let Ok(err_file) = file.try_clone() {
            cmd.stdout(std::process::Stdio::from(file));
            cmd.stderr(std::process::Stdio::from(err_file));
        }
    }
}
