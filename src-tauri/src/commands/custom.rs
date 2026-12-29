//! 收集库命令：独立于 Wallhaven / Reddit 的本地收藏 + OSS `custom-backup/` 增量备份。
//!
//! 安全约束：
//! - 本地根目录扫描只扫普通文件，**绝不递归** `wallhaven/`、`reddit/` 子目录；
//! - 导入与扫描按内容 MD5 排除已在 Wallhaven / Reddit 库中的图，以及本库 `love = 0`
//!   （不喜欢）的历史记录；
//! - 云端拉取只下载 `love = 1` 的原图，`love = 0` 仅作为排除标记入库；
//! - 日常「不喜欢」只把本地文件移入回收站并置 `love = 0`，**不删除 OSS 云端备份对象**。

use super::gallery::{ThumbnailBatch, ThumbnailItem};
use crate::config::AppConfig;
use crate::db;
use crate::downloader;
use crate::error::AppError;
use crate::oss::{self, OssConfig};
use crate::safe_path::ensure_plain_filename;
use crate::state::{load_config, AppState};
use crate::thumbnail;
use serde::Serialize;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::{AppHandle, Emitter, Manager};

const MAX_IMPORT_BATCH: usize = 5000;
const MAX_THUMB_BATCH: usize = 200;
/// 本地导入文件大小上限（256 MiB；高于在线下载的 64 MiB 限制，容纳大尺寸原图）。
const MAX_LOCAL_IMAGE_BYTES: u64 = 256 * 1024 * 1024;

fn invalidate_custom_stats(state: &AppState) {
    if let Ok(cfg) = load_config(state) {
        crate::db::invalidate_stats(&cfg.custom_db_path);
    }
}

fn backup_mutex() -> &'static tokio::sync::Mutex<()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn run_blocking<F, T>(f: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Other(format!("收集库阻塞任务异常: {e}")))?
}

fn http_client(state: &AppState) -> Result<reqwest::Client, AppError> {
    Ok(state
        .http_client
        .lock()
        .map_err(|e| AppError::Other(format!("锁定 HTTP client 失败: {e}")))?
        .clone())
}

fn ext_of_name(name: &str) -> Option<String> {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    if downloader::IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        Some(ext)
    } else {
        None
    }
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    }
}

fn resolution_of(bytes: &[u8]) -> String {
    // 从内存字节读尺寸头，避免为拿宽高再开一次文件解码整图。
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .map(|(w, h)| format!("{w}x{h}"))
        .unwrap_or_default()
}

fn path_is_inside(child: &Path, dir: &str) -> bool {
    if dir.trim().is_empty() {
        return false;
    }
    let Ok(c) = child.canonicalize() else {
        return false;
    };
    let Ok(d) = Path::new(dir).canonicalize() else {
        return false;
    };
    let c_str = c.to_string_lossy().to_lowercase();
    let d_str = d.to_string_lossy().to_lowercase().replace('/', "\\");
    let c_norm = c_str.replace('/', "\\");
    let d_norm = d_str.trim_end_matches('\\').to_string();
    c_norm == d_norm || c_norm.starts_with(&format!("{d_norm}\\"))
}

/// 图片在收集库对应的对象 key：统一按 `<hash>.<ext>` 存放，内容相同的图天然去重。
fn cloud_key_for(config: &AppConfig, hash: &str, ext: &str) -> String {
    config.custom_image_key(&format!("{hash}.{ext}"))
}

fn atomic_write_new(target: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let tmp = target.with_extension(format!(
        "rwt-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&tmp, bytes)
        .map_err(|e| AppError::Other(format!("写入临时图片失败 {}: {e}", tmp.display())))?;
    match std::fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(AppError::Other(format!(
                "落盘图片失败 {}: {e}",
                target.display()
            )))
        }
    }
}

#[derive(Serialize)]
pub struct CustomListResult {
    pub images: Vec<db::custom::CustomImage>,
    pub total: i64,
    /// love=1、本地存在但尚未成功上传的数量
    pub unbacked: i64,
    /// love=1、记录存在但本地原图已不在的数量（可从云端拉回）
    pub missing_local: i64,
    pub db_exists: bool,
    pub save_dir: String,
    pub backup_running: bool,
}

