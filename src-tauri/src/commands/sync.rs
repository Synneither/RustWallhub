//! 数据同步命令：快照导出 / 导入合并 / OSS 上传 / OSS 拉取。
//!
//! 同步模型：云盘/OSS 只是传输通道，同步的是 `VACUUM INTO` 单文件快照；
//! 合并发生在记录级（见 `db::import_*_snapshot`），绝不整库替换。

use crate::db::{self, ImportStats};
use crate::error::AppError;
use crate::oss::{self, OssConfig};
use crate::state::{load_config, AppState};
use crate::sync_state::{self, FileMark, SyncState};
use serde::Serialize;
use tauri::{Emitter, Manager};

/// 同步用的临时目录名（放在系统临时目录下，退出时清理）
const TEMP_DIR_NAME: &str = "rustwallhub-sync";

/// 临时快照目录的 RAII 守卫：离开作用域时删掉整个目录。
///
/// 快照是**明文的完整图库数据**（全部 URL / hash / 文件名 / permalink），所以任何提前
/// `return` 或 panic 都不该把它留在盘上。之前只在退出流程里清一次，导致每次手动上传/拉取
/// 都残留一份并持续累积；用 Drop 保证所有退出路径都被覆盖。
struct TempSnapshotGuard(std::path::PathBuf);

impl Drop for TempSnapshotGuard {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            // 目录本就不存在（没写过文件）不算异常，只有真的残留才值得告警。
            if self.0.exists() {
                log::warn!("[sync] 清理临时快照目录失败 {}: {e}", self.0.display());
            }
        }
        // 顺手收掉空的父目录（并发时它非空，remove_dir 失败即可，忽略）。
        if let Some(parent) = self.0.parent() {
            if parent.file_name().is_some_and(|n| n == TEMP_DIR_NAME) {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

/// 本次同步操作专属的临时目录。
///
/// 上传与下载若共用同一个固定目录，一方的 `TempSnapshotGuard` 结束时 `remove_dir_all`
/// 会把另一方正在读写的快照删掉（连点两次同步按钮即可触发）。用 pid + 自增序号隔离。
fn temp_snapshot_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    // 优先放缓存目录：Linux 的 /tmp 常是 tmpfs，导出整个数据库等于写内存；
    // 缓存目录在磁盘上、空间也更宽裕。拿不到缓存目录时才退回系统临时目录。
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(TEMP_DIR_NAME)
        .join(format!("{}-{}", std::process::id(), n))
}

/// 数据库命令统一放到阻塞线程池，避免 rusqlite 占用 tokio worker。
async fn run_blocking<F, T>(f: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Other(format!("同步任务异常: {e}")))?
}

#[derive(Serialize)]
pub struct SyncImportResult {
    pub wallhaven: Option<ImportStats>,
    pub reddit: Option<ImportStats>,
    /// 远端快照与上次导入的一致，整段跳过（没下载、没合并）
    pub skipped: bool,
}

#[derive(Serialize)]
pub struct SyncExportResult {
    /// 导出的快照文件路径（未导出的来源为 None）
    pub wallhaven: Option<String>,
    pub reddit: Option<String>,
}

/// 待上传的一份快照：字节 + **导出时刻**该库的文件标记。
///
/// 标记采样点跟着导出走：快照内容对应的正是那一刻的库状态。导出之后若库又被改动，
/// 标记自然与当前 mtime 不符，下次退出会照常上传——方向是保守的。
struct PendingUpload {
    db_path: String,
    bytes: Vec<u8>,
    mark: Option<FileMark>,
}

/// 上传到 OSS 前在内存中持有的两个快照
struct SnapshotBytes {
    wallhaven: Option<PendingUpload>,
    reddit: Option<PendingUpload>,
}

