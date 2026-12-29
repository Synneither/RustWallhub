//! 数据库层单元测试（拆分前位于 db.rs 末尾，整体搬移至此）。

use super::*;
use tempfile::TempDir;

struct TestDb {
    _dir: TempDir,
    path: String,
}

impl TestDb {
    fn wallhaven() -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.db").to_string_lossy().to_string();
        init_wallhaven_db(&path).unwrap();
        Self { _dir: dir, path }
    }

    fn reddit() -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.db").to_string_lossy().to_string();
        init_reddit_db(&path).unwrap();
        Self { _dir: dir, path }
    }

    fn path(&self) -> &str {
        &self.path
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }
}

#[test]
fn test_init_wallhaven_db() {
    let db = TestDb::wallhaven();
    let count: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn test_init_reddit_db() {
    let db = TestDb::reddit();
    let count: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn test_insert_wallhaven_image() {
    let db = TestDb::wallhaven();
    assert!(insert_wallhaven_image(
        db.path(),
        "wh001",
        "wh001.jpg",
        "abc123",
        "https://wh.cc/i/wh001",
        "https://wh.cc/s/wh001",
        "1920x1080"
    )
    .unwrap());
}

#[test]
fn test_insert_wallhaven_duplicate() {
    let db = TestDb::wallhaven();
    assert!(
        insert_wallhaven_image(db.path(), "wh001", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap()
    );
    assert!(
        !insert_wallhaven_image(db.path(), "wh001", "b.jpg", "h2", "u2", "s2", "1920x1080")
            .unwrap()
    );
}

#[test]
fn test_get_existing_wallhaven_ids() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "b.jpg", "h2", "u2", "s2", "3840x2160").unwrap();
    let ids = get_existing_wallhaven_ids(db.path()).unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().any(|v| v == "id1"));
}

#[test]
fn test_count_missing() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();

    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.jpg"), b"fake").unwrap();
    assert_eq!(
        count_missing(db.path(), &dir.path().to_string_lossy()).unwrap(),
        0
    );

    std::fs::remove_file(dir.path().join("a.jpg")).unwrap();
    assert_eq!(
        count_missing(db.path(), &dir.path().to_string_lossy()).unwrap(),
        1
    );
}

#[test]
fn test_insert_reddit_image() {
    let db = TestDb::reddit();
    assert!(insert_reddit_image(
        db.path(),
        "img.jpg",
        "def456",
        "https://reddit.com/img.jpg",
        "title",
        "/r/123"
    )
    .unwrap());
}

#[test]
fn test_insert_reddit_duplicate_url() {
    let db = TestDb::reddit();
    assert!(insert_reddit_image(
        db.path(),
        "a.jpg",
        "h1",
        "https://reddit.com/1",
        "t",
        "/r/1"
    )
    .unwrap());
    assert!(!insert_reddit_image(
        db.path(),
        "b.jpg",
        "h2",
        "https://reddit.com/1",
        "t",
        "/r/2"
    )
    .unwrap());
}

#[test]
fn test_get_existing_reddit_urls() {
    let db = TestDb::reddit();
    insert_reddit_image(
        db.path(),
        "a.jpg",
        "h1",
        "https://reddit.com/1",
        "t1",
        "/r/1",
    )
    .unwrap();
    insert_reddit_image(
        db.path(),
        "b.jpg",
        "h2",
        "https://reddit.com/2",
        "t2",
        "/r/2",
    )
    .unwrap();
    assert_eq!(get_existing_reddit_urls(db.path()).unwrap().len(), 2);
}

#[test]
fn test_get_db_stats() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "b.jpg", "h2", "u2", "s2", "3840x2160").unwrap();
    // 文件不存在 → love=1 但缺失 = 2
    let img_dir = TempDir::new().unwrap();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.total, 2);
    assert_eq!(stats.love, 2);
    assert_eq!(stats.dislike, 2);
    // 创建其中一个文件 → 缺失 = 1
    std::fs::write(img_dir.path().join("a.jpg"), b"fake").unwrap();
    // 这里是直接写磁盘、不走任何 DB 写路径，所以不会触发 invalidate_stats。
    // 显式清缓存，避免读到上一步缓存进去的旧统计（统计缓存有 10s TTL）。
    clear_stats_caches();
    clear_dir_listings();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.dislike, 1);
}

