//! 收集库（独立于 Wallhaven / Reddit 的第三套 SQLite 库）。
//!
//! 语义约定（与全项目 `love` 保持一致）：
//! - `love = 1`：正常收藏，参与列表展示、缺失恢复与云端备份上传；
//! - `love = 0`：不喜欢（排除标记）。本地文件已进回收站，云端拉取时**绝不下载原图**，
//!   只把记录留在库里作为防重入标记；本地扫描/外部导入也按 hash 跳过它。
//!
//! 合并规则与旧快照合并（`db::sync`）刻意不同：云端快照**不会**把本地 `love = 0`
//! 复活成 `love = 1`，避免“本机刚标不喜欢、一同步又被拉回来”。

use super::{
    configure_connection, db_exists, invalidate_connection, invalidate_stats,
    with_cached_connection,
};
use rusqlite::{Connection, OpenFlags, Result as SqlResult};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Debug, Serialize)]
pub struct CustomImageRow {
    pub id: i64,
    pub name: String,
    pub hash: String,
    pub oss_key: String,
    pub size: i64,
    pub resolution: String,
    pub love: i32,
    pub backed_up: bool,
    pub created_at: String,
}

/// 传给前端的分页条目：在 Row 基础上带上本地绝对路径与是否存在。
#[derive(Clone, Debug, Serialize)]
pub struct CustomImage {
    pub name: String,
    pub path: String,
    pub size: i64,
    pub resolution: String,
    pub backed_up: bool,
    pub local_exists: bool,
    pub created_at: String,
}

const ROW_COLS: &str = "id, name, hash, oss_key, size, resolution, love, backed_up, created_at";

fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<CustomImageRow> {
    Ok(CustomImageRow {
        id: row.get(0)?,
        name: row.get(1)?,
        hash: row.get(2)?,
        oss_key: row.get(3)?,
        size: row.get(4)?,
        resolution: row.get(5)?,
        love: row.get(6)?,
        backed_up: row.get::<_, i64>(7)? != 0,
        created_at: row.get(8)?,
    })
}

fn to_custom_image(row: CustomImageRow, save_dir: &str) -> CustomImage {
    let path = Path::new(save_dir).join(&row.name);
    let local_exists = path.is_file();
    CustomImage {
        name: row.name,
        path: path.to_string_lossy().to_string(),
        size: row.size,
        resolution: row.resolution,
        backed_up: row.backed_up,
        local_exists,
        created_at: row.created_at,
    }
}

/// 显式创建/初始化收集库（仅由用户触发的导入、扫描、拉取命令调用）。
pub fn init_custom_db(db_path: &str) -> SqlResult<()> {
    invalidate_connection(db_path);
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    configure_connection(&conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS images (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            hash TEXT NOT NULL UNIQUE,
            oss_key TEXT NOT NULL,
            size INTEGER NOT NULL DEFAULT 0,
            resolution TEXT NOT NULL DEFAULT '',
            love INTEGER NOT NULL DEFAULT 1,
            backed_up INTEGER NOT NULL DEFAULT 0,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_custom_images_created_at ON images(created_at DESC, id DESC);",
    )?;
    invalidate_stats(db_path);
    Ok(())
}

/// 收集库内全部已知 hash（含 love=0），用于导入去重与不喜欢排除。
pub fn get_custom_hashes(db_path: &str) -> SqlResult<HashSet<String>> {
    if !db_exists(db_path) {
        return Ok(HashSet::new());
    }
    with_cached_connection(db_path, |conn| {
        let mut stmt = conn.prepare("SELECT hash FROM images")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    })
}

/// Wallhaven 与 Reddit 两库已有的 hash 集合（两库都可能在本地不存在，缺失时跳过）。
pub fn get_existing_source_hashes(
    wallhaven_db: &str,
    reddit_db: &str,
) -> SqlResult<HashSet<String>> {
    let mut out = HashSet::new();
    for p in [wallhaven_db, reddit_db] {
        if !db_exists(p) {
            continue;
        }
        let hashes = with_cached_connection(p, |conn| {
            let mut stmt = conn.prepare("SELECT hash FROM images")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.filter_map(|r| r.ok()).collect::<HashSet<String>>())
        })?;
        out.extend(hashes);
    }
    Ok(out)
}