/// 导出单个库的快照到临时目录并读回字节；库不存在时返回 Ok(None)。
///
/// 中转文件用完即删：`export_snapshot` 先把快照写成文件、这里立刻读回内存，之后文件就没用了。
/// 之前只在退出流程里清理整个临时目录，导致**每次手动上传都在 `%TEMP%` 留下一份明文的
/// 完整图库快照**（含全部 URL / hash / 文件名 / permalink），且持续累积占盘。
fn export_snapshot_bytes(
    db_path: &str,
    file_name: &str,
    temp_dir: &std::path::Path,
) -> Result<Option<PendingUpload>, AppError> {
    if !db::db_exists(db_path) {
        return Ok(None);
    }
    let path = temp_dir.join(file_name);
    let result = (|| -> Result<Option<PendingUpload>, AppError> {
        // 先采样再导出：保证基准 mark 不晚于快照内容对应的写入状态。
        // 若导出后才采样，期间落盘的写入会让 mark 变新而快照 bytes 仍是旧的，
        // 下一轮 local_unchanged 就会误判「本地未变」而漏传。
        let mark = sync_state::file_mark(db_path);
        db::export_snapshot(db_path, &path.to_string_lossy())
            .map_err(|e| AppError::Other(format!("导出快照失败 ({file_name}): {e}")))?;
        let bytes = std::fs::read(&path)
            .map_err(|e| AppError::Other(format!("读取快照失败 ({file_name}): {e}")))?;
        Ok(Some(PendingUpload {
            db_path: db_path.to_string(),
            bytes,
            mark,
        }))
    })();
    // 成败都清：读取失败时同样不该把明文快照留在盘上。
    if let Err(e) = std::fs::remove_file(&path) {
        log::warn!("[sync] 清理临时快照失败 {}: {e}", path.display());
    }
    result
}

/// 判断导出目标是否就是本地数据库文件本身。
///
/// 快照文件名固定为 `wallhaven_images.db` / `reddit_images.db`，与数据库同名，
/// 而前端导出对话框的默认目录正是 `db_dir` —— 用户一路确认就会命中同一路径。
/// 那时 `export_snapshot` 会先删掉目标文件（= 本地数据库），数据直接丢失。
///
/// 目标文件通常尚不存在，`canonicalize` 会失败，所以规范化**父目录**后再与文件名拼接比较；
/// 父目录也规范化不了时退化为字符串比较（Windows 路径大小写不敏感）。
///
/// 两侧必须走**同一条**规范化路径：`canonicalize` 在 Windows 上返回 verbatim 路径
/// （`\\?\C:\...`），而 `current_dir()` 返回普通形式，混用会让"同一个文件"比较不相等
/// ——那这道防覆盖守卫就等于不存在。所以相对路径那一支也要 canonicalize 一次。
fn is_same_db_file(db_path: &str, target: &std::path::Path) -> bool {
    fn normalize(p: &std::path::Path) -> Option<std::path::PathBuf> {
        let name = p.file_name()?;
        let parent = p.parent()?;
        let base = if parent.as_os_str().is_empty() {
            std::env::current_dir().ok()?.canonicalize().ok()?
        } else {
            parent.canonicalize().ok()?
        };
        Some(base.join(name))
    }
    let db = std::path::Path::new(db_path);
    match (normalize(db), normalize(target)) {
        (Some(a), Some(b)) => a == b,
        // 兜底比较：Windows 路径大小写不敏感，Linux/macOS 敏感（`a.db` 与 `A.db` 是两个文件）。
        // 这里只在父子目录都规范化失败时才走到，宁可保守也不要漏判。
        _ => {
            let db = db_path.to_string();
            let target = target.to_string_lossy().to_string();
            if cfg!(windows) {
                db.to_lowercase() == target.to_lowercase()
            } else {
                db == target
            }
        }
    }
}