#[test]
fn test_stats_cache_invalidated_by_insert() {
    let db = TestDb::wallhaven();
    let img_dir = TempDir::new().unwrap();
    let dir = img_dir.path().to_string_lossy().to_string();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();

    let first = get_db_stats(db.path(), &dir).unwrap();
    assert_eq!(first.total, 1);
    // 写入新记录后，即使统计缓存刚生成，也应立即看到 total=2。
    insert_wallhaven_image(db.path(), "id2", "b.jpg", "h2", "u2", "s2", "3840x2160").unwrap();
    let second = get_db_stats(db.path(), &dir).unwrap();
    assert_eq!(second.total, 2);
}

#[test]
fn test_query_does_not_create_db() {
    // 核心语义：数据库不存在时，任何查询都必须报错且不得创建文件
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missing.db");
    let dir_str = dir.path().to_string_lossy().to_string();
    let db_str = db_path.to_string_lossy().to_string();
    assert!(get_db_stats(&db_str, &dir_str).is_err());
    assert!(!db_path.exists(), "查询不应创建数据库文件");
    assert!(!db_exists(&db_str));
}

#[test]
fn test_mark_dislike_and_restore_wallhaven() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "keep.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "gone.jpg", "h2", "u2", "s2", "3840x2160").unwrap();

    let img_dir = TempDir::new().unwrap();
    std::fs::write(img_dir.path().join("keep.jpg"), b"fake").unwrap();
    assert_eq!(
        mark_missing_dislike_wallhaven(db.path(), &img_dir.path().to_string_lossy()).unwrap(),
        1
    );

    assert_eq!(
        get_db_stats(db.path(), &img_dir.path().to_string_lossy())
            .unwrap()
            .love,
        1
    );
    assert_eq!(restore_love_db(db.path()).unwrap(), 1);
    assert_eq!(
        get_db_stats(db.path(), &img_dir.path().to_string_lossy())
            .unwrap()
            .love,
        2
    );
}

#[test]
fn test_delete_records_by_names() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "gone.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "keep.jpg", "h2", "u2", "s2", "3840x2160").unwrap();

    let img_dir = TempDir::new().unwrap();
    let dir = img_dir.path().to_string_lossy().to_string();
    // 先把统计灌进缓存，用来验证删除后缓存确实被失效（否则页面仍显示 2 条）。
    assert_eq!(get_db_stats(db.path(), &dir).unwrap().total, 2);

    // 只删指定的名字；不在库里的名字静默跳过，返回值是真实删除的行数。
    let deleted = delete_records_by_names(
        db.path(),
        &["gone.jpg".to_string(), "not-in-db.jpg".to_string()],
    )
    .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(
        get_all_filenames(db.path()).unwrap(),
        vec!["keep.jpg".to_string()]
    );
    assert_eq!(get_db_stats(db.path(), &dir).unwrap().total, 1);

    // 空列表是 no-op，不应该报错（前端在全不选时也会走同一条路径）。
    assert_eq!(delete_records_by_names(db.path(), &[]).unwrap(), 0);
}

#[test]
fn test_wallhaven_missing_love_toggle() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();

    let img_dir = TempDir::new().unwrap();
    std::fs::write(img_dir.path().join("a.jpg"), b"data").unwrap();
    assert_eq!(get_wallhaven_missing_love(db.path()).unwrap().len(), 1);

    std::fs::remove_file(img_dir.path().join("a.jpg")).unwrap();
    mark_missing_dislike_wallhaven(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(get_wallhaven_missing_love(db.path()).unwrap().len(), 0);
}

#[test]
fn test_reddit_missing_love() {
    let db = TestDb::reddit();
    insert_reddit_image(
        db.path(),
        "a.jpg",
        "h1",
        "https://reddit.com/1",
        "t1",
        "/r/1",
    )
    .unwrap();

    let img_dir = TempDir::new().unwrap();
    std::fs::write(img_dir.path().join("a.jpg"), b"data").unwrap();
    assert_eq!(get_reddit_missing_love(db.path()).unwrap().len(), 1);
}
#[test]
fn test_get_wallhaven_images_pagination() {
    let db = TestDb::wallhaven();
    for i in 0..5 {
        insert_wallhaven_image(
            db.path(),
            &format!("id{i}"),
            &format!("{i}.jpg"),
            &format!("h{i}"),
            &format!("u{i}"),
            &format!("s{i}"),
            "1920x1080",
        )
        .unwrap();
    }
    assert_eq!(get_wallhaven_images(db.path(), 2, 0).unwrap().len(), 2);
    assert_eq!(get_wallhaven_images(db.path(), 10, 0).unwrap().len(), 5);
}