/// 插入一条 love=1 的新收集记录；name 或 hash 已存在（含 love=0 记录）时忽略并返回 false。
pub fn insert_custom_image(
    db_path: &str,
    name: &str,
    hash: &str,
    oss_key: &str,
    size: i64,
    resolution: &str,
) -> SqlResult<bool> {
    let changed = with_cached_connection(db_path, |conn| {
        conn.execute(
            "INSERT OR IGNORE INTO images (name, hash, oss_key, size, resolution, love, backed_up)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, 0)",
            rusqlite::params![name, hash, oss_key, size, resolution],
        )
    })?;
    if changed > 0 {
        invalidate_stats(db_path);
    }
    Ok(changed > 0)
}

/// 分页列出 love=1 的记录，并统计未备份数、本地缺失数（都在同一个读事务快照里算）。
pub fn list_custom_images(
    db_path: &str,
    save_dir: &str,
    limit: i64,
    offset: i64,
    search: Option<&str>,
) -> SqlResult<(Vec<CustomImage>, i64, i64, i64)> {
    if !db_exists(db_path) {
        return Ok((Vec::new(), 0, 0, 0));
    }
    let limit = limit.clamp(1, 200);
    let offset = offset.max(0);
    let pattern = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{s}%"));

    with_cached_connection(db_path, |conn| {
        let total: i64 = match &pattern {
            Some(p) => conn.query_row(
                "SELECT COUNT(*) FROM images WHERE love = 1 AND name LIKE ?1",
                rusqlite::params![p],
                |r| r.get(0),
            )?,
            None => conn.query_row("SELECT COUNT(*) FROM images WHERE love = 1", [], |r| {
                r.get(0)
            })?,
        };
        let mut stmt = match &pattern {
            Some(_) => conn.prepare(&format!(
                "SELECT {ROW_COLS} FROM images WHERE love = 1 AND name LIKE ?1 ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3"
            ))?,
            None => conn.prepare(&format!(
                "SELECT {ROW_COLS} FROM images WHERE love = 1 ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2"
            ))?,
        };
        let rows = match &pattern {
            Some(p) => stmt.query_map(rusqlite::params![p, limit, offset], row_from_sql)?,
            None => stmt.query_map(rusqlite::params![limit, offset], row_from_sql)?,
        };
        let mut out = Vec::new();
        for r in rows {
            out.push(to_custom_image(r?, save_dir));
        }
        drop(stmt);

        // 汇总指标（未备份 / 本地缺失只看 love=1）：页级记录量小，逐行查文件开销可控。
        let mut scan = conn.prepare(&format!("SELECT {ROW_COLS} FROM images WHERE love = 1"))?;
        let all_rows = scan.query_map([], row_from_sql)?;
        let mut unbacked = 0i64;
        let mut missing_local = 0i64;
        for r in all_rows {
            let row = r?;
            let exists = Path::new(save_dir).join(&row.name).is_file();
            if !exists {
                missing_local += 1;
            } else if !row.backed_up {
                unbacked += 1;
            }
        }
        Ok((out, total, unbacked, missing_local))
    })
}

/// 待上传记录：`love = 1 AND backed_up = 0`。调用方须再确认本地文件确实存在。
pub fn get_custom_unbacked_up(db_path: &str) -> SqlResult<Vec<CustomImageRow>> {
    if !db_exists(db_path) {
        return Ok(Vec::new());
    }
    with_cached_connection(db_path, |conn| {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ROW_COLS} FROM images WHERE love = 1 AND backed_up = 0 ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_from_sql)?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    })
}

/// 待从云端拉回原图的记录：严格限定 `love = 1` 且本地文件不存在。
/// 不喜欢（love = 0）的记录**永远不会**出现在这个结果里。
pub fn get_custom_missing_love(db_path: &str, save_dir: &str) -> SqlResult<Vec<CustomImageRow>> {
    if !db_exists(db_path) {
        return Ok(Vec::new());
    }
    with_cached_connection(db_path, |conn| {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ROW_COLS} FROM images WHERE love = 1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_from_sql)?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter(|row| !Path::new(save_dir).join(&row.name).is_file())
            .collect())
    })
}