#[derive(Serialize)]
pub struct CustomImportResult {
    pub imported: u64,
    pub skipped: u64,
    pub failed: u64,
}

#[derive(Serialize)]
pub struct CustomPullResult {
    pub downloaded: u64,
    pub skipped_disliked: i64,
    pub failed: u64,
    pub message: String,
}

#[tauri::command]
pub async fn get_custom_library(
    state: tauri::State<'_, AppState>,
    offset: Option<i64>,
    limit: Option<i64>,
    search: Option<String>,
) -> Result<CustomListResult, AppError> {
    custom_library_inner(&state, offset, limit, search).await
}

async fn custom_library_inner(
    state: &AppState,
    offset: Option<i64>,
    limit: Option<i64>,
    search: Option<String>,
) -> Result<CustomListResult, AppError> {
    let config = load_config(state)?;
    let db_path = config.custom_db_path.clone();
    let save_dir = config.custom_save_dir.clone();
    let exists = db::db_exists(&db_path);
    let (images, total, unbacked, missing_local) = run_blocking(move || {
        db::custom::list_custom_images(
            &db_path,
            &save_dir,
            limit.unwrap_or(48),
            offset.unwrap_or(0),
            search.as_deref(),
        )
        .map_err(|e| AppError::Other(format!("读取收集库失败: {e}")))
    })
    .await?;
    let running = backup_mutex().try_lock().is_err();
    Ok(CustomListResult {
        images,
        total,
        unbacked,
        missing_local,
        db_exists: exists,
        save_dir: config.custom_save_dir.clone(),
        backup_running: running,
    })
}

#[tauri::command]
pub async fn resolve_custom_thumbnails(
    state: tauri::State<'_, AppState>,
    filenames: Vec<String>,
    dpr: Option<u32>,
) -> Result<ThumbnailBatch, AppError> {
    let config = load_config(&state)?;
    let mut safe_names = Vec::new();
    let mut seen = HashSet::new();
    for name in filenames {
        if safe_names.len() >= MAX_THUMB_BATCH {
            break;
        }
        ensure_plain_filename(&name)?;
        if seen.insert(name.clone()) {
            safe_names.push(name);
        }
    }
    let thumb_dir = config.custom_thumb_dir();
    let image_dir = PathBuf::from(&config.custom_save_dir);
    let dpr = dpr.unwrap_or(2).max(1);
    let batch = tokio::task::spawn_blocking(move || {
        thumbnail::ensure_batch_thumbnails(&thumb_dir, &image_dir, &safe_names, dpr)
    })
    .await
    .map_err(|e| AppError::Other(format!("收集库缩略图任务异常: {e}")))?;
    Ok(ThumbnailBatch {
        items: batch
            .into_iter()
            .map(|(name, p)| ThumbnailItem {
                name,
                thumb_path: p.to_string_lossy().to_string(),
            })
            .collect(),
    })
}

/// 从外部选择文件导入：复制为 `<hash>.<ext>` 存进收集目录（不改名动原文件）。
#[tauri::command]
pub async fn import_custom_files(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    paths: Vec<String>,
) -> Result<CustomImportResult, AppError> {
    let res = import_custom_files_inner(&state, paths).await?;
    invalidate_custom_stats(&state);
    let _ = app.emit("custom-library-changed", ());
    if res.imported > 0 && config_auto_backup(&state)? {
        spawn_background_backup(app);
    }
    Ok(res)
}