#[test]
fn test_get_all_images_paged_merges_and_paginates() {
    // 两个库放在同一个临时目录，模拟真实的 db_dir 布局
    let dir = TempDir::new().unwrap();
    let wh = dir
        .path()
        .join("wallhaven_images.db")
        .to_string_lossy()
        .to_string();
    let rd = dir
        .path()
        .join("reddit_images.db")
        .to_string_lossy()
        .to_string();
    init_wallhaven_db(&wh).unwrap();
    init_reddit_db(&rd).unwrap();

    for i in 0..4 {
        insert_wallhaven_image(
            &wh,
            &format!("w{i}"),
            &format!("w{i}.jpg"),
            &format!("wh{i}"),
            &format!("wu{i}"),
            &format!("ws{i}"),
            "1920x1080",
        )
        .unwrap();
    }
    for i in 0..3 {
        insert_reddit_image(
            &rd,
            &format!("r{i}.jpg"),
            &format!("rh{i}"),
            &format!("ru{i}"),
            &format!("rt{i}"),
            &format!("rp{i}"),
        )
        .unwrap();
    }

    // 合并后共 7 条
    let all = get_all_images_paged(&wh, &rd, 100, 0).unwrap();
    assert_eq!(all.len(), 7);

    // source 字段能区分两个库
    let sources: std::collections::HashSet<String> = all.iter().map(|r| r.source.clone()).collect();
    assert!(sources.contains("wallhaven"));
    assert!(sources.contains("reddit"));

    // 分页结果不重叠、不遗漏
    let p1 = get_all_images_paged(&wh, &rd, 3, 0).unwrap();
    let p2 = get_all_images_paged(&wh, &rd, 3, 3).unwrap();
    let p3 = get_all_images_paged(&wh, &rd, 3, 6).unwrap();
    assert_eq!((p1.len(), p2.len(), p3.len()), (3, 3, 1));
    let mut names: Vec<String> = p1
        .iter()
        .chain(p2.iter())
        .chain(p3.iter())
        .map(|r| r.name.clone())
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 7, "分页存在重叠或遗漏: {names:?}");

    // 深分页越界返回空
    assert_eq!(get_all_images_paged(&wh, &rd, 10, 100).unwrap().len(), 0);

    // reddit 库缺失时退化为单库查询
    let nonexistent = dir.path().join("nope.db").to_string_lossy().to_string();
    assert_eq!(
        get_all_images_paged(&wh, &nonexistent, 100, 0)
            .unwrap()
            .len(),
        4
    );

    // 重复调用次序必须完全一致（归并是纯函数式的，不依赖连接上的挂载状态）
    let baseline: Vec<String> = all.iter().map(|r| r.name.clone()).collect();
    for _ in 0..3 {
        let again: Vec<String> = get_all_images_paged(&wh, &rd, 100, 0)
            .unwrap()
            .iter()
            .map(|r| r.name.clone())
            .collect();
        assert_eq!(again, baseline, "同一查询重复调用结果次序应稳定");
    }

    // 逐条翻页必须恰好覆盖全部 7 条、不重不漏，且次序与整页查询一致。
    // 两库的 id 都从 1 自增、created_at 精度只到秒，(created_at, id) 跨库必然出现并列；
    // 归并若缺一个确定性的 tiebreaker，这里就会出现重复行或漏行。
    let mut stepped: Vec<String> = Vec::new();
    for off in 0..7 {
        let page = get_all_images_paged(&wh, &rd, 1, off).unwrap();
        assert_eq!(page.len(), 1, "offset={off} 应恰好返回一条");
        stepped.push(page[0].name.clone());
    }
    assert_eq!(stepped, baseline, "逐条翻页的次序应与整页查询一致");
    assert!(get_all_images_paged(&wh, &rd, 1, 7).unwrap().is_empty());
}

#[test]
fn test_mark_dislike_by_name_wallhaven() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    assert!(mark_dislike_by_name(db.path(), "a.jpg").unwrap());
    let img_dir = TempDir::new().unwrap();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.love, 0);
    // 手动不喜欢 → love=0，不计入缺失（缺失只看 love=1 且文件不存在）
    assert_eq!(stats.dislike, 0);
}

#[test]
fn test_mark_dislike_by_name_nonexistent() {
    let db = TestDb::wallhaven();
    assert!(!mark_dislike_by_name(db.path(), "noexist.jpg").unwrap());
}

