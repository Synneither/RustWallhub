//! Settings & stats commands: get_config, save_settings, get_stats, check_update.

use crate::config::AppConfig;
use crate::db;
use crate::error::AppError;
use crate::state::{rebuild_http_client, AppState};
use serde::Serialize;
use tauri::Emitter;
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize)]
pub struct StatsResponse {
    pub wallhaven: db::DbStats,
    pub reddit: db::DbStats,
    pub custom: db::DbStats,
}

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub has_update: bool,
    pub version: String,
    pub current_version: String,
    pub body: Option<String>,
    pub date: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct UpdateProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

#[derive(Serialize)]
pub struct DatabaseStatus {
    pub wallhaven_exists: bool,
    pub reddit_exists: bool,
    pub wallhaven_path: String,
    pub reddit_path: String,
    pub custom_exists: bool,
    pub custom_path: String,
}

/// 检查数据库文件是否存在（不创建任何文件）
#[tauri::command]
pub async fn check_databases(
    state: tauri::State<'_, AppState>,
) -> Result<DatabaseStatus, AppError> {
    let config = crate::state::load_config(&state)?;
    let wh = config.wallhaven_db_path.clone();
    let rd = config.reddit_db_path.clone();
    let cu = config.custom_db_path.clone();
    let status = DatabaseStatus {
        wallhaven_exists: db::db_exists(&wh),
        reddit_exists: db::db_exists(&rd),
        wallhaven_path: wh,
        reddit_path: rd,
        custom_exists: db::db_exists(&cu),
        custom_path: cu,
    };
    log::info!("[CMD] check_databases: {:?}", status.wallhaven_exists);
    Ok(status)
}

/// 显式创建缺失的数据库（用户确认后调用）
#[tauri::command]
pub async fn init_databases(state: tauri::State<'_, AppState>) -> Result<Vec<String>, AppError> {
    let config = crate::state::load_config(&state)?;
    let mut created = Vec::new();
    if !db::db_exists(&config.wallhaven_db_path) {
        db::init_wallhaven_db(&config.wallhaven_db_path)?;
        created.push("wallhaven".into());
    }
    if !db::db_exists(&config.reddit_db_path) {
        db::init_reddit_db(&config.reddit_db_path)?;
        created.push("reddit".into());
    }
    log::info!("[CMD] init_databases created: {:?}", created);
    Ok(created)
}

#[tauri::command]
pub async fn get_config(state: tauri::State<'_, AppState>) -> Result<AppConfig, AppError> {
    log::info!("[CMD] get_config called");
    let result = crate::state::load_config(&state);
    log::info!(
        "[CMD] get_config {}",
        if result.is_ok() { "ok" } else { "failed" }
    );
    // load_config 返回共享的 Arc，这里解引用出 AppConfig 给前端序列化。
    result.map(|config| (*config).clone())
}