/// 导出两个数据库的快照到指定目录。
/// 文件名固定为 `wallhaven_images.db` / `reddit_images.db`（导入端按同名配对）。
#[tauri::command]
pub async fn export_snapshots(
    state: tauri::State<'_, AppState>,
    dir: String,
) -> Result<SyncExportResult, AppError> {
    log::info!("[CMD] export_snapshots: dir={}", dir);
    let config = load_config(&state)?;

    let wh_db = config.wallhaven_db_path.clone();
    let rd_db = config.reddit_db_path.clone();
    run_blocking(move || {
        let wh_target = std::path::Path::new(&dir).join("wallhaven_images.db");
        let rd_target = std::path::Path::new(&dir).join("reddit_images.db");

        for (db, target) in [(&wh_db, &wh_target), (&rd_db, &rd_target)] {
            if db::db_exists(db) && is_same_db_file(db, target) {
                return Err(AppError::Other(
                    "导出目录不能是本地数据库所在目录（快照文件名与数据库同名，会覆盖数据库文件），请换一个目录".into(),
                ));
            }
        }

        let wallhaven = if db::db_exists(&wh_db) {
            db::export_snapshot(&wh_db, &wh_target.to_string_lossy())
                .map_err(|e| AppError::Other(format!("导出 Wallhaven 快照失败: {e}")))?;
            Some(wh_target.to_string_lossy().to_string())
        } else {
            None
        };
        let reddit = if db::db_exists(&rd_db) {
            db::export_snapshot(&rd_db, &rd_target.to_string_lossy())
                .map_err(|e| AppError::Other(format!("导出 Reddit 快照失败: {e}")))?;
            Some(rd_target.to_string_lossy().to_string())
        } else {
            None
        };

        if wallhaven.is_none() && reddit.is_none() {
            return Err(AppError::Other("两个数据库都不存在，无可导出内容".into()));
        }
        Ok(SyncExportResult { wallhaven, reddit })
    })
    .await
}

/// 从快照文件合并导入。两个路径都可选，但至少提供一个。
#[tauri::command]
pub async fn import_snapshots(
    state: tauri::State<'_, AppState>,
    wallhaven_path: Option<String>,
    reddit_path: Option<String>,
) -> Result<SyncImportResult, AppError> {
    log::info!(
        "[CMD] import_snapshots: wallhaven={:?}, reddit={:?}",
        wallhaven_path,
        reddit_path
    );
    if wallhaven_path.is_none() && reddit_path.is_none() {
        return Err(AppError::Other("未指定任何快照文件".into()));
    }
    let config = load_config(&state)?;

    let wh_db = config.wallhaven_db_path.clone();
    let rd_db = config.reddit_db_path.clone();
    run_blocking(move || {
        // 快照文件不存在的来源直接跳过（容错：用户选的目录里可能只有一个库的快照）
        let wallhaven = match wallhaven_path.filter(|p| std::path::Path::new(p).exists()) {
            Some(path) if db::db_exists(&wh_db) => {
                let stats = db::import_wallhaven_snapshot(&wh_db, &path)
                    .map_err(|e| AppError::Other(format!("导入 Wallhaven 快照失败: {e}")))?;
                db::invalidate_stats(&wh_db);
                Some(stats)
            }
            Some(_) => {
                return Err(AppError::Other(
                    "本地 Wallhaven 数据库不存在，请先初始化再导入".into(),
                ))
            }
            None => None,
        };
        let reddit = match reddit_path.filter(|p| std::path::Path::new(p).exists()) {
            Some(path) if db::db_exists(&rd_db) => {
                let stats = db::import_reddit_snapshot(&rd_db, &path)
                    .map_err(|e| AppError::Other(format!("导入 Reddit 快照失败: {e}")))?;
                db::invalidate_stats(&rd_db);
                Some(stats)
            }
            Some(_) => {
                return Err(AppError::Other(
                    "本地 Reddit 数据库不存在，请先初始化再导入".into(),
                ))
            }
            None => None,
        };
        if wallhaven.is_none() && reddit.is_none() {
            return Err(AppError::Other(
                "所选目录下没有找到快照文件（wallhaven_images.db / reddit_images.db）".into(),
            ));
        }
        Ok(SyncImportResult {
            wallhaven,
            reddit,
            skipped: false,
        })
    })
    .await
}