async fn import_custom_files_inner(
    state: &AppState,
    paths: Vec<String>,
) -> Result<CustomImportResult, AppError> {
    let config = load_config(state)?;
    let result = run_blocking(move || {
        std::fs::create_dir_all(&config.custom_save_dir)
            .map_err(|e| AppError::Other(format!("创建收集目录失败: {e}")))?;
        let db_path = &config.custom_db_path;
        db::custom::init_custom_db(db_path)
            .map_err(|e| AppError::Other(format!("初始化收集库失败: {e}")))?;
        let source_hashes = db::custom::get_existing_source_hashes(
            &config.wallhaven_db_path,
            &config.reddit_db_path,
        )
        .map_err(|e| AppError::Other(format!("读取现有图库索引失败: {e}")))?;
        let mut known_hashes = db::custom::get_custom_hashes(db_path)
            .map_err(|e| AppError::Other(format!("读取收集库索引失败: {e}")))?;

        let mut res = CustomImportResult {
            imported: 0,
            skipped: 0,
            failed: 0,
        };
        let mut imported_names = Vec::new();
        for raw in paths.into_iter().take(MAX_IMPORT_BATCH) {
            let src = PathBuf::from(&raw);
            if !src.is_file()
                || path_is_inside(&src, &config.wallhaven_save_dir)
                || path_is_inside(&src, &config.reddit_save_dir)
            {
                res.skipped += 1;
                continue;
            }
            let Some(ext) = src
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(ext_of_name)
            else {
                res.skipped += 1;
                continue;
            };
            let Ok(bytes) = std::fs::read(&src) else {
                res.failed += 1;
                continue;
            };
            if bytes.len() as u64 > MAX_LOCAL_IMAGE_BYTES
                || !downloader::is_valid_image(&bytes, mime_for_ext(&ext))
            {
                res.skipped += 1;
                continue;
            }
            let hash = downloader::compute_md5(&bytes);
            if source_hashes.contains(&hash) || known_hashes.contains(&hash) {
                res.skipped += 1;
                continue;
            }
            let local_name = format!("{hash}.{ext}");
            let target =
                crate::safe_path::safe_join(Path::new(&config.custom_save_dir), &local_name)?;
            if !target.exists() {
                if let Err(e) = atomic_write_new(&target, &bytes) {
                    log::warn!("[custom] 导入写入失败 {}: {e}", src.display());
                    res.failed += 1;
                    continue;
                }
            }
            let resolution = resolution_of(&bytes);
            let oss_key = cloud_key_for(&config, &hash, &ext);
            let inserted = db::custom::insert_custom_image(
                db_path,
                &local_name,
                &hash,
                &oss_key,
                bytes.len() as i64,
                &resolution,
            )
            .map_err(|e| AppError::Other(format!("写入收集库失败: {e}")))?;
            if inserted {
                known_hashes.insert(hash);
                res.imported += 1;
                imported_names.push(local_name);
            } else {
                res.skipped += 1;
            }
        }
        if !imported_names.is_empty() {
            let thumb_dir = config.custom_thumb_dir();
            let src_dir = PathBuf::from(&config.custom_save_dir);
            let _ = thumbnail::ensure_batch_thumbnails(&thumb_dir, &src_dir, &imported_names, 2);
        }
        Ok(res)
    })
    .await?;

    Ok(result)
}

fn config_auto_backup(state: &AppState) -> Result<bool, AppError> {
    Ok(load_config(state)?.custom_auto_backup)
}

