//! 真实 OSS 端到端测试：直接调用收集库的核心业务函数与备份函数打阿里云。
//!
//! 默认 `#[ignore]`，只在开发者机器显式执行：
//! `cargo test --lib e2e_custom_oss_flow -- --ignored --nocapture`
//!
//! 隔离保证：
//! - 读 `%APPDATA%\rustwallhub\config.json` 的 OSS 凭据（只在进程内用，不打印）；
//! - 本地收集目录/数据库全部放在 `tempfile::TempDir` 下，绝不碰真实 `背景` 或配置；
//! - OSS 用独立前缀 `custom-backup-test-<毫秒>/`，绝不碰真实 `custom-backup/` 和根快照；
//! - 结束用 V1 签名 DELETE 清掉本次测试产生的全部对象并核对删除结果。

use super::*;
use crate::db;
use crate::oss::OssConfig;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn make_jpeg(seed: u8) -> Vec<u8> {
    let mut img = image::RgbImage::new(48, 32);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([
            seed.wrapping_add(x as u8),
            seed.wrapping_mul(3).wrapping_add(y as u8),
            200,
        ]);
    }
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Jpeg)
        .unwrap();
    buf.into_inner()
}

fn build_state(cfg: AppConfig) -> AppState {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(40))
        .build()
        .unwrap();
    AppState {
        config_path: Mutex::new(PathBuf::from("test-config.json")),
        file_cache: Mutex::new(None),
        cancel_flag: Mutex::new(std::collections::HashMap::new()),
        http_client: Mutex::new(client),
        config_cache: Mutex::new(Some(Arc::new(cfg))),
    }
}