/// 上传两个库的快照到 OSS（先导出到临时目录再 PUT）。
#[tauri::command]
pub async fn oss_sync_upload(state: tauri::State<'_, AppState>) -> Result<String, AppError> {
    log::info!("[CMD] oss_sync_upload");
    run_oss_upload(&state).await
}

/// 上传快照的实现，命令与退出钩子共用。
pub async fn run_oss_upload(state: &AppState) -> Result<String, AppError> {
    let config = load_config(state)?;
    let oss = OssConfig::from_config(&config)?;

    let client = state
        .http_client
        .lock()
        .map_err(|e| AppError::Other(format!("锁定 HTTP client 失败: {e}")))?
        .clone();

    let wh_db = config.wallhaven_db_path.clone();
    let rd_db = config.reddit_db_path.clone();
    let temp_dir = temp_snapshot_dir();
    let snapshots = run_blocking(move || {
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| AppError::Other(format!("创建临时目录失败: {e}")))?;
        // 兜底清理：export_snapshot_bytes 已经删掉了快照文件本身，这里负责收掉空目录。
        let _snapshot_guard = TempSnapshotGuard(temp_dir.clone());
        let wallhaven = export_snapshot_bytes(&wh_db, "wallhaven_images.db", &temp_dir)?;
        let reddit = export_snapshot_bytes(&rd_db, "reddit_images.db", &temp_dir)?;
        if wallhaven.is_none() && reddit.is_none() {
            return Err(AppError::Other("两个数据库都不存在，无可上传内容".into()));
        }
        Ok(SnapshotBytes { wallhaven, reddit })
    })
    .await?;

    let (wh_key, rd_key) = oss.snapshot_keys();
    let mut done = Vec::new();
    // 上传成功的库才更新簿记：中途某一份失败时整体保持原值，下次仍会重传，
    // 不会出现"以为传过了"却其实没传上去的情况。
    let mut marks: Vec<(String, FileMark)> = Vec::new();
    if let Some(p) = snapshots.wallhaven {
        oss::put_object(&client, &oss, &wh_key, p.bytes).await?;
        done.push("Wallhaven");
        if let Some(m) = p.mark {
            marks.push((p.db_path, m));
        }
    }
    if let Some(p) = snapshots.reddit {
        oss::put_object(&client, &oss, &rd_key, p.bytes).await?;
        done.push("Reddit");
        if let Some(m) = p.mark {
            marks.push((p.db_path, m));
        }
    }
    if !marks.is_empty() {
        sync_state::update(|s| {
            for (path, mark) in marks {
                s.uploaded_marks.insert(path, mark);
            }
        });
    }
    Ok(format!("已上传 {} 快照到 OSS", done.join("、")))
}

/// 从 OSS 拉取快照并合并导入到本地两个库。
#[tauri::command]
pub async fn oss_sync_download(
    state: tauri::State<'_, AppState>,
) -> Result<SyncImportResult, AppError> {
    log::info!("[CMD] oss_sync_download");
    // 手动拉取不跳过：用户可能刚重置过本地库，而 ETag 簿记还在。
    run_oss_download(&state, false).await
}