/// 扫描收集目录根目录（仅 `背景` 下的直接文件，不进入 wallhaven/reddit 子文件夹）。
#[tauri::command]
pub async fn scan_custom_folder(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<CustomImportResult, AppError> {
    let res = scan_custom_folder_inner(&state).await?;
    invalidate_custom_stats(&state);
    let _ = app.emit("custom-library-changed", ());
    if res.imported > 0 && config_auto_backup(&state)? {
        spawn_background_backup(app);
    }
    Ok(res)
}

async fn scan_custom_folder_inner(state: &AppState) -> Result<CustomImportResult, AppError> {
    let config = load_config(state)?;
    let result = run_blocking(move || {
        std::fs::create_dir_all(&config.custom_save_dir)
            .map_err(|e| AppError::Other(format!("创建收集目录失败: {e}")))?;
        let db_path = &config.custom_db_path;
        db::custom::init_custom_db(db_path)
            .map_err(|e| AppError::Other(format!("初始化收集库失败: {e}")))?;
        let source_hashes = db::custom::get_existing_source_hashes(
            &config.wallhaven_db_path,
            &config.reddit_db_path,
        )
        .map_err(|e| AppError::Other(format!("读取现有图库索引失败: {e}")))?;
        let mut known_hashes = db::custom::get_custom_hashes(db_path)
            .map_err(|e| AppError::Other(format!("读取收集库索引失败: {e}")))?;

        let entries = std::fs::read_dir(&config.custom_save_dir)
            .map_err(|e| AppError::Other(format!("读取收集目录失败: {e}")))?;
        let mut res = CustomImportResult {
            imported: 0,
            skipped: 0,
            failed: 0,
        };
        let mut imported_names = Vec::new();

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    res.failed += 1;
                    continue;
                }
            };
            // 只处理根目录普通文件：目录（wallhaven/、reddit/、子文件夹）与软链接一律跳过。
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(ext) = ext_of_name(&name) else {
                continue;
            };
            // 读前 64 字节验魔数 + 流式算 MD5，不为扫描把 50MB 原图整张读进内存。
            let magic_ok = std::fs::File::open(&path)
                .ok()
                .and_then(|mut f| {
                    let mut head = vec![0u8; 64];
                    f.read(&mut head).ok().map(|n| {
                        head.truncate(n);
                        downloader::is_valid_image(&head, mime_for_ext(&ext))
                    })
                })
                .unwrap_or(false);
            if !magic_ok {
                res.skipped += 1;
                continue;
            }
            let hash = match downloader::compute_md5_file(&path) {
                Ok(h) => h,
                Err(_) => {
                    res.failed += 1;
                    continue;
                }
            };
            if source_hashes.contains(&hash) || known_hashes.contains(&hash) {
                res.skipped += 1;
                continue;
            }
            let size = entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
            // 尺寸读取仅取文件头（部分 8K 图仍开销很小，失败留空字符串不影响入库）。
            let resolution = image::image_dimensions(&path)
                .map(|(w, h)| format!("{w}x{h}"))
                .unwrap_or_default();
            let oss_key = cloud_key_for(&config, &hash, &ext);
            let inserted =
                db::custom::insert_custom_image(db_path, &name, &hash, &oss_key, size, &resolution)
                    .map_err(|e| AppError::Other(format!("写入收集库失败: {e}")))?;
            if inserted {
                known_hashes.insert(hash);
                res.imported += 1;
                imported_names.push(name);
            } else {
                res.skipped += 1;
            }
        }
        if !imported_names.is_empty() {
            let thumb_dir = config.custom_thumb_dir();
            let src_dir = PathBuf::from(&config.custom_save_dir);
            let _ = thumbnail::ensure_batch_thumbnails(&thumb_dir, &src_dir, &imported_names, 2);
        }
        Ok(res)
    })
    .await?;

    Ok(result)
}

/// 不喜欢：置 `love = 0`（留作排除标记）+ 本地文件移入回收站 + 清缩略图。
/// 云端已备份的对象**不删**；同时后台同步一次 DB 快照，让其它设备也知道这份排除名单。
#[tauri::command]
pub async fn dislike_custom_files(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    names: Vec<String>,
) -> Result<u64, AppError> {
    let marked = dislike_custom_files_inner(&state, names).await?;
    invalidate_custom_stats(&state);
    let _ = app.emit("custom-library-changed", ());
    if marked > 0 && config_auto_backup(&state)? {
        spawn_background_backup(app);
    }
    Ok(marked)
}

async fn dislike_custom_files_inner(state: &AppState, names: Vec<String>) -> Result<u64, AppError> {
    for n in &names {
        ensure_plain_filename(n)?;
    }
    let names: Vec<String> = names.into_iter().take(MAX_THUMB_BATCH * 10).collect();
    let config = load_config(state)?;
    let marked = run_blocking(move || {
        if !db::db_exists(&config.custom_db_path) {
            return Ok(0);
        }
        let marked = db::custom::mark_custom_dislike(&config.custom_db_path, &names)
            .map_err(|e| AppError::Other(format!("标记不喜欢失败: {e}")))?;
        let base = PathBuf::from(&config.custom_save_dir);
        for name in &names {
            if let Ok(p) = crate::safe_path::safe_join(&base, name) {
                if p.exists() {
                    if let Err(e) = crate::trash::move_to_trash(&p) {
                        log::warn!("[custom] 移入回收站失败 {}: {e}", p.display());
                    }
                }
            }
        }
        let thumb_dir = config.custom_thumb_dir();
        for name in &names {
            thumbnail::remove_thumbnails(&thumb_dir, name);
        }
        Ok(marked)
    })
    .await?;

    Ok(marked)
}