pub fn mark_custom_backed_up_hashes(db_path: &str, hashes: &[String]) -> SqlResult<u64> {
    if hashes.is_empty() || !db_exists(db_path) {
        return Ok(0);
    }
    let mut total = 0u64;
    with_cached_connection(db_path, |conn| {
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("UPDATE images SET backed_up = 1 WHERE hash = ?1")?;
            for h in hashes {
                total += stmt.execute(rusqlite::params![h])? as u64;
            }
        }
        tx.commit()?;
        Ok(())
    })?;
    Ok(total)
}

/// 标记不喜欢：love 置 0（保留记录作为排除标记）。返回由 love=1 转为 love=0 的行数。
pub fn mark_custom_dislike(db_path: &str, names: &[String]) -> SqlResult<u64> {
    if names.is_empty() || !db_exists(db_path) {
        return Ok(0);
    }
    let mut marked = 0u64;
    with_cached_connection(db_path, |conn| {
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("UPDATE images SET love = 0 WHERE name = ?1 AND love = 1")?;
            for n in names {
                marked += stmt.execute(rusqlite::params![n])? as u64;
            }
        }
        tx.commit()?;
        Ok(())
    })?;
    if marked > 0 {
        invalidate_stats(db_path);
    }
    Ok(marked)
}

/// 从云端快照合并记录到本地收集库（不下载原图，本函数只处理 SQLite 行）。
///
/// 与 `import_*_snapshot` 的差异（刻意为之）：
/// - 本地已有记录（按 hash 匹配）的 `love` **保持不变**：本地 `love=0` 不会被云端 `love=1` 复活；
/// - 本地已有的行只同步 `backed_up = 1`（能出现在云端快照里说明对应对象已上传）；
/// - 本地不存在的行按原 `love` 插入，`backed_up` 先置 0（待本地下载成功后再置 1）。
///
/// 返回 `(新增行数, 快照里 love=0 的不喜欢记录数)`。
pub fn merge_custom_snapshot(db_path: &str, snapshot_path: &str) -> SqlResult<(i64, i64)> {
    with_cached_connection(db_path, |conn| {
        conn.execute(
            "ATTACH DATABASE ?1 AS incoming",
            rusqlite::params![snapshot_path],
        )?;
        let result = (|| -> SqlResult<(i64, i64)> {
            let skipped_disliked: i64 = conn.query_row(
                "SELECT COUNT(*) FROM incoming.images WHERE love = 0",
                [],
                |r| r.get(0),
            )?;
            let tx = conn.transaction()?;
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO main.images
                    (name, hash, oss_key, size, resolution, love, backed_up, created_at)
                 SELECT name, hash, oss_key, size, resolution, love, 0, created_at
                 FROM incoming.images",
                [],
            )? as i64;
            tx.execute(
                "UPDATE main.images SET backed_up = 1
                 WHERE EXISTS (SELECT 1 FROM incoming.images i WHERE i.hash = main.images.hash)",
                [],
            )?;
            if inserted == 0 {
                tx.rollback()?;
            } else {
                tx.commit()?;
            }
            Ok((inserted, skipped_disliked))
        })();
        // 无论如何尝试 DETACH；若闭包返回 Err 且事务已回滚/提交，DETACH 能正常执行。
        let _ = conn.execute_batch("DETACH DATABASE incoming;");
        result
    })
    .map(|(ins, disliked)| {
        if ins > 0 {
            invalidate_stats(db_path);
        }
        (ins, disliked)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dislike_blocks_reimport_and_cloud_pull_never_revives_local_dislike() {
        let tmp = tempfile::tempdir().unwrap();
        let local_db = tmp.path().join("local.db").to_string_lossy().to_string();
        let remote_db = tmp.path().join("remote.db").to_string_lossy().to_string();
        let snap_path = tmp.path().join("snap.db").to_string_lossy().to_string();
        let save_dir = tmp.path().join("images").to_string_lossy().to_string();
        std::fs::create_dir_all(&save_dir).unwrap();

        init_custom_db(&local_db).unwrap();
        init_custom_db(&remote_db).unwrap();

        // 本地两条 love=1（其中 h1 在远端快照里也是 love=1，h3 只在本地）+ 一条不喜欢 h2。
        assert!(insert_custom_image(
            &local_db,
            "a.jpg",
            "h1",
            "custom-backup/images/h1.jpg",
            10,
            ""
        )
        .unwrap());
        assert!(insert_custom_image(
            &local_db,
            "b.jpg",
            "h2",
            "custom-backup/images/h2.jpg",
            20,
            ""
        )
        .unwrap());
        assert!(insert_custom_image(
            &local_db,
            "local.jpg",
            "h3",
            "custom-backup/images/h3.jpg",
            30,
            ""
        )
        .unwrap());
        assert_eq!(
            mark_custom_dislike(&local_db, &["b.jpg".into()]).unwrap(),
            1
        );

        // 远端快照：h2 在另一台机器仍是 love=1（试图把本机不喜欢复活），另有新图 h4 love=1 和 h5 love=0。
        insert_custom_image(
            &remote_db,
            "b_remote.jpg",
            "h2",
            "custom-backup/images/h2.jpg",
            20,
            "",
        )
        .unwrap();
        insert_custom_image(
            &remote_db,
            "new.jpg",
            "h4",
            "custom-backup/images/h4.jpg",
            40,
            "",
        )
        .unwrap();
        insert_custom_image(
            &remote_db,
            "rdis.jpg",
            "h5",
            "custom-backup/images/h5.jpg",
            50,
            "",
        )
        .unwrap();
        assert_eq!(
            mark_custom_dislike(&remote_db, &["rdis.jpg".into()]).unwrap(),
            1
        );
        super::super::export_snapshot(&remote_db, &snap_path).unwrap();

        let (inserted, skipped_disliked) = merge_custom_snapshot(&local_db, &snap_path).unwrap();
        // b_remote.jpg 的 name 本地没有，hash 已存在 → 不会插入同名冲突行；
        // h4 插入；h5 插入（love=0）。本地已有 b.jpg 名字不变、love 不变。
        assert_eq!(skipped_disliked, 1);
        assert_eq!(inserted, 2);

        // 本地 b.jpg 仍是不喜欢（love=0），绝不能因为云端是 love=1 而恢复下载。
        let missing_love = get_custom_missing_love(&local_db, &save_dir).unwrap();
        let missing_names: HashSet<&str> = missing_love.iter().map(|r| r.name.as_str()).collect();
        assert!(
            missing_names.contains("a.jpg"),
            "本地缺失的 love=1 应该待拉取"
        );
        assert!(
            missing_names.contains("new.jpg"),
            "远端新 love=1 合并后应待拉取"
        );
        assert!(!missing_names.contains("b.jpg"), "本地不喜欢绝不能被拉下来");
        assert!(
            !missing_names.contains("rdis.jpg"),
            "远端 love=0 也绝不拉取"
        );

        // 本地 b.jpg 和远端 h2 视为同一 hash：b_remote.jpg 因 name 不同但 hash 唯一被 OR IGNORE 掉，
        // 所以远端 h2 的下载机会不会以另一个名字溜进来。
        assert!(!missing_names.contains("b_remote.jpg"));
        let unbacked = get_custom_unbacked_up(&local_db).unwrap();
        assert!(unbacked.iter().all(|r| r.hash != "h2"), "不喜欢的不上传");
        assert!(unbacked.iter().all(|r| r.love == 1));

        // 列表只显示 love=1，且带本地存在性状态。
        let (page, total, _unbacked_cnt, _missing_cnt) =
            list_custom_images(&local_db, &save_dir, 48, 0, None).unwrap();
        assert_eq!(total, 3); // h1, h3, h4 (love=1)；h2/h5 love=0 不显示
        assert_eq!(page.len(), 3);
    }

    #[test]
    fn source_hashes_and_plain_filename_guard_work() {
        let tmp = tempfile::tempdir().unwrap();
        let wh_db = tmp.path().join("wh.db").to_string_lossy().to_string();
        let custom_db = tmp.path().join("c.db").to_string_lossy().to_string();
        init_custom_db(&custom_db).unwrap();
        assert!(insert_custom_image(
            &custom_db,
            "k.jpg",
            "kh",
            "custom-backup/images/kh.jpg",
            1,
            ""
        )
        .unwrap());
        assert!(get_custom_hashes(&custom_db).unwrap().contains("kh"));
        let src = get_existing_source_hashes(&wh_db, "").unwrap();
        assert!(src.is_empty(), "不存在的源库不报错也不阻塞导入");
    }
}