#[test]
fn test_mark_dislike_by_names_batch() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "b.jpg", "h2", "u2", "s2", "3840x2160").unwrap();
    let names = vec![
        "a.jpg".to_string(),
        "b.jpg".to_string(),
        "c.jpg".to_string(),
    ];
    assert_eq!(mark_dislike_by_names(db.path(), &names).unwrap(), 2);
    let stats = get_db_stats(db.path(), "/nonexistent-dir").unwrap();
    assert_eq!(stats.love, 0);
}

#[test]
fn test_get_wallhaven_missing_files_with_dir() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(
        db.path(),
        "id1",
        "exists.jpg",
        "h1",
        "u1",
        "s1",
        "1920x1080",
    )
    .unwrap();
    insert_wallhaven_image(
        db.path(),
        "id2",
        "missing.jpg",
        "h2",
        "u2",
        "s2",
        "3840x2160",
    )
    .unwrap();

    let img_dir = TempDir::new().unwrap();
    std::fs::write(img_dir.path().join("exists.jpg"), b"real file").unwrap();

    let missing =
        get_wallhaven_missing_files(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].name, "missing.jpg");
}

#[test]
fn test_get_all_filenames() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "a.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(db.path(), "id2", "b.png", "h2", "u2", "s2", "3840x2160").unwrap();
    let names = get_all_filenames(db.path()).unwrap();
    assert_eq!(names.len(), 2);
    assert!(names.iter().any(|v| v == "a.jpg"));
    assert!(names.iter().any(|v| v == "b.png"));
}

#[test]
fn test_get_missing_files_excludes_disliked() {
    let db = TestDb::wallhaven();
    insert_wallhaven_image(db.path(), "id1", "liked.jpg", "h1", "u1", "s1", "1920x1080").unwrap();
    insert_wallhaven_image(
        db.path(),
        "id2",
        "disliked.jpg",
        "h2",
        "u2",
        "s2",
        "3840x2160",
    )
    .unwrap();

    let img_dir = TempDir::new().unwrap();
    // 标记 dislike 为不喜欢
    mark_dislike_by_name(db.path(), "disliked.jpg").unwrap();

    let missing =
        get_wallhaven_missing_files(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].name, "liked.jpg");
}

#[test]
fn test_open_migrates_legacy_duplicate_indexes() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("legacy.db").to_string_lossy().to_string();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE images (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                wallhaven_id TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                hash TEXT NOT NULL UNIQUE,
                url TEXT NOT NULL UNIQUE,
                source_url TEXT,
                resolution TEXT,
                love INTEGER NOT NULL DEFAULT 1,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            );
            CREATE INDEX idx_url ON images(url);
            CREATE INDEX idx_hash ON images(hash);
            CREATE INDEX idx_wallhaven_id ON images(wallhaven_id);",
    )
    .unwrap();
    drop(conn);

    // 任意查询路径触发 open()，应一次性清理旧版冗余索引。
    let _ = get_db_stats(&path, "/nonexistent-dir").unwrap();
    let conn = Connection::open(&path).unwrap();
    let mut stmt = conn.prepare("PRAGMA index_list(images)").unwrap();
    let indexes: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .filter_map(|name| name.ok())
        .collect();
    assert!(!indexes.iter().any(|name| name == "idx_url"));
    assert!(!indexes.iter().any(|name| name == "idx_hash"));
    assert!(!indexes.iter().any(|name| name == "idx_wallhaven_id"));
}

#[test]
fn test_love_column_migration() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("migrate.db").to_string_lossy().to_string();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE images (id INTEGER PRIMARY KEY, name TEXT, hash TEXT, url TEXT, stable INTEGER DEFAULT 1);").unwrap();
    ensure_love_column(&conn).unwrap();
    let mut stmt = conn.prepare("PRAGMA table_info(images)").unwrap();
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .unwrap()
        .filter_map(|c| c.ok())
        .collect();
    assert!(cols.iter().any(|v| v == "love"));
}

#[test]
fn test_clean_stale_thumbnails() {
    let save_dir = TempDir::new().unwrap();
    let thumb_dir = TempDir::new().unwrap();
    let td = thumb_dir.path().to_path_buf();
    std::fs::write(td.join("orphan.jpg"), b"fake").unwrap();
    assert!(clean_stale_thumbnails(&td.to_string_lossy(), &save_dir.path().to_string_lossy()) > 0);
}