/// 执行一轮收集库增量备份（上传未备份的 `love=1` 原图 → 导出并上传 DB 快照）。
/// 全局串行锁保证导入后台任务、手动按钮与退出钩子不会同时跑重。
pub async fn run_custom_backup(state: &AppState) -> Result<String, AppError> {
    let _guard = backup_mutex().lock().await;
    let config = load_config(state)?;
    let db_path = config.custom_db_path.clone();
    if !db::db_exists(&db_path) {
        return Ok("收集库尚未创建，无需备份".to_string());
    }
    let client = http_client(state)?;
    let oss = OssConfig::from_config(&config)?;

    tokio::fs::create_dir_all(&config.custom_save_dir)
        .await
        .map_err(|e| AppError::Other(format!("创建收集目录失败: {e}")))?;

    // 先把 WAL checkpoint 落进主库，保证导出快照与磁盘状态一致。
    let db_for_maintain = db_path.clone();
    run_blocking(move || {
        db::maintain_on_exit(&db_for_maintain)
            .map_err(|e| AppError::Other(format!("收集库收尾维护失败: {e}")))
    })
    .await?;

    let pending = run_blocking({
        let db_path = db_path.clone();
        let save_dir = config.custom_save_dir.clone();
        move || {
            let rows = db::custom::get_custom_unbacked_up(&db_path)
                .map_err(|e| AppError::Other(format!("查询待备份记录失败: {e}")))?;
            Ok(rows
                .into_iter()
                .filter(|r| Path::new(&save_dir).join(&r.name).is_file())
                .collect::<Vec<_>>())
        }
    })
    .await?;

    let mut uploaded_hashes = Vec::new();
    let mut failed = 0u64;
    for row in pending {
        let file_path = Path::new(&config.custom_save_dir).join(&row.name);
        let bytes = match tokio::fs::read(&file_path).await {
            Ok(b) => b,
            Err(e) => {
                log::warn!("[custom-backup] 读取失败 {}: {e}", file_path.display());
                failed += 1;
                continue;
            }
        };
        if downloader::compute_md5(&bytes) != row.hash {
            // 本地文件在入库后被外部改过：不拿旧 hash 名去覆盖云端同内容对象。
            log::warn!(
                "[custom-backup] 文件内容与 hash 不符，跳过 {}（请重新扫描入库）",
                row.name
            );
            failed += 1;
            continue;
        }
        match oss::put_object(&client, &oss, &row.oss_key, bytes).await {
            Ok(()) => {
                uploaded_hashes.push(row.hash);
                if uploaded_hashes.len() >= 20 {
                    let batch: Vec<String> = std::mem::take(&mut uploaded_hashes);
                    let db_p = db_path.clone();
                    run_blocking(move || {
                        db::custom::mark_custom_backed_up_hashes(&db_p, &batch)
                            .map_err(|e| AppError::Other(format!("更新备份标记失败: {e}")))
                    })
                    .await?;
                }
            }
            Err(e) => {
                log::warn!("[custom-backup] 上传失败 {}: {e}", row.oss_key);
                failed += 1;
            }
        }
    }
    if !uploaded_hashes.is_empty() {
        let batch = std::mem::take(&mut uploaded_hashes);
        let db_p = db_path.clone();
        run_blocking(move || {
            db::custom::mark_custom_backed_up_hashes(&db_p, &batch)
                .map_err(|e| AppError::Other(format!("更新备份标记失败: {e}")))
        })
        .await?;
    }

    // 上传 DB 快照（含 love=1 与 love=0 全部记录，这样不喜欢名单也能随快照同步到别的机器）。
    // 用 ETag（非分片 PUT 时等于对象 MD5）对比，无变化时跳过这次 PUT。
    let snap_dir = std::env::temp_dir().join("rustwallhub-custom-snap");
    let db_p = db_path.clone();
    let snap_dir_c = snap_dir.clone();
    let snap_bytes = run_blocking(move || {
        std::fs::create_dir_all(&snap_dir_c)
            .map_err(|e| AppError::Other(format!("创建快照临时目录失败: {e}")))?;
        let out = snap_dir_c.join(format!("custom_images-{}.db", std::process::id()));
        let out_str = out.to_string_lossy().to_string();
        let res = (|| -> Result<Vec<u8>, AppError> {
            db::export_snapshot(&db_p, &out_str)
                .map_err(|e| AppError::Other(format!("导出收集库快照失败: {e}")))?;
            std::fs::read(&out).map_err(|e| AppError::Other(format!("读取收集库快照失败: {e}")))
        })();
        if let Err(e) = std::fs::remove_file(&out) {
            log::warn!("[custom-backup] 清理临时快照失败: {e}");
        }
        res
    })
    .await?;
    let _ = snap_dir;

    let snap_md5 = downloader::compute_md5(&snap_bytes);
    let snap_key = config.custom_snapshot_key();
    let remote_same = oss::head_object(&client, &oss, &snap_key)
        .await
        .ok()
        .and_then(|h| h.etag)
        .map(|etag| etag.eq_ignore_ascii_case(&snap_md5))
        .unwrap_or(false);
    if !remote_same {
        oss::put_object(&client, &oss, &snap_key, snap_bytes).await?;
    }

    let unbacked_left = run_blocking({
        let db_path = db_path.clone();
        let save_dir = config.custom_save_dir.clone();
        move || {
            let rows = db::custom::get_custom_unbacked_up(&db_path)
                .map_err(|e| AppError::Other(format!("查询剩余备份数失败: {e}")))?;
            Ok(rows
                .into_iter()
                .filter(|r| Path::new(&save_dir).join(&r.name).is_file())
                .count())
        }
    })
    .await?;
    Ok(format!(
        "备份完成（未备份剩余 {unbacked_left} 张，本次失败 {failed} 张）"
    ))
}