/// 拉取并合并的实现，命令与启动钩子共用。
///
/// `allow_skip`：远端快照与上次导入一致时，是否允许整段跳过下载与合并。
/// **只有启动时的自动拉取能传 `true`。** 用户手点"从云端拉取"必须传 `false`：
/// 他可能刚把本地库重置/重建过，而 ETag 簿记还在，跳过就会变成"点了拉取却什么都没有"。
pub async fn run_oss_download(
    state: &AppState,
    allow_skip: bool,
) -> Result<SyncImportResult, AppError> {
    let config = load_config(state)?;
    let oss = OssConfig::from_config(&config)?;

    let client = state
        .http_client
        .lock()
        .map_err(|e| AppError::Other(format!("锁定 HTTP client 失败: {e}")))?
        .clone();

    let (wh_key, rd_key) = oss.snapshot_keys();
    let wh_head = oss::head_object(&client, &oss, &wh_key).await?;
    let rd_head = oss::head_object(&client, &oss, &rd_key).await?;
    if !wh_head.exists && !rd_head.exists {
        return Err(AppError::Other(
            "云端没有任何快照，请先在其他电脑上上传".into(),
        ));
    }

    // 远端两份都还是上次成功导入的那一份 → 下载 + 合并必然是空操作，整段跳过。
    // 合并虽然幂等，但**提交会写库**（见 `db::sync::commit_or_rollback`），所以不能指望
    // "合并结果没变化"来兜底：那既多一次无谓写入，又会让退出上传的 mtime 判据永远失效。
    let known = sync_state::load();
    if allow_skip
        && remote_unchanged(&wh_head, &wh_key, &known)
        && remote_unchanged(&rd_head, &rd_key, &known)
    {
        log::info!("[sync] 远端快照与上次导入一致，跳过下载与合并");
        return Ok(SyncImportResult {
            wallhaven: None,
            reddit: None,
            skipped: true,
        });
    }

    let wh_bytes = if wh_head.exists {
        Some(oss::get_object(&client, &oss, &wh_key).await?)
    } else {
        None
    };
    let rd_bytes = if rd_head.exists {
        Some(oss::get_object(&client, &oss, &rd_key).await?)
    } else {
        None
    };

    let wh_db = config.wallhaven_db_path.clone();
    let rd_db = config.reddit_db_path.clone();
    let temp_dir = temp_snapshot_dir();
    run_blocking(move || {
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| AppError::Other(format!("创建临时目录失败: {e}")))?;
        // 快照用完即清（guard 在离开作用域时删目录）
        let _snapshot_guard = TempSnapshotGuard(temp_dir.clone());

        let wallhaven = match wh_bytes {
            Some(bytes) if db::db_exists(&wh_db) => {
                let path = temp_dir.join("wallhaven_images.db");
                std::fs::write(&path, &bytes)
                    .map_err(|e| AppError::Other(format!("写入临时快照失败: {e}")))?;
                let stats = db::import_wallhaven_snapshot(&wh_db, &path.to_string_lossy())
                    .map_err(|e| AppError::Other(format!("导入 Wallhaven 快照失败: {e}")))?;
                db::invalidate_stats(&wh_db);
                Some(stats)
            }
            Some(_) => {
                return Err(AppError::Other(
                    "本地 Wallhaven 数据库不存在，请先初始化再从云端拉取".into(),
                ))
            }
            None => None,
        };

        let reddit = match rd_bytes {
            Some(bytes) if db::db_exists(&rd_db) => {
                let path = temp_dir.join("reddit_images.db");
                std::fs::write(&path, &bytes)
                    .map_err(|e| AppError::Other(format!("写入临时快照失败: {e}")))?;
                let stats = db::import_reddit_snapshot(&rd_db, &path.to_string_lossy())
                    .map_err(|e| AppError::Other(format!("导入 Reddit 快照失败: {e}")))?;
                db::invalidate_stats(&rd_db);
                Some(stats)
            }
            Some(_) => {
                return Err(AppError::Other(
                    "本地 Reddit 数据库不存在，请先初始化再从云端拉取".into(),
                ))
            }
            None => None,
        };

        Ok(SyncImportResult {
            wallhaven,
            reddit,
            skipped: false,
        })
    })
    .await
    .inspect(|_| {
        // 只有整段导入成功后才记 ETag；失败时保持原值，下次仍会重试下载。
        sync_state::update(|s| {
            if wh_head.exists {
                if let Some(e) = &wh_head.etag {
                    s.remote_etags.insert(wh_key.clone(), e.clone());
                }
            }
            if rd_head.exists {
                if let Some(e) = &rd_head.etag {
                    s.remote_etags.insert(rd_key.clone(), e.clone());
                }
            }
        });
    })
}

/// 远端这一份快照是否就是上次成功导入的那一份。
///
/// 远端对象不存在时算"无变化"（没有内容可导）；服务端没给 ETag、或本地没有基线记录时
/// 一律返回 `false`，即保守地重新下载——这个方向判错只会多跑一次同步，不会漏掉数据。
fn remote_unchanged(head: &oss::HeadInfo, key: &str, state: &SyncState) -> bool {
    if !head.exists {
        return true;
    }
    match (head.etag.as_deref(), state.remote_etags.get(key)) {
        (Some(remote), Some(known)) => remote == known,
        _ => false,
    }
}