async fn oss_delete_key(
    client: &reqwest::Client,
    oss: &OssConfig,
    key: &str,
) -> Result<u16, String> {
    type HmacSha1 = Hmac<Sha1>;
    let date = httpdate::fmt_http_date(SystemTime::now());
    let resource = format!("/{}/{}", oss.bucket, key);
    let sts = format!("DELETE\n\n\n{date}\n{resource}");
    let mut mac = HmacSha1::new_from_slice(oss.access_key_secret.as_bytes()).unwrap();
    mac.update(sts.as_bytes());
    let sig = B64.encode(mac.finalize().into_bytes());
    let url = format!("https://{}.{}/{}", oss.bucket, oss.endpoint, key);
    let resp = client
        .delete(&url)
        .header("Date", &date)
        .header(
            "Authorization",
            format!("OSS {}:{}", oss.access_key_id, sig),
        )
        .send()
        .await
        .map_err(|e| format!("DELETE 网络错误: {e}"))?;
    let code = resp.status().as_u16();
    if (200..300).contains(&code) || code == 404 {
        Ok(code)
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(format!("HTTP {code}: {body}"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "hits real OSS via local config; run explicitly with -- --ignored"]
async fn e2e_custom_oss_flow() {
    let cfg_path = PathBuf::from(std::env::var("APPDATA").expect("APPDATA set"))
        .join("rustwallhub")
        .join("config.json");
    let raw = std::fs::read_to_string(&cfg_path).expect("读取本机 config.json");
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    assert!(!s("oss_endpoint").is_empty(), "本机未配置 OSS，无法跑 e2e");

    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let test_prefix = format!("custom-backup-test-{epoch}");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let save1 = root.join("dev1").to_string_lossy().to_string();
    let db1 = root
        .join("db1")
        .join("custom_images.db")
        .to_string_lossy()
        .to_string();
    let save2 = root.join("dev2").to_string_lossy().to_string();
    let db2 = root
        .join("db2")
        .join("custom_images.db")
        .to_string_lossy()
        .to_string();
    let wh_save = root.join("wh").to_string_lossy().to_string();
    let rd_save = root.join("rd").to_string_lossy().to_string();
    let wh_db = root.join("wh.db").to_string_lossy().to_string();
    let rd_db = root.join("rd.db").to_string_lossy().to_string();
    for d in [
        save1.as_str(),
        wh_save.as_str(),
        rd_save.as_str(),
        root.join("db1").to_string_lossy().as_ref(),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }

    let img1_bytes = make_jpeg(11);
    let img2_bytes = make_jpeg(57);
    let img3_bytes = make_jpeg(99);
    let img_sub_bytes = make_jpeg(141);
    let h1 = downloader::compute_md5(&img1_bytes);
    let h2 = downloader::compute_md5(&img2_bytes);
    let h3 = downloader::compute_md5(&img3_bytes);
    let hs = downloader::compute_md5(&img_sub_bytes);

    let p1 = root.join("src").join("a1.jpg");
    let p2 = root.join("src").join("a2.jpg");
    let p3 = root.join("src").join("a3.jpg");
    std::fs::create_dir_all(p1.parent().unwrap()).unwrap();
    std::fs::write(&p1, &img1_bytes).unwrap();
    std::fs::write(&p2, &img2_bytes).unwrap();
    std::fs::write(&p3, &img3_bytes).unwrap();

    db::init_wallhaven_db(&wh_db).unwrap();
    db::records::insert_wallhaven_image(
        &wh_db,
        "wh-test-1",
        "w3.jpg",
        &h3,
        "https://example.com/w3.jpg",
        "https://example.com/",
        "48x32",
    )
    .unwrap();

    let base_cfg = AppConfig {
        oss_endpoint: s("oss_endpoint"),
        oss_bucket: s("oss_bucket"),
        oss_access_key_id: s("oss_access_key_id"),
        oss_access_key_secret: s("oss_access_key_secret"),
        proxy_url: String::new(),
        request_timeout: 40,
        wallhaven_save_dir: wh_save.clone(),
        reddit_save_dir: rd_save.clone(),
        wallhaven_db_path: wh_db.clone(),
        reddit_db_path: rd_db.clone(),
        thumbnails_dir: root.join("thumbs1").to_string_lossy().to_string(),
        custom_save_dir: save1.clone(),
        custom_db_path: db1.clone(),
        custom_oss_prefix: test_prefix.clone(),
        custom_auto_backup: false,
        oss_auto_upload_on_exit: false,
        oss_auto_download_on_start: false,
        ..AppConfig::default()
    };

    let oss_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let oss_cfg = OssConfig::from_config(&base_cfg).unwrap();
    let mut cleanup_keys: Vec<String> = Vec::new();
    for h in [&h1, &h2, &h3, &hs] {
        cleanup_keys.push(base_cfg.custom_image_key(&format!("{h}.jpg")));
    }
    cleanup_keys.push(base_cfg.custom_snapshot_key());

    let state1 = build_state(base_cfg.clone());

    let run_result: Result<(), String> = async {
        // 0. 未初始化前读取不静默建库。
        let pre = custom_library_inner(&state1, None, None, None)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(
            !pre.db_exists && pre.total == 0 && !Path::new(&db1).exists(),
            "读取不得隐式建库"
        );

        // 1. 外部导入：h1、h2 入库，Wallhaven 已有的 h3 被排除；源文件保留。
        let imp = import_custom_files_inner(
            &state1,
            vec![
                p1.to_string_lossy().to_string(),
                p2.to_string_lossy().to_string(),
                p3.to_string_lossy().to_string(),
            ],
        )
        .await
        .map_err(|e| format!("import 失败: {e:?}"))?;
        assert_eq!(imp.imported, 2, "应导入 h1、h2 两张");
        assert!(imp.skipped >= 1, "h3 应按 Wallhaven hash 排除");
        assert!(p1.exists() && p3.exists(), "外部导入只复制不删源文件");

        // 2. 手动备份（run_custom_backup，后台自动任务调的也是它）→ OSS 对象与快照真实存在。
        let msg = run_custom_backup(&state1)
            .await
            .map_err(|e| format!("手动备份失败: {e:?}"))?;
        println!("[E2E] manual backup: {msg}");
        for h in [&h1, &h2] {
            let key = base_cfg.custom_image_key(&format!("{h}.jpg"));
            let head = oss::head_object(&oss_client, &oss_cfg, &key)
                .await
                .map_err(|e| format!("{e:?}"))?;
            assert!(head.exists, "OSS 应存在对象 {key}");
        }
        let snap_head = oss::head_object(&oss_client, &oss_cfg, &base_cfg.custom_snapshot_key())
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(snap_head.exists, "OSS 应存在收集库快照");
        let list_after_bak = custom_library_inner(&state1, None, None, None)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(list_after_bak.unbacked, 0, "备份后未备份数应清零");

        // 3. 自动开关打开时，增量备份只传未备份新图；扫描不递归子目录。
        let mut auto_cfg = base_cfg.clone();
        auto_cfg.custom_auto_backup = true;
        *state1.config_cache.lock().unwrap() = Some(Arc::new(auto_cfg.clone()));
        let sub_dir = Path::new(&save1).join("wallhaven");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(sub_dir.join("sub-only.jpg"), &img_sub_bytes).unwrap();
        let scan = scan_custom_folder_inner(&state1)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            scan.imported, 0,
            "扫描根目录不应收录子目录 wallhaven/sub-only.jpg"
        );

        let img_new_bytes = make_jpeg(201);
        let h_new = downloader::compute_md5(&img_new_bytes);
        cleanup_keys.push(auto_cfg.custom_image_key(&format!("{h_new}.jpg")));
        std::fs::write(
            Path::new(&save1).join(format!("{h_new}.jpg")),
            &img_new_bytes,
        )
        .unwrap();
        let scan2 = scan_custom_folder_inner(&state1)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(scan2.imported, 1, "根目录新图应被扫描入库");
        // 扫描代码已把本地新图写入待备份状态；这里调自动/手动共用的备份执行体并验证幂等。
        run_custom_backup(&state1)
            .await
            .map_err(|e| format!("自动备份执行失败: {e:?}"))?;
        let key_new = auto_cfg.custom_image_key(&format!("{h_new}.jpg"));
        let head_new = oss::head_object(&oss_client, &oss_cfg, &key_new)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(head_new.exists, "新扫描图片应已增量上传到 OSS");
        let sub_known = db::custom::get_custom_hashes(&db1).unwrap();
        assert!(!sub_known.contains(&hs), "子目录里的图片绝不能被扫描入库");

        // 4. 不喜欢 img2：本地进回收站，云端备份对象保留；快照更新 love=0。
        let img2_local_name = format!("{h2}.jpg");
        let marked = dislike_custom_files_inner(&state1, vec![img2_local_name.clone()])
            .await
            .map_err(|e| format!("dislike 失败: {e:?}"))?;
        assert_eq!(marked, 1);
        assert!(
            !Path::new(&save1).join(&img2_local_name).exists(),
            "不喜欢的本地文件应移入回收站"
        );
        let img2_cloud = oss::head_object(
            &oss_client,
            &oss_cfg,
            &base_cfg.custom_image_key(&format!("{h2}.jpg")),
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
        assert!(img2_cloud.exists, "不喜欢不能删除 OSS 上的备份对象");
        run_custom_backup(&state1)
            .await
            .map_err(|e| format!("同步 dislike 快照失败: {e:?}"))?;

        // 5. 同机拉取：直接删本地 img1 原图（保持 love=1）→ 拉云端 → img1 回来，不喜欢的 img2 不回来。
        std::fs::remove_file(Path::new(&save1).join(format!("{h1}.jpg"))).unwrap();
        let pull1 = pull_custom_from_cloud_inner(&state1)
            .await
            .map_err(|e| format!("pull 失败: {e:?}"))?;
        println!("[E2E] same-device pull: {}", pull1.message);
        assert!(
            Path::new(&save1).join(format!("{h1}.jpg")).exists(),
            "丢失的喜欢图应从云端拉回"
        );
        assert!(
            !Path::new(&save1).join(&img2_local_name).exists(),
            "不喜欢项绝不能从云端拉回来"
        );

        // 6. 全新设备：拉云端只拉喜欢项；本地标不喜欢再拉，不被云端复活。
        let mut cfg2 = base_cfg.clone();
        cfg2.custom_save_dir = save2.clone();
        cfg2.custom_db_path = db2.clone();
        cfg2.thumbnails_dir = root.join("thumbs2").to_string_lossy().to_string();
        std::fs::create_dir_all(&save2).unwrap();
        let state2 = build_state(cfg2.clone());

        let pull_dev2 = pull_custom_from_cloud_inner(&state2)
            .await
            .map_err(|e| format!("设备2 首次拉取失败: {e:?}"))?;
        println!("[E2E] device2 pull: {}", pull_dev2.message);
        assert!(
            Path::new(&save2).join(format!("{h1}.jpg")).exists(),
            "设备2 应拉到喜欢图 img1"
        );
        assert!(
            !Path::new(&save2).join(&img2_local_name).exists(),
            "设备2 不应拉到已不喜欢的 img2"
        );

        let m2 = dislike_custom_files_inner(&state2, vec![format!("{h1}.jpg")])
            .await
            .map_err(|e| format!("设备2 dislike 失败: {e:?}"))?;
        assert_eq!(m2, 1);
        assert!(!Path::new(&save2).join(format!("{h1}.jpg")).exists());
        pull_custom_from_cloud_inner(&state2)
            .await
            .map_err(|e| format!("设备2 二次拉取失败: {e:?}"))?;
        assert!(
            !Path::new(&save2).join(format!("{h1}.jpg")).exists(),
            "设备2 本地已不喜欢，拉云端绝不能把云端 love=1 的图复活回来"
        );
        let (_, total_dev2, _, _) =
            db::custom::list_custom_images(&db2, &save2, 48, 0, None).unwrap();
        assert_eq!(total_dev2, 1, "设备2 剩余喜欢项应只有扫描新图那张");

        Ok(())
    }
    .await;

    let mut cleanup_errs = Vec::new();
    for key in &cleanup_keys {
        if let Err(e) = oss_delete_key(&oss_client, &oss_cfg, key).await {
            cleanup_errs.push(format!("{key}: {e}"));
        }
    }
    for p in [&db1, &db2, &wh_db] {
        db::invalidate_connection(p);
    }

    if let Err(e) = run_result {
        panic!("E2E 断言失败: {e}（清理错误: {:?}）", cleanup_errs);
    }
    assert!(
        cleanup_errs.is_empty(),
        "OSS 测试对象清理失败: {:?}",
        cleanup_errs
    );
    println!("[E2E] 全部断言通过，OSS 测试对象已清理（前缀 {test_prefix}）");
}