#[tauri::command]
pub async fn sync_custom_backup_now(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<String, AppError> {
    let msg = run_custom_backup(&state).await?;
    let _ = app.emit("custom-library-changed", ());
    Ok(msg)
}

fn spawn_background_backup(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        match run_custom_backup(&state).await {
            Ok(msg) => log::info!("[custom-backup] 自动备份完成: {msg}"),
            Err(e) => log::warn!("[custom-backup] 自动备份未完成: {e}"),
        }
        let _ = app.emit("custom-library-changed", ());
    });
}

/// 从云端拉取/恢复收集库：
/// 1. 下载 `custom-backup/custom_images.db` 快照并按“保留本地 love”规则合并元数据；
/// 2. **只**对 `love = 1` 且本地缺失的记录下载原图，逐个校验 MD5 后原子落盘；
/// 3. `love = 0` 的不喜欢项绝不下载原图（只保留 hash 排除标记），也不删除任何本地现有文件。
#[tauri::command]
pub async fn pull_custom_from_cloud(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<CustomPullResult, AppError> {
    let res = pull_custom_from_cloud_inner(&state).await?;
    invalidate_custom_stats(&state);
    let _ = app.emit("custom-library-changed", ());
    Ok(res)
}

async fn pull_custom_from_cloud_inner(state: &AppState) -> Result<CustomPullResult, AppError> {
    let config = load_config(state)?;
    let client = http_client(state)?;
    let oss = OssConfig::from_config(&config)?;

    run_blocking({
        let save_dir = config.custom_save_dir.clone();
        let db_path = config.custom_db_path.clone();
        move || {
            std::fs::create_dir_all(&save_dir)
                .map_err(|e| AppError::Other(format!("创建收集目录失败: {e}")))?;
            if let Some(parent) = Path::new(&db_path).parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| AppError::Other(format!("创建数据库目录失败: {e}")))?;
            }
            db::custom::init_custom_db(&db_path)
                .map_err(|e| AppError::Other(format!("初始化收集库失败: {e}")))
        }
    })
    .await?;

    let snap_key = config.custom_snapshot_key();
    let snap_bytes = match oss::get_object(&client, &oss, &snap_key).await {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("{e}");
            if msg.contains("HTTP 404") {
                return Err(AppError::Other(
                    "云端还没有收集库备份快照（custom-backup/custom_images.db），先备份一次再拉取"
                        .into(),
                ));
            }
            return Err(e);
        }
    };

    // 唯一临时文件名避免与残留文件冲突；用完必删，不留明文快照在 %TEMP%。
    let tmp_snap = std::env::temp_dir().join(format!(
        "rw-custom-incoming-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    tokio::fs::write(&tmp_snap, &snap_bytes)
        .await
        .map_err(|e| AppError::Other(format!("写入临时快照失败: {e}")))?;
    let db_for_merge = config.custom_db_path.clone();
    let tmp_for_merge = tmp_snap.to_string_lossy().to_string();
    let merged = run_blocking(move || {
        let r = db::custom::merge_custom_snapshot(&db_for_merge, &tmp_for_merge)
            .map_err(|e| AppError::Other(format!("合并收集库快照失败: {e}")));
        let _ = std::fs::remove_file(&tmp_snap);
        r
    });
    let (_inserted, skipped_disliked) = merged.await?;

    let missing_love = run_blocking({
        let db_path = config.custom_db_path.clone();
        let save_dir = config.custom_save_dir.clone();
        move || {
            db::custom::get_custom_missing_love(&db_path, &save_dir)
                .map_err(|e| AppError::Other(format!("查询待拉取记录失败: {e}")))
        }
    })
    .await?;

    let mut downloaded_hashes: Vec<String> = Vec::new();
    let mut downloaded_names: Vec<String> = Vec::new();
    let mut failed = 0u64;
    for row in missing_love {
        ensure_plain_filename(&row.name)?;
        let bytes = match oss::get_object(&client, &oss, &row.oss_key).await {
            Ok(b) => b,
            Err(e) => {
                log::warn!("[custom-pull] 下载失败 {}: {e}", row.oss_key);
                failed += 1;
                continue;
            }
        };
        if !downloader::compute_md5(&bytes).eq_ignore_ascii_case(&row.hash) {
            log::warn!(
                "[custom-pull] 下载内容 MD5 校验不符，拒绝写入 {}",
                row.oss_key
            );
            failed += 1;
            continue;
        }
        let target = crate::safe_path::safe_join(Path::new(&config.custom_save_dir), &row.name)?;
        if target.exists() {
            // 查询到下载之间本地又出现同名文件：绝不覆盖用户文件。
            continue;
        }
        let target_c = target.clone();
        let write_res =
            tokio::task::spawn_blocking(move || atomic_write_new(&target_c, &bytes)).await;
        match write_res {
            Ok(Ok(())) => {
                downloaded_hashes.push(row.hash);
                downloaded_names.push(row.name);
            }
            _ => {
                log::warn!("[custom-pull] 写入本地文件失败 {}", row.name);
                failed += 1;
            }
        }
    }

    if !downloaded_hashes.is_empty() {
        run_blocking({
            let db_path = config.custom_db_path.clone();
            let hashes = downloaded_hashes.clone();
            move || {
                db::custom::mark_custom_backed_up_hashes(&db_path, &hashes)
                    .map_err(|e| AppError::Other(format!("更新拉取记录备份状态失败: {e}")))
            }
        })
        .await?;
        run_blocking({
            let thumb_dir = config.custom_thumb_dir();
            let src_dir = PathBuf::from(&config.custom_save_dir);
            let names = downloaded_names.clone();
            move || {
                let _ = thumbnail::ensure_batch_thumbnails(&thumb_dir, &src_dir, &names, 2);
                Ok(())
            }
        })
        .await?;
    }

    let downloaded = downloaded_names.len() as u64;
    Ok(CustomPullResult {
        downloaded,
        skipped_disliked,
        failed,
        message: format!(
            "已从云端拉取 {downloaded} 张喜欢的图片，跳过 {skipped_disliked} 条不喜欢记录（未下载），失败 {failed} 张"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_keys_are_scoped_under_custom_backup() {
        let mut cfg = AppConfig {
            custom_oss_prefix: "custom-backup".into(),
            ..AppConfig::default()
        };
        assert_eq!(
            cfg.custom_snapshot_key(),
            "custom-backup/custom_images.db".to_string()
        );
        assert_eq!(
            cloud_key_for(&cfg, "abc123", "jpg"),
            "custom-backup/images/abc123.jpg".to_string()
        );
        // 用户带斜杠或前缀误写时归一化，不能出现双斜杠或逃出根目录。
        cfg.custom_oss_prefix = "/my/custom/".into();
        assert_eq!(
            cfg.custom_snapshot_key(),
            "my/custom/custom_images.db".to_string()
        );
    }

    #[test]
    fn ext_validation_matches_supported_formats() {
        assert_eq!(ext_of_name("a.JPG").as_deref(), Some("jpg"));
        assert_eq!(ext_of_name("a.png").as_deref(), Some("png"));
        assert_eq!(ext_of_name("custom_images.db"), None);
        assert_eq!(ext_of_name("noext"), None);
    }
}

#[cfg(test)]
#[path = "custom_e2e_tests.rs"]
mod e2e_tests;
