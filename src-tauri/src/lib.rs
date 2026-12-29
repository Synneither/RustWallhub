mod commands;
mod config;
mod current_wallpaper;
mod db;
mod desktop_entry;
mod downloader;
mod error;
mod exec;
mod linux_env;
mod logging;
mod oss;
mod reddit;
mod safe_path;
mod state;
mod sync_state;
mod thumbnail;
mod trash;
mod wallhaven;
// Windows-only：整个模块只在 `#[cfg(windows)]` 的调用点用到（trash / current_wallpaper）。
// 不加这个 cfg 的话，Linux 构建里它全是死代码 —— `cargo clippy -D warnings` 会把
// dead_code 当错误，而 Windows 本地跑 clippy 永远看不到（本地它确实被用着）。
#[cfg(windows)]
mod winpath;

use commands::*;
use config::AppConfig;
use state::AppState;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::Manager;

/// 应用界面缩放（webview zoom）。
///
/// niri 这类用非整数缩放的合成器下，WebKitGTK（GTK3）不支持 fractional-scale，
/// 界面会被合成器整体放大而发虚；这个设置让用户在应用侧自行补偿。
/// 取值钳制到配置允许的范围，失败只记日志——缩放设不上不该影响应用启动。
pub(crate) fn apply_ui_zoom(app: &tauri::AppHandle, zoom: f64) {
    let clamped = zoom.clamp(config::UI_ZOOM_MIN, config::UI_ZOOM_MAX);
    let Some(window) = app.get_webview_window("main") else {
        log::warn!("[ui-zoom] 找不到主窗口，跳过界面缩放");
        return;
    };
    match window.set_zoom(clamped) {
        Ok(()) => log::info!("[ui-zoom] 界面缩放 = {clamped}"),
        Err(e) => log::warn!("[ui-zoom] 设置界面缩放失败: {e}"),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 纯命令行子命令（安装/卸载桌面项）先处理：不初始化日志与 WebView，跑完即退出。
    if let Some(result) = desktop_entry::handle_cli_args() {
        match result {
            Ok(text) => println!("{text}"),
            Err(text) => {
                eprintln!("{text}");
                std::process::exit(1);
            }
        }
        return;
    }

    // 日志同时落盘：从启动器/双击 AppImage 启动时 stderr 无处可去。
    let log_path = logging::init("info");
    // 必须在 GTK / WebView 初始化之前：NVIDIA + Wayland 下网页视图的渲染路径
    // 由这里的几个环境变量决定（见 linux_env 模块注释）。
    linux_env::init();
    log::info!("RustWallhub 启动");
    if let Some(path) = log_path {
        log::info!("日志文件: {}", path.display());
    }

    let app = tauri::Builder::default()
        // single-instance 必须在其它插件之前注册：它要在第一个实例里尽早抢到
        // 单实例锁，并把后续实例的命令行参数转交过来。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // 第二个实例被拦下：把已有窗口带回前台（Wayland 下 set_focus 可能被
            // 合成器忽略，能 show 出来就达到目的了）。
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let config_dir = app
                .path()
                .config_dir()
                .unwrap_or_else(|_| PathBuf::from("."));
            let config_path = config_dir.join("rustwallhub").join("config.json");

            // 配置损坏时不再静默回退默认值：记日志并把损坏文件备份成 .corrupt，
            // 避免用户 save_dir/API key/OSS 凭据静默丢失、且随后 save 用默认值覆盖原文件。
            let mut config = match AppConfig::load(&config_path) {
                Ok(c) => c,
                Err(e) => {
                    log::error!("[startup] 配置加载失败，已备份损坏文件并使用默认配置: {e}");
                    let backup = config_path.with_extension("json.corrupt");
                    if let Err(ren) = std::fs::rename(&config_path, &backup) {
                        log::error!("[startup] 备份损坏配置失败: {ren}");
                    }
                    AppConfig::default()
                }
            };
            config.sync_db_dir();
            if let Some(base_dir) = config_path.parent() {
                config.db_dir = state::normalize_config_path(base_dir, config.db_dir);
                config.sync_db_dir();
                config.wallhaven_save_dir =
                    state::normalize_config_path(base_dir, config.wallhaven_save_dir);
                config.reddit_save_dir =
                    state::normalize_config_path(base_dir, config.reddit_save_dir);
                config.custom_save_dir =
                    state::normalize_config_path(base_dir, config.custom_save_dir);
                config.custom_db_path =
                    state::normalize_config_path(base_dir, config.custom_db_path);
            }

            let wh_db = config.wallhaven_db_path.clone();
            let rd_db = config.reddit_db_path.clone();
            if let Err(e) = std::fs::create_dir_all(&config.custom_save_dir) {
                log::error!("[startup] 创建收集目录失败: {e}");
            }
            if let Some(c_parent) = std::path::Path::new(&config.custom_db_path).parent() {
                if !c_parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(c_parent);
                }
            }
            if let Err(e) = std::fs::create_dir_all(&config.wallhaven_save_dir) {
                log::error!("[startup] 创建 wallhaven 目录失败: {e}");
            }
            if let Err(e) = std::fs::create_dir_all(&config.reddit_save_dir) {
                log::error!("[startup] 创建 reddit 目录失败: {e}");
            }
            if let Some(wh_parent) = std::path::Path::new(&wh_db).parent() {
                if !wh_parent.as_os_str().is_empty() {
                    if let Err(e) = std::fs::create_dir_all(wh_parent) {
                        log::error!("[startup] 创建 wallhaven DB 目录失败: {e}");
                    }
                }
            }
            if let Some(rd_parent) = std::path::Path::new(&rd_db).parent() {
                if !rd_parent.as_os_str().is_empty() {
                    if let Err(e) = std::fs::create_dir_all(rd_parent) {
                        log::error!("[startup] 创建 reddit DB 目录失败: {e}");
                    }
                }
            }

            // 只创建目录，不初始化数据库。
            // 数据库文件由前端启动时通过 check_databases / init_databases
            // 询问用户确认后显式创建，避免静默新建。

            let mut client_builder = reqwest::Client::builder()
                .user_agent("RustWallhub/1.0")
                .timeout(Duration::from_secs(config.request_timeout));
            if !config.proxy_url.is_empty() {
                if let Ok(proxy) = reqwest::Proxy::all(&config.proxy_url) {
                    client_builder = client_builder.proxy(proxy);
                    log::info!("[startup] 使用代理: {}", config.proxy_url);
                } else {
                    log::warn!("[startup] 代理设置失败: {}", config.proxy_url);
                }
            }
            // 不 expect：代理配置等极端情况下 build 可能失败，此时降级为默认 client，
            // 让应用能起来并给出提示，而不是启动即 panic。
            let client = match client_builder.build() {
                Ok(client) => client,
                Err(e) => {
                    log::error!("[startup] 创建 HTTP client 失败，回退到默认配置: {e}");
                    reqwest::Client::builder()
                        .build()
                        .expect("默认 HTTP client 构建失败")
                }
            };

            let auto_update = config.auto_update;
            let auto_sync_start = config.oss_auto_download_on_start;
            let ui_zoom = config.ui_zoom;
            // 启动清理孤儿缩略图要用；config 紧接着就被 move 进 AppState 了。
            let wh_thumb_for_cleanup = config.wallhaven_thumb_dir().to_string_lossy().to_string();
            let wh_save_for_cleanup = config.wallhaven_save_dir.clone();
            let rd_thumb_for_cleanup = config.reddit_thumb_dir().to_string_lossy().to_string();
            let rd_save_for_cleanup = config.reddit_save_dir.clone();

            // asset 协议白名单：静态 scope 只含缩略图缓存目录，用户配置的保存目录
            // 在这里按实际路径授权，避免为了显示图片而把整个 $HOME 暴露给 asset 协议。
            crate::state::allow_config_asset_dirs(app.handle(), &config);

            app.manage(AppState {
                config_path: Mutex::new(config_path),
                file_cache: Mutex::new(None),
                cancel_flag: Mutex::new(std::collections::HashMap::new()),
                http_client: Mutex::new(client),
                config_cache: Mutex::new(Some(std::sync::Arc::new(config))),
            });

            // 界面缩放：把配置里的值同步到 webview（1.0 也要调一次，用户可能刚调回 100%）
            apply_ui_zoom(app.handle(), ui_zoom);

            if auto_update {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    commands::settings::startup_check_update(&app_handle).await;
                });
            }

            // 启动自动拉取：延后几秒，等前端完成数据库初始化引导
            if auto_sync_start {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(6)).await;
                    commands::sync::auto_sync_on_startup(&app_handle).await;
                });
            }

            // 启动清理失效缩略图。
            //
            // 删除路径（`dislike_file` / `delete_orphan_*`）里都会调 `remove_thumbnails`，
            // 但**外部删除**（用户在资源管理器里删、同步工具清目录）应用感知不到，那些
            // 缩略图就成了孤儿。实测本机 reddit 保存目录已空，却留着 208 个 / 30.7 MB
            // 的孤儿缩略图，占全部缓存的 23%。这里延后到首屏与数据库引导之后再扫一遍。
            //
            // 只做保守清理（孤儿 + 过期编码），不传 `keep_min_dpr`：档位取决于网格密度，
            // 用户下一刻可能就要用，交给设置页的「清理缩略图」按当前档位积极回收。
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(12)).await;
                let result = tokio::task::spawn_blocking(move || {
                    (
                        db::clean_stale_thumbnails(&wh_thumb_for_cleanup, &wh_save_for_cleanup),
                        db::clean_stale_thumbnails(&rd_thumb_for_cleanup, &rd_save_for_cleanup),
                    )
                })
                .await;
                match result {
                    Ok((wh, rd)) if wh + rd > 0 => {
                        log::info!("[startup] 清理失效缩略图: wallhaven={wh} reddit={rd}");
                    }
                    Ok(_) => log::debug!("[startup] 没有需要清理的缩略图"),
                    Err(e) => log::warn!("[startup] 清理缩略图任务异常: {e}"),
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // settings
            get_config,
            save_settings,
            get_stats,
            check_databases,
            init_databases,
            check_update,
            install_update,
            // wallhaven
            search_wallhaven,
            download_wallhaven_selected,
            // reddit
            start_reddit_download,
            // download
            recover_database_files,
            download_missing_images,
            cancel_downloads,
            // gallery
            browse_image_files,
            resolve_thumbnails,
            dislike_file,
            dislike_files,
            delete_orphan_file,
            delete_orphan_files,
            adopt_orphan_files,
            clean_thumbnails,
            get_image_info,
            // database
            list_database_images,
            list_orphan_files,
            mark_disliked_files,
            restore_all_files,
            list_missing_images,
            delete_missing_records,
            refresh_file_caches,
            // sync
            export_snapshots,
            import_snapshots,
            oss_sync_upload,
            oss_sync_download,
            test_oss_config,
            // custom collection
            get_custom_library,
            resolve_custom_thumbnails,
            import_custom_files,
            scan_custom_folder,
            dislike_custom_files,
            sync_custom_backup_now,
            pull_custom_from_cloud,
            // system
            get_active_wallpaper,
        ])
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用时出错");

    app.run(|handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            // 收尾任务（清临时文件、WAL 归零、按需上传快照）每次进程只跑一次，
            // 否则 exit() 触发的第二次 ExitRequested 会再次拦截，形成死循环。
            if commands::sync::begin_exit_tasks() {
                api.prevent_exit();
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    commands::sync::run_exit_tasks(handle.clone()).await;
                    handle.exit(0);
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A tiny valid JPEG, 1x1 pixel, created programmatically.
    fn tiny_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(1, 1, image::Rgb([128u8, 64, 32]));
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        buf.into_inner()
    }

    #[tokio::test]
    async fn test_save_image_writes_file_only() {
        let dir = TempDir::new().unwrap();
        let save_path = dir.path().join("test.jpg");
        let data = tiny_jpeg();

        let result = state::save_image(&save_path, &data).await;
        assert!(result.is_ok(), "save_image should succeed");
        assert!(save_path.exists(), "file should be written");
        // 缩略图已改为惰性生成，下载阶段不应创建缩略图文件。
        assert!(!thumbnail::thumb_path(dir.path(), "test.jpg", 2).exists());
    }

    #[tokio::test]
    async fn test_save_image_fails_on_invalid_path() {
        let save_path = std::path::Path::new("/nonexistent/dir/test.jpg");
        let data = b"data";

        let result = state::save_image(save_path, data).await;
        assert!(result.is_err(), "save_image should fail on unwritable path");
    }

    #[test]
    fn test_normalize_config_path_absolute() {
        let abs = "/home/user/wallhaven.db".to_string();
        let base = std::path::Path::new("/tmp");
        let result = state::normalize_config_path(base, abs.clone());
        assert_eq!(result, abs);
    }

    #[test]
    fn test_normalize_config_path_relative_resolved_to_base() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("images.db");
        db::init_wallhaven_db(&db_path.to_string_lossy()).unwrap();

        let result = state::normalize_config_path(dir.path(), "images.db".to_string());
        assert!(result.contains("images.db"));
        assert!(
            result.contains(&dir.path().to_string_lossy().to_string()),
            "result should be under base_dir, got: {result}"
        );
    }
}