#[tauri::command]
pub async fn save_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    config: AppConfig,
) -> Result<(), AppError> {
    log::info!("[CMD] save_settings called");
    if config.wallhaven_save_dir.is_empty() || config.reddit_save_dir.is_empty() {
        return Err(AppError::Config("保存目录不能为空".into()));
    }
    if config.db_dir.is_empty() {
        return Err(AppError::Config("数据库目录不能为空".into()));
    }
    if (config.download_concurrency as usize) < 1 || config.download_concurrency > 100 {
        return Err(AppError::Config("并发下载数超出范围 (1-100)".into()));
    }
    if config.request_timeout < 5 || config.request_timeout > 120 {
        return Err(AppError::Config("请求超时超出范围 (5-120 秒)".into()));
    }
    if config.thumbnail_dpr < 1 || config.thumbnail_dpr > 3 {
        return Err(AppError::Config("缩略图 DPR 超出范围 (1-3)".into()));
    }
    // 非有限值（NaN/∞）会让 webview 缩放级别落到未定义行为，先单独挡一次
    if !config.ui_zoom.is_finite() {
        return Err(AppError::Config("界面缩放必须是数字".into()));
    }
    if !(crate::config::UI_ZOOM_MIN..=crate::config::UI_ZOOM_MAX).contains(&config.ui_zoom) {
        return Err(AppError::Config(format!(
            "界面缩放超出范围 ({}-{})",
            crate::config::UI_ZOOM_MIN,
            crate::config::UI_ZOOM_MAX
        )));
    }
    let old_config = crate::state::load_config(&state)?;
    crate::state::save_config(&state, &config)?;
    if let Ok(mut cache) = state.file_cache.lock() {
        *cache = None;
    }
    // 数据库目录变化时，丢弃旧路径的缓存连接，避免连接指向旧文件。
    if old_config.wallhaven_db_path != config.wallhaven_db_path {
        crate::db::invalidate_stats(&old_config.wallhaven_db_path);
        crate::db::invalidate_connection(&old_config.wallhaven_db_path);
        crate::db::invalidate_connection(&config.wallhaven_db_path);
    }
    if old_config.reddit_db_path != config.reddit_db_path {
        crate::db::invalidate_stats(&old_config.reddit_db_path);
        crate::db::invalidate_connection(&old_config.reddit_db_path);
        crate::db::invalidate_connection(&config.reddit_db_path);
    }
    std::fs::create_dir_all(std::path::Path::new(&config.db_dir)).ok();
    // 保存目录可能刚被改到新位置，补一次 asset 协议授权，否则图库里的图会加载失败。
    crate::state::allow_config_asset_dirs(&app, &config);
    // 界面缩放立即生效（不必重启），边界与前端档位一致。
    crate::apply_ui_zoom(&app, config.ui_zoom);
    // 注意：这里不初始化数据库，由前端确认后调用 init_databases 显式创建
    rebuild_http_client(&state, config.request_timeout, &config.proxy_url)
        .map_err(AppError::Config)?;
    let _ = app.emit("settings-changed", ());
    log::info!("[CMD] save_settings done");
    Ok(())
}

#[tauri::command]
pub async fn get_stats(state: tauri::State<'_, AppState>) -> Result<StatsResponse, AppError> {
    log::info!("[CMD] get_stats called");
    let config = crate::state::load_config(&state)?;
    let wh_db_path = config.wallhaven_db_path.clone();
    let rd_db_path = config.reddit_db_path.clone();
    let wh_save_dir = config.wallhaven_save_dir.clone();
    let rd_save_dir = config.reddit_save_dir.clone();
    log::info!(
        "[CMD] get_stats: resolving db paths wh={}, rd={}",
        wh_db_path,
        rd_db_path
    );
    // 缺失统计会扫描保存目录，属于阻塞 IO；两个库并发执行且放在 spawn_blocking 中。
    let wh_handle =
        tokio::task::spawn_blocking(move || db::get_db_stats(&wh_db_path, &wh_save_dir));
    let rd_handle =
        tokio::task::spawn_blocking(move || db::get_db_stats(&rd_db_path, &rd_save_dir));
    // 收集库尚未建库时直接给 0，绝不调用 get_db_stats 触发 SQLite 静默建空文件。
    let cu_db_path = config.custom_db_path.clone();
    let cu_save_dir = config.custom_save_dir.clone();
    let cu_exists = db::db_exists(&cu_db_path);
    let cu_handle = tokio::task::spawn_blocking(move || {
        if !cu_exists {
            return Ok(db::DbStats {
                total: 0,
                love: 0,
                dislike: 0,
            });
        }
        db::get_db_stats(&cu_db_path, &cu_save_dir)
    });
    let wh_stats = wh_handle
        .await
        .map_err(|e| AppError::Other(format!("统计任务异常: {e}")))??;
    let rd_stats = rd_handle
        .await
        .map_err(|e| AppError::Other(format!("统计任务异常: {e}")))??;
    let cu_stats = cu_handle
        .await
        .map_err(|e| AppError::Other(format!("统计任务异常: {e}")))??;
    log::info!(
        "[CMD] get_stats: wh={:?}, rd={:?}, custom={:?}",
        wh_stats,
        rd_stats,
        cu_stats
    );
    Ok(StatsResponse {
        wallhaven: wh_stats,
        reddit: rd_stats,
        custom: cu_stats,
    })
}

async fn do_check_update(app: &tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    let updater = app
        .updater()
        .map_err(|e| format!("初始化 updater 失败: {e}"))?;
    let current_version = app.package_info().version.to_string();
    match updater
        .check()
        .await
        .map_err(|e| format!("检查更新失败: {e}"))?
    {
        Some(update) => Ok(Some(UpdateInfo {
            has_update: true,
            version: update.version,
            current_version,
            body: update.body,
            date: update.date.map(|d| d.to_string()),
        })),
        None => Ok(Some(UpdateInfo {
            has_update: false,
            version: current_version.clone(),
            current_version,
            body: None,
            date: None,
        })),
    }
}