#[test]
fn test_clean_stale_thumbnails_keeps_valid() {
    let save_dir = TempDir::new().unwrap();
    let thumb_dir = TempDir::new().unwrap();
    let td = thumb_dir.path().to_path_buf();
    std::fs::write(save_dir.path().join("valid.jpg"), b"data").unwrap();
    // 必须用**当前**编码标记的文件名：无标记/旧格式一律按过期清理（见下条测试）
    std::fs::write(td.join("valid__w480.q85.webp"), b"thumb").unwrap();
    assert_eq!(
        clean_stale_thumbnails(&td.to_string_lossy(), &save_dir.path().to_string_lossy()),
        0,
        "原图存在且编码为当前的缩略图不应被清理"
    );
    assert!(td.join("valid__w480.q85.webp").exists());
}

#[test]
fn test_clean_stale_thumbnails_keeps_dpr_format() {
    let save_dir = TempDir::new().unwrap();
    let thumb_dir = TempDir::new().unwrap();
    let td = thumb_dir.path().to_path_buf();
    std::fs::write(save_dir.path().join("valid.jpg"), b"data").unwrap();
    std::fs::write(td.join("valid__w480.q85.webp"), b"thumb").unwrap();
    std::fs::write(td.join("orphan__w480.q85.webp"), b"thumb").unwrap();
    assert_eq!(
        clean_stale_thumbnails(&td.to_string_lossy(), &save_dir.path().to_string_lossy()),
        1,
        "原图存在的缩略图不应被清理，孤儿缩略图应被清理"
    );
    assert!(td.join("valid__w480.q85.webp").exists());
    assert!(!td.join("orphan__w480.q85.webp").exists());
}

/// 换有损编码前生成的无标记缓存必须被回收：新参数下它们永远不会再被读取
/// （`ensure_thumbnail_inner` 查的是带标记的新文件名），留着只会白占磁盘。
#[test]
fn test_clean_stale_thumbnails_removes_legacy_encoding() {
    let save_dir = TempDir::new().unwrap();
    let thumb_dir = TempDir::new().unwrap();
    let td = thumb_dir.path().to_path_buf();
    // 原图都在，差别只在编码标记：过期标记必须清、当前标记必须留
    for name in ["a.jpg", "b.jpg"] {
        std::fs::write(save_dir.path().join(name), b"data").unwrap();
    }
    std::fs::write(td.join("a__w720.webp"), b"legacy-lossless").unwrap(); // 无标记
    std::fs::write(td.join("a__w720.q70.webp"), b"old-quality").unwrap(); // 旧质量参数
    std::fs::write(td.join("a__w720.q85.webp"), b"current").unwrap();
    std::fs::write(td.join("b.jpg"), b"ancient-format").unwrap(); // 更早的格式

    let cleaned = clean_stale_thumbnails(&td.to_string_lossy(), &save_dir.path().to_string_lossy());

    assert_eq!(cleaned, 3, "无标记、旧质量、旧格式各一个应被清理");
    assert!(
        td.join("a__w720.q85.webp").exists(),
        "当前编码的缩略图不能被误删"
    );
    assert!(!td.join("a__w720.webp").exists());
    assert!(!td.join("a__w720.q70.webp").exists());
    assert!(!td.join("b.jpg").exists());
}

/// 档位清理只在显式传 `keep_min_dpr`（用户点「清理缩略图」）时生效；
/// 传 `None`（启动时的自动清理）不能碰档位——用户换个网格密度可能马上要用到。
#[test]
fn test_clean_stale_thumbnails_floor_is_opt_in() {
    let save_dir = TempDir::new().unwrap();
    let thumb_dir = TempDir::new().unwrap();
    let td = thumb_dir.path().to_path_buf();
    std::fs::write(save_dir.path().join("a.jpg"), b"data").unwrap();
    for w in [240, 480, 720] {
        std::fs::write(td.join(format!("a__w{w}.q85.webp")), b"thumb").unwrap();
    }

    // 保守模式：三档都是当前编码 + 原图存在 → 一个都不删
    assert_eq!(
        clean_stale_thumbnails(&td.to_string_lossy(), &save_dir.path().to_string_lossy()),
        0
    );
    assert_eq!(std::fs::read_dir(&td).unwrap().count(), 3);

    // 积极模式（floor = dpr3 → 720）：w240 / w480 被回收
    let cleaned = clean_stale_thumbnails_keeping(
        &td.to_string_lossy(),
        &save_dir.path().to_string_lossy(),
        Some(3),
    );
    assert_eq!(cleaned, 2);
    assert!(td.join("a__w720.q85.webp").exists());
    assert!(!td.join("a__w240.q85.webp").exists());
    assert!(!td.join("a__w480.q85.webp").exists());
}