/// 本地这些库自上次成功上传以来是否都没变过。
///
/// 判据是 `(mtime, size)`：任何真实写入都会改 mtime——WAL 里的变更也会在
/// `maintain_on_exit` 的 checkpoint 之后落到主库上（调用点必须在那之后采样，见 `run_exit_tasks`）。
/// 所以误判方向只会是"以为变了、其实没变"，最多多传一次，**不会漏传**。
fn local_unchanged(db_paths: &[String], state: &SyncState) -> bool {
    let existing: Vec<&String> = db_paths.iter().filter(|p| db::db_exists(p)).collect();
    if existing.is_empty() {
        // 两个库都不存在，本来就没什么可上传的，让调用方走原有的"无内容"分支。
        return false;
    }
    existing.iter().all(|path| {
        match (sync_state::file_mark(path), state.uploaded_marks.get(*path)) {
            (Some(now), Some(prev)) => now == *prev,
            // 没有基线记录（首次上传、路径改过、簿记被删）→ 必须上传
            _ => false,
        }
    })
}

/// 测试 OSS 配置连通性（HEAD 探测快照对象）。
/// 返回人类可读的结果描述，不区分"无快照"与"有快照"为错误。
#[tauri::command]
pub async fn test_oss_config(state: tauri::State<'_, AppState>) -> Result<String, AppError> {
    log::info!("[CMD] test_oss_config");
    let config = load_config(&state)?;
    let oss = OssConfig::from_config(&config)?;

    let client = state
        .http_client
        .lock()
        .map_err(|e| AppError::Other(format!("锁定 HTTP client 失败: {e}")))?
        .clone();

    let (wh_key, _) = oss.snapshot_keys();
    let exists = oss::head_object(&client, &oss, &wh_key).await?.exists;
    Ok(if exists {
        "连接成功，云端已有快照".into()
    } else {
        "连接成功，云端暂无快照（上传后可在此拉取）".into()
    })
}

// ---------------------------------------------------------------------------
// 自动同步钩子（启动拉取 / 退出上传）
// ---------------------------------------------------------------------------

/// 退出自动上传只做一次：否则 `exit()` 触发的第二次 ExitRequested 会再次拦截，形成死循环。
static EXIT_SYNC_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 把合并结果转成一句人类可读的摘要（事件与日志共用）
pub fn format_import_result(r: &SyncImportResult) -> String {
    if r.skipped {
        return "云端快照无变化，已跳过".to_string();
    }
    let mut parts = Vec::new();
    if let Some(s) = r.wallhaven {
        parts.push(format!(
            "Wallhaven 新增 {} 条、恢复 {} 条",
            s.inserted, s.loved
        ));
    }
    if let Some(s) = r.reddit {
        parts.push(format!(
            "Reddit 新增 {} 条、恢复 {} 条",
            s.inserted, s.loved
        ));
    }
    if parts.is_empty() {
        "没有可导入的内容".to_string()
    } else {
        parts.join("；")
    }
}

/// 退出任务只跑一次：`exit()` 触发的第二次 ExitRequested 若再拦截就会死循环。
/// 注意这里**不看配置**——收尾工作（清理临时文件、WAL 归零）无论如何都要做，
/// 是否上传由 `run_exit_tasks` 内部判断。
pub fn begin_exit_tasks() -> bool {
    !EXIT_SYNC_DONE.swap(true, std::sync::atomic::Ordering::SeqCst)
}

/// 删除同步用的临时快照文件（每次上传都会在临时目录留一份）。
pub fn cleanup_temp_snapshots() {
    let dir = std::env::temp_dir().join(TEMP_DIR_NAME);
    if !dir.exists() {
        return;
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => log::info!("[sync] 已清理临时快照目录 {}", dir.display()),
        Err(e) => log::warn!("[sync] 清理临时快照目录失败：{e}"),
    }
}