#[tauri::command]
pub async fn check_update(app: tauri::AppHandle) -> Result<UpdateInfo, String> {
    log::info!("[CMD] check_update called");
    do_check_update(&app).await.map(|opt| {
        opt.unwrap_or_else(|| UpdateInfo {
            has_update: false,
            version: app.package_info().version.to_string(),
            current_version: app.package_info().version.to_string(),
            body: None,
            date: None,
        })
    })
}

/// 自动更新在 Linux 上有两个隐含前提，不满足时给可执行的中文提示，
/// 而不是把 updater 的英文报错原样抛给用户。
///
/// - 必须是从 AppImage 运行的（`APPIMAGE` 环境变量存在）：deb 包走的是 updater 的
///   `install_deb` 分支，它会依次尝试 `pkexec` → zenity/kdialog → 终端 `sudo`，
///   而 niri 这类会话默认没有 polkit 认证代理，三条路都不通；源码运行同理没有可替换的产物。
/// - AppImage 所在目录必须可写：`install_appimage` 会先把当前 AppImage **rename** 进
///   临时目录再写新字节，所以放在 `/opt`、`/usr/local/bin`（root 所有）会失败。
fn precheck_update_support() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let appimage = std::env::var("APPIMAGE").unwrap_or_default();
    if appimage.is_empty() {
        return Err(
            "当前实例不是从 AppImage 运行的，自动更新不可用：请用发行版包管理器升级，\
             或改用 AppImage 版本"
                .to_string(),
        );
    }

    let path = std::path::Path::new(&appimage);
    let Some(dir) = path.parent() else {
        return Err(format!("无法确定 AppImage 所在目录: {appimage}"));
    };
    // 用探针文件做真实的可写判定：只看 metadata 的 readonly 位判断不出 root 所有的目录。
    let probe = dir.join(".rustwallhub-write-test");
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "AppImage 所在目录不可写（{}），自动更新无法替换文件。\
             把 AppImage 移到 $HOME 下的目录（例如 ~/Applications）后重试。原始错误: {e}",
            dir.display()
        )),
    }
}

/// Downloads and installs the latest update, then restarts the app.
/// Emits `update-progress` (with `UpdateProgress`) during download and
/// `update-installing` when the download finishes and installation begins.
#[tauri::command]
pub async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    log::info!("[CMD] install_update called");
    precheck_update_support()?;
    let updater = app
        .updater()
        .map_err(|e| format!("初始化 updater 失败: {e}"))?;
    match updater
        .check()
        .await
        .map_err(|e| format!("检查更新失败: {e}"))?
    {
        Some(update) => {
            log::info!("[updater] 开始下载安装更新: v{}", update.version);
            let app_for_progress = app.clone();
            let app_for_finish = app.clone();
            let mut downloaded: u64 = 0;

            update
                .download_and_install(
                    move |chunk_len, content_length| {
                        downloaded += chunk_len as u64;
                        let _ = app_for_progress.emit(
                            "update-progress",
                            UpdateProgress {
                                downloaded,
                                total: content_length,
                            },
                        );
                    },
                    move || {
                        let _ = app_for_finish.emit("update-installing", ());
                    },
                )
                .await
                .map_err(|e| format!("下载安装失败: {e}"))?;

            log::info!("[updater] 更新安装完成，正在重启...");
            app.restart();
            #[allow(unreachable_code)]
            Ok(())
        }
        None => Err("没有可用的更新".into()),
    }
}

/// Called from `lib.rs` setup to perform delayed auto-update check on startup.
pub async fn startup_check_update(app: &tauri::AppHandle) {
    match do_check_update(app).await {
        Ok(Some(info)) if info.has_update => {
            log::info!("[updater] 发现新版本: {}", info.version);
            let _ = app.emit("update-available", info);
        }
        Ok(Some(_)) => log::info!("[updater] 当前已是最新版本"),
        Ok(None) => {}
        Err(e) => log::warn!("[updater] 自动检查更新失败: {e}"),
    }
}