#[test]
fn test_insert_wallhaven_batch() {
    let db = TestDb::wallhaven();
    let images = vec![
        (
            "id1".into(),
            "a.jpg".into(),
            "h1".into(),
            "u1".into(),
            "s1".into(),
            "1920x1080".into(),
        ),
        (
            "id2".into(),
            "b.jpg".into(),
            "h2".into(),
            "u2".into(),
            "s2".into(),
            "3840x2160".into(),
        ),
        (
            "id3".into(),
            "c.png".into(),
            "h3".into(),
            "u3".into(),
            "s3".into(),
            "2560x1440".into(),
        ),
    ];
    let (added, skipped) = insert_wallhaven_images_batch(db.path(), &images).unwrap();
    assert_eq!(added, 3);
    assert_eq!(skipped, 0);

    // 文件均不存在 → 缺失 = 3
    let img_dir = TempDir::new().unwrap();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.total, 3);
    assert_eq!(stats.love, 3);
    assert_eq!(stats.dislike, 3);
}

#[test]
fn test_insert_wallhaven_batch_with_duplicates() {
    let db = TestDb::wallhaven();
    let images = vec![
        (
            "dup".into(),
            "a.jpg".into(),
            "h1".into(),
            "u1".into(),
            "s1".into(),
            "1080p".into(),
        ),
        (
            "dup".into(),
            "b.jpg".into(),
            "h2".into(),
            "u2".into(),
            "s2".into(),
            "4k".into(),
        ),
        (
            "id2".into(),
            "c.jpg".into(),
            "h3".into(),
            "u3".into(),
            "s3".into(),
            "2k".into(),
        ),
    ];
    let (added, skipped) = insert_wallhaven_images_batch(db.path(), &images).unwrap();
    assert_eq!(added, 2);
    assert_eq!(skipped, 1);

    // Verify the duplicate was the second one (same wallhaven_id)
    let ids = get_existing_wallhaven_ids(db.path()).unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().any(|v| v == "dup"));
    assert!(ids.iter().any(|v| v == "id2"));
}

#[test]
fn test_insert_wallhaven_batch_skips_duplicate_hash() {
    let db = TestDb::wallhaven();
    // Two entries with the same hash — second should be skipped
    let images = vec![
        (
            "id1".into(),
            "a.jpg".into(),
            "same_hash".into(),
            "u1".into(),
            "s1".into(),
            "1080p".into(),
        ),
        (
            "id2".into(),
            "b.jpg".into(),
            "same_hash".into(),
            "u2".into(),
            "s2".into(),
            "4k".into(),
        ),
    ];
    let (added, skipped) = insert_wallhaven_images_batch(db.path(), &images).unwrap();
    assert_eq!(added, 1);
    assert_eq!(skipped, 1);

    let img_dir = TempDir::new().unwrap();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.total, 1);
}

#[test]
fn test_insert_wallhaven_batch_empty() {
    let db = TestDb::wallhaven();
    let images: Vec<(String, String, String, String, String, String)> = vec![];
    let (added, skipped) = insert_wallhaven_images_batch(db.path(), &images).unwrap();
    assert_eq!(added, 0);
    assert_eq!(skipped, 0);

    let img_dir = TempDir::new().unwrap();
    let stats = get_db_stats(db.path(), &img_dir.path().to_string_lossy()).unwrap();
    assert_eq!(stats.total, 0);
}

/* ── 快照导出 / 导入合并 ── */

#[test]
fn test_export_snapshot_creates_valid_db() {
    let db = TestDb::wallhaven();
    insert_wallhaven_images_batch(
        db.path(),
        &[(
            "id1".into(),
            "a.jpg".into(),
            "h1".into(),
            "u1".into(),
            "s1".into(),
            "1920x1080".into(),
        )],
    )
    .unwrap();

    let dir = TempDir::new().unwrap();
    let snap = dir.path().join("snap.db").to_string_lossy().to_string();
    export_snapshot(db.path(), &snap).unwrap();
    assert!(dir.path().join("snap.db").exists());

    // 快照本身可读且包含数据
    let count: i64 = Connection::open(&snap)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);

    // 覆盖已存在的目标文件也能成功
    export_snapshot(db.path(), &snap).unwrap();
}