/// 退出收尾：清临时文件 → WAL 归零 + 更新查询计划 →（按需）上传快照。
/// 本地数据库维护不放进超时（防打断 checkpoint）；所有联网上传（收集库备份 + 原库快照）
/// 共享 20 秒总预算，避免多个串行超时叠加把关闭拖慢到 40 秒以上。
pub async fn run_exit_tasks(handle: tauri::AppHandle) {
    let state = handle.state::<AppState>();
    let config = load_config(&state).ok();

    // 1. 清掉上一轮遗留的临时快照
    cleanup_temp_snapshots();

    // 2. 本地数据库收尾：WAL checkpoint + PRAGMA optimize
    if let Some(cfg) = &config {
        for path in [&cfg.wallhaven_db_path, &cfg.reddit_db_path] {
            match db::maintain_on_exit(path) {
                Ok(()) => log::info!("[exit] 数据库收尾完成：{path}"),
                Err(e) => log::warn!("[exit] 数据库收尾失败（{path}）：{e}"),
            }
        }
        if cfg.custom_auto_backup && db::db_exists(&cfg.custom_db_path) {
            match crate::db::maintain_on_exit(&cfg.custom_db_path) {
                Ok(()) => log::info!("[exit] 收集库收尾完成"),
                Err(e) => log::warn!("[exit] 收集库收尾失败：{e}"),
            }
        }
    }

    // 3. 联网上传阶段：共享一个 20 秒总超时；外层到点取消 future 即停止后续网络等待。
    let network_tasks = async {
        if let Some(cfg) = &config {
            if cfg.custom_auto_backup && db::db_exists(&cfg.custom_db_path) {
                match crate::commands::custom::run_custom_backup(&state).await {
                    Ok(msg) => log::info!("[exit] 收集库自动备份完成：{msg}"),
                    Err(e) => log::warn!("[exit] 收集库自动备份失败：{e}"),
                }
            }
        }

        // 按需上传原库快照；采样点在 WAL checkpoint 之后。
        let auto_upload = config
            .as_ref()
            .map(|c| c.oss_auto_upload_on_exit)
            .unwrap_or(false);
        if !auto_upload {
            return;
        }
        if let Some(cfg) = &config {
            let db_paths = vec![cfg.wallhaven_db_path.clone(), cfg.reddit_db_path.clone()];
            if local_unchanged(&db_paths, &sync_state::load()) {
                log::info!("[sync] 本地数据库自上次上传后无变化，跳过退出上传");
                return;
            }
        }

        log::info!("[sync] 退出自动上传开始");
        match run_oss_upload(&state).await {
            Ok(msg) => {
                log::info!("[sync] 退出自动上传完成：{msg}");
                cleanup_temp_snapshots();
            }
            Err(e) => log::warn!("[sync] 退出自动上传失败：{e}"),
        }
    };

    if tokio::time::timeout(std::time::Duration::from_secs(20), network_tasks)
        .await
        .is_err()
    {
        log::warn!("[exit] 网络收尾超过 20 秒总预算，放弃剩余上传并退出");
        cleanup_temp_snapshots();
    }
}