#[test]
fn test_import_wallhaven_snapshot_merge() {
    // 本地库：id1 正常、id2 被标记 dislike
    let db = TestDb::wallhaven();
    insert_wallhaven_images_batch(
        db.path(),
        &[
            (
                "id1".into(),
                "a.jpg".into(),
                "h1".into(),
                "u1".into(),
                "s1".into(),
                "1920x1080".into(),
            ),
            (
                "id2".into(),
                "b.jpg".into(),
                "h2".into(),
                "u2".into(),
                "s2".into(),
                "1920x1080".into(),
            ),
        ],
    )
    .unwrap();
    db.conn()
        .execute("UPDATE images SET love = 0 WHERE wallhaven_id = 'id2'", [])
        .unwrap();

    // 快照库：id2 love=1（另一台机器上还喜欢）、id3 新记录、id1 也存在
    let snap_dir = TempDir::new().unwrap();
    let snap = snap_dir
        .path()
        .join("snap.db")
        .to_string_lossy()
        .to_string();
    init_wallhaven_db(&snap).unwrap();
    let snap_conn = Connection::open(&snap).unwrap();
    for (wid, name, hash, love) in [
        ("id1", "a.jpg", "h1", 1),
        ("id2", "b.jpg", "h2", 1),
        ("id3", "c.jpg", "h3", 1),
    ] {
        snap_conn
            .execute(
                "INSERT INTO images (wallhaven_id, name, hash, url, source_url, resolution, love)
                     VALUES (?1, ?2, ?3, ?4, ?5, '1080p', ?6)",
                rusqlite::params![
                    wid,
                    name,
                    hash,
                    format!("u-{wid}"),
                    format!("s-{wid}"),
                    love
                ],
            )
            .unwrap();
    }

    let stats = import_wallhaven_snapshot(db.path(), &snap).unwrap();
    assert_eq!(stats.inserted, 1, "只应插入 id3");
    assert_eq!(stats.loved, 1, "id2 应被恢复为 love=1");

    let conn = db.conn();
    let (love2, total): (i64, i64) = conn
        .query_row(
            "SELECT
                    (SELECT love FROM images WHERE wallhaven_id = 'id2'),
                    (SELECT COUNT(*) FROM images)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(love2, 1);
    assert_eq!(total, 3);
}

#[test]
fn test_import_reddit_snapshot_merge() {
    let db = TestDb::reddit();
    db.conn()
        .execute(
            "INSERT INTO images (name, hash, url) VALUES ('a.jpg', 'h1', 'u1')",
            [],
        )
        .unwrap();
    db.conn()
        .execute("UPDATE images SET love = 0 WHERE hash = 'h1'", [])
        .unwrap();

    let snap_dir = TempDir::new().unwrap();
    let snap = snap_dir
        .path()
        .join("snap.db")
        .to_string_lossy()
        .to_string();
    init_reddit_db(&snap).unwrap();
    Connection::open(&snap)
            .unwrap()
            .execute(
                "INSERT INTO images (name, hash, url, love) VALUES ('a.jpg', 'h1', 'u1', 1), ('b.jpg', 'h2', 'u2', 1)",
                [],
            )
            .unwrap();

    let stats = import_reddit_snapshot(db.path(), &snap).unwrap();
    assert_eq!(stats.inserted, 1);
    assert_eq!(stats.loved, 1);

    let (love1, total): (i64, i64) = db
        .conn()
        .query_row(
            "SELECT (SELECT love FROM images WHERE hash = 'h1'), (SELECT COUNT(*) FROM images)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(love1, 1);
    assert_eq!(total, 2);
}

#[test]
fn test_import_snapshot_rejects_non_database_file() {
    let db = TestDb::wallhaven();
    let dir = TempDir::new().unwrap();
    let bogus = dir.path().join("bogus.db");
    std::fs::write(&bogus, "not a database").unwrap();

    let result = import_wallhaven_snapshot(db.path(), &bogus.to_string_lossy());
    assert!(result.is_err(), "导入非数据库文件应报错");
}

/// 主库内容签名：先 checkpoint 把 WAL 落进主库，再对文件字节取 sha1。
///
/// **必须先 checkpoint**：写入先落在 WAL 里，不 checkpoint 的话主库文件看起来"没变"，
/// 下面那两个测试就永远抓不到问题。
fn db_signature(path: &str) -> String {
    maintain_on_exit(path).expect("checkpoint 失败");
    raw_signature(path)
}

/// 不做任何收尾，直接读文件字节的 sha1。
fn raw_signature(path: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(std::fs::read(path).expect("读取数据库文件失败"));
    format!("{:x}", h.finalize())
}

/// 无变化的导入不能写库。
///
/// 合并的两条语句本身是幂等的，但"跑过语句 + COMMIT"即使一条行都没改也会改写数据库文件
/// （实测 `COMMIT` 会改、`ROLLBACK` 不会）。那个写入会让上游基于 mtime 的"无需上传"判断
/// 永远失效——每次拉取都把本地库标记成已改动，于是退出时又传一遍，多设备之间来回互传。
#[test]
fn test_import_unchanged_wallhaven_snapshot_does_not_write_db() {
    let db = TestDb::wallhaven();
    insert_wallhaven_images_batch(
        db.path(),
        &[(
            "id1".into(),
            "a.jpg".into(),
            "h1".into(),
            "u1".into(),
            "s1".into(),
            "1920x1080".into(),
        )],
    )
    .unwrap();

    // 快照就是本地库自己的拷贝 → 合并必然 0 变化
    let snap_dir = TempDir::new().unwrap();
    let snap = snap_dir
        .path()
        .join("snap.db")
        .to_string_lossy()
        .to_string();
    export_snapshot(db.path(), &snap).unwrap();

    let before = db_signature(db.path());
    let stats = import_wallhaven_snapshot(db.path(), &snap).unwrap();
    assert_eq!(
        (stats.inserted, stats.loved),
        (0, 0),
        "快照与本地完全一致，应报告 0 变化"
    );
    assert_eq!(
        db_signature(db.path()),
        before,
        "无变化的导入不应改写数据库文件（否则退出上传的 mtime 判据会永远失效）"
    );
}

/// 同上，覆盖 Reddit 那条独立调用路径。
#[test]
fn test_import_unchanged_reddit_snapshot_does_not_write_db() {
    let db = TestDb::reddit();
    db.conn()
        .execute(
            "INSERT INTO images (name, hash, url) VALUES ('a.jpg', 'h1', 'u1')",
            [],
        )
        .unwrap();

    let snap_dir = TempDir::new().unwrap();
    let snap = snap_dir
        .path()
        .join("snap.db")
        .to_string_lossy()
        .to_string();
    export_snapshot(db.path(), &snap).unwrap();

    let before = db_signature(db.path());
    let stats = import_reddit_snapshot(db.path(), &snap).unwrap();
    assert_eq!((stats.inserted, stats.loved), (0, 0));
    assert_eq!(
        db_signature(db.path()),
        before,
        "无变化的导入不应改写数据库文件"
    );
}

#[test]
fn test_custom_images_merge_and_no_implicit_db_creation() {
    let dir = std::env::temp_dir().join(format!("rw-custom-merge-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cu_path = dir.join("custom.db");
    let cu_str = cu_path.to_str().unwrap().to_string();
    assert!(!cu_path.exists());
    assert!(get_custom_images_paged(&cu_str, 10, 0).unwrap().is_empty());
    assert!(!cu_path.exists(), "查询不存在的收集库绝不静默建文件");
    let three =
        get_all_three_images_paged("nonexistent-wh.db", "nonexistent-rd.db", &cu_str, 10, 0)
            .unwrap();
    assert!(three.is_empty());
    assert!(!cu_path.exists());

    {
        let conn = rusqlite::Connection::open(&cu_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE images (id INTEGER PRIMARY KEY, name TEXT, hash TEXT, resolution TEXT, love INTEGER, created_at TEXT);
             INSERT INTO images (name, hash, resolution, love, created_at) VALUES ('a.jpg', 'h1', '1920x1080', 1, '2099-01-01 00:00:00');",
        )
        .unwrap();
    }
    let custom_only = get_custom_images_paged(&cu_str, 10, 0).unwrap();
    assert_eq!(custom_only.len(), 1);
    assert_eq!(custom_only[0].source, "custom");
    assert_eq!(custom_only[0].resolution, "1920x1080");
    let _ = std::fs::remove_file(&cu_path);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn test_stats_cache_hits_and_invalidates() {
    let dir = std::env::temp_dir().join(format!("rw-stats-cache-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("wallhaven.db");
    let db_str = db_path.to_str().unwrap().to_string();
    let save_str = dir.to_str().unwrap().to_string();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE images (id INTEGER PRIMARY KEY, name TEXT, love INTEGER, created_at TEXT);").unwrap();
    }
    assert_eq!(get_db_stats(&db_str, &save_str).unwrap().total, 0);
    // 绕过写路径直接改库：10 秒 TTL 内第二次读应命中缓存（证明缓存真的生效）。
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("INSERT INTO images (name, love) VALUES ('x.jpg', 1)", [])
            .unwrap();
    }
    assert_eq!(get_db_stats(&db_str, &save_str).unwrap().total, 0);
    // 主动失效后应立即看到新行。
    invalidate_stats(&db_str);
    assert_eq!(get_db_stats(&db_str, &save_str).unwrap().total, 1);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_dir(&dir);
}