/// 启动时的自动拉取。失败只记日志，不打断应用启动；
/// 本地库尚未初始化时静默跳过（初始化由前端引导）。
pub async fn auto_sync_on_startup(handle: &tauri::AppHandle) {
    let state = handle.state::<AppState>();
    let config = match load_config(&state) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("[sync] 启动自动拉取：读取配置失败 {e}");
            return;
        }
    };
    if !config.oss_auto_download_on_start {
        return;
    }
    if !db::db_exists(&config.wallhaven_db_path) && !db::db_exists(&config.reddit_db_path) {
        log::info!("[sync] 启动自动拉取：本地数据库尚未初始化，跳过");
        return;
    }

    log::info!("[sync] 启动自动拉取开始");
    match run_oss_download(&state, true).await {
        Ok(r) => {
            let msg = format_import_result(&r);
            log::info!("[sync] 启动自动拉取完成：{msg}");
            let _ = handle.emit("sync-completed", msg);
        }
        Err(e) => {
            log::warn!("[sync] 启动自动拉取失败：{e}");
            let _ = handle.emit("sync-failed", e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同目录 + 同文件名必须被识别出来（这正是"导出到 db_dir 会覆盖数据库"的场景）。
    /// 目标路径写法刻意与 db 路径不同，用来验证走的不是字符串比较而是规范化比较。
    #[test]
    fn detects_target_pointing_at_the_same_db_file() {
        let base = std::env::temp_dir().join("rustwallhub-sync-guard");
        std::fs::create_dir_all(&base).expect("创建临时目录失败");
        let db = base.join("wallhaven_images.db");
        let target = base.join(".").join("wallhaven_images.db");
        assert!(is_same_db_file(&db.to_string_lossy(), &target));
    }

    /// 另一个目录下的同名文件不能被误判（否则正常的跨目录导出会被拒绝）。
    #[test]
    fn other_directory_is_not_flagged() {
        let base = std::env::temp_dir();
        let db = base.join("rustwallhub-guard-a").join("wallhaven_images.db");
        let target = base.join("rustwallhub-guard-b").join("wallhaven_images.db");
        assert!(!is_same_db_file(&db.to_string_lossy(), &target));
    }

    /// 远端"是否与上次导入一致"的判断：任何不确定的情况都必须保守地判为"变了"。
    #[test]
    fn remote_unchanged_only_when_etag_matches() {
        const KEY: &str = "prefix/wallhaven_images.db";
        let head = |etag: Option<&str>| oss::HeadInfo {
            exists: true,
            etag: etag.map(str::to_string),
        };

        let mut st = SyncState::default();
        // 首次同步：没有基线 → 必须下载
        assert!(!remote_unchanged(&head(Some("e1")), KEY, &st));

        st.remote_etags.insert(KEY.into(), "e1".into());
        assert!(remote_unchanged(&head(Some("e1")), KEY, &st), "一致 → 跳过");
        assert!(
            !remote_unchanged(&head(Some("e2")), KEY, &st),
            "远端变了 → 必须下载"
        );
        assert!(
            !remote_unchanged(&head(None), KEY, &st),
            "服务端没给 ETag → 保守重下"
        );
        assert!(
            !remote_unchanged(&head(Some("e1")), "other/wallhaven_images.db", &st),
            "改了 prefix 后不能命中旧记录"
        );
        assert!(
            remote_unchanged(&oss::HeadInfo::default(), KEY, &st),
            "远端对象不存在 → 没有内容可导，视为无变化"
        );
    }

    /// 退出上传的跳过判据：只有**每个存在的库**都有对得上的标记才允许跳过。
    #[test]
    fn local_unchanged_requires_matching_marks_for_every_existing_db() {
        let dir = tempfile::TempDir::new().unwrap();
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let paths = vec![
            a.to_string_lossy().to_string(),
            b.to_string_lossy().to_string(),
        ];

        let mut st = SyncState::default();
        assert!(!local_unchanged(&paths, &st), "没有基线 → 必须上传");

        st.uploaded_marks
            .insert(paths[0].clone(), sync_state::file_mark(&paths[0]).unwrap());
        assert!(!local_unchanged(&paths, &st), "只记了一半 → 仍必须上传");

        st.uploaded_marks
            .insert(paths[1].clone(), sync_state::file_mark(&paths[1]).unwrap());
        assert!(local_unchanged(&paths, &st), "两个库都对得上才跳过");

        std::fs::write(&b, b"yy").unwrap();
        assert!(!local_unchanged(&paths, &st), "有一个库变了 → 必须上传");

        let missing = dir.path().join("missing.db").to_string_lossy().to_string();
        assert!(
            !local_unchanged(&[missing], &st),
            "库都不存在时返回 false，交给原有的\"无内容\"分支处理"
        );
    }
}
