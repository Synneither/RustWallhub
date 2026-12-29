/**
 * 后端命令与事件的类型化封装。
 * 函数名与 Rust 侧命令名保持一致，便于对照。
 */
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { convertFileSrc } from "@tauri-apps/api/core";
import type {
  ActiveWallpaper,
  AppConfig,
  CleanThumbnailsResult,
  DatabaseStatus,
  DownloadCompletePayload,
  DownloadProgressPayload,
  ImageDownloadedPayload,
  ImageInfo,
  ImageRecord,
  LocalImageList,
  OrphanFile,
  Source,
  StatsResponse,
  SyncExportResult,
  SyncImportResult,
  ThumbnailBatch,
  UpdateInfo,
  UpdateProgressPayload,
  WallhavenSearchResult,
  WallhavenSelected,
} from "../types";

/* ════════════ settings ════════════ */

export const getConfig = () => invoke<AppConfig>("get_config");

export const saveSettings = (config: AppConfig) =>
  invoke<void>("save_settings", { config });

export const getStats = () => invoke<StatsResponse>("get_stats");

export const checkDatabases = () => invoke<DatabaseStatus>("check_databases");

export const initDatabases = () => invoke<string[]>("init_databases");

export const checkUpdate = () => invoke<UpdateInfo>("check_update");

export const installUpdate = () => invoke<void>("install_update");

/* ════════════ wallhaven ════════════ */

export const searchWallhaven = (page = 1) =>
  invoke<WallhavenSearchResult>("search_wallhaven", { page });

export const downloadWallhavenSelected = (images: WallhavenSelected[]) =>
  invoke<string>("download_wallhaven_selected", { images });

/* ════════════ reddit ════════════ */

export const startRedditDownload = () => invoke<string>("start_reddit_download");

/* ════════════ download ════════════ */

export const recoverDatabaseFiles = (source: Source) =>
  invoke<string>("recover_database_files", { source });

export const downloadMissingImages = (source: Source, images: ImageRecord[]) =>
  invoke<string>("download_missing_images", { source, images });

/** 取消下载。传 source 只取消该来源，省略则取消全部。
 *  显式传 `null` 而不是依赖"参数缺失"的语义，避免后端 Option 反序列化歧义。 */
export const cancelDownloads = (source?: Source) =>
  invoke<void>("cancel_downloads", { source: source ?? null });

/* ════════════ gallery ════════════ */

export interface BrowseOptions {
  offset: number;
  limit: number;
  customDir?: string;
  search?: string;
  sortBy?: string;
}

export const browseImageFiles = (source: Source, opts: BrowseOptions) =>
  invoke<LocalImageList>("browse_image_files", {
    source,
    offset: opts.offset,
    limit: opts.limit,
    customDir: opts.customDir ?? null,
    search: opts.search ?? null,
    sortBy: opts.sortBy ?? null,
  });

export const resolveThumbnails = (
  source: Source,
  filenames: string[],
  dpr = 1,
) => invoke<ThumbnailBatch>("resolve_thumbnails", { source, filenames, dpr });

export const dislikeFile = (source: Source, name: string) =>
  invoke<boolean>("dislike_file", { source, name });

export const dislikeFiles = (source: Source, names: string[]) =>
  invoke<number>("dislike_files", { source, names });

export const deleteOrphanFile = (source: Source, name: string) =>
  invoke<boolean>("delete_orphan_file", { source, name });

export const deleteOrphanFiles = (source: Source, names: string[]) =>
  invoke<number>("delete_orphan_files", { source, names });

export const adoptOrphanFiles = (source: Source, names: string[]) =>
  invoke<number>("adopt_orphan_files", { source, names });

export const cleanThumbnails = () =>
  invoke<CleanThumbnailsResult>("clean_thumbnails");

export const getImageInfo = (source: Source, name: string) =>
  invoke<ImageInfo>("get_image_info", { source, name });

/* ════════════ database ════════════ */

export const listDatabaseImages = (source: Source | "custom", limit: number, offset: number) =>
  invoke<ImageRecord[]>("list_database_images", { source, limit, offset });

export const listOrphanFiles = (source: Source) =>
  invoke<OrphanFile[]>("list_orphan_files", { source });

export const markDislikedFiles = (source: Source) =>
  invoke<number>("mark_disliked_files", { source });

export const restoreAllFiles = (source: Source) =>
  invoke<number>("restore_all_files", { source });

export const listMissingImages = (source: Source) =>
  invoke<ImageRecord[]>("list_missing_images", { source });

/** 永久删除缺失图片的数据库记录（连同残留缩略图）。不可撤销，调用方需二次确认。 */
export const deleteMissingRecords = (source: Source, names: string[]) =>
  invoke<number>("delete_missing_records", { source, names });

/** 清空后端目录列表/统计缓存。刷新前调用，保证读到磁盘真实现状；
 *  之后连发的多条命令仍共用同一次重新扫描。 */
export const refreshFileCaches = () => invoke<void>("refresh_file_caches");

/* ════════════ sync ════════════ */

export const exportSnapshots = (dir: string) =>
  invoke<SyncExportResult>("export_snapshots", { dir });

export const importSnapshots = (
  wallhavenPath: string | null,
  redditPath: string | null,
) =>
  invoke<SyncImportResult>("import_snapshots", {
    wallhavenPath,
    redditPath,
  });

export const ossSyncUpload = () => invoke<string>("oss_sync_upload");

export const ossSyncDownload = () =>
  invoke<SyncImportResult>("oss_sync_download");

export const testOssConfig = () => invoke<string>("test_oss_config");

/* ════════════ system ════════════ */

export const getActiveWallpaper = () =>
  invoke<ActiveWallpaper>("get_active_wallpaper");

/* ════════════ asset URL ════════════ */

/** 本地文件路径 → WebView 可显示的 asset URL */
export function assetUrl(path: string): string {
  return convertFileSrc(path);
}

/* ════════════ 事件监听 ════════════ */

/* 事件监听：统一用 listen<T> 让 payload 带上类型，
 * 后端改字段名时前端会直接编译报错，而不是静默拿到 undefined。 */

export const onDownloadProgress = (
  cb: (p: DownloadProgressPayload) => void,
): Promise<UnlistenFn> =>
  listen<DownloadProgressPayload>("download-progress", (e) => cb(e.payload));

export const onDownloadComplete = (
  cb: (p: DownloadCompletePayload) => void,
): Promise<UnlistenFn> =>
  listen<DownloadCompletePayload>("download-complete", (e) => cb(e.payload));

export const onImageDownloaded = (
  cb: (p: ImageDownloadedPayload) => void,
): Promise<UnlistenFn> =>
  listen<ImageDownloadedPayload>("image-downloaded", (e) => cb(e.payload));

export const onSettingsChanged = (cb: () => void): Promise<UnlistenFn> =>
  listen("settings-changed", () => cb());
export const onCustomLibraryChanged = (cb: () => void): Promise<UnlistenFn> =>
  listen("custom-library-changed", () => cb());

export const onUpdateAvailable = (cb: (p: UpdateInfo) => void): Promise<UnlistenFn> =>
  listen<UpdateInfo>("update-available", (e) => cb(e.payload));

export const onUpdateProgress = (
  cb: (p: UpdateProgressPayload) => void,
): Promise<UnlistenFn> =>
  listen<UpdateProgressPayload>("update-progress", (e) => cb(e.payload));

export const onUpdateInstalling = (cb: () => void): Promise<UnlistenFn> =>
  listen("update-installing", () => cb());

/* ════════════ 自动同步（启动拉取的结果） ════════════ */

/** 启动自动拉取成功，payload 是结果摘要文本 */
export const onSyncCompleted = (cb: (msg: string) => void): Promise<UnlistenFn> =>
  listen<string>("sync-completed", (e) => cb(e.payload));

/** 启动自动拉取失败，payload 是错误文本 */
export const onSyncFailed = (cb: (msg: string) => void): Promise<UnlistenFn> =>
  listen<string>("sync-failed", (e) => cb(e.payload));

/* ════════════ custom（收集库） ════════════ */

import type {
  CustomImportResult,
  CustomListResult,
  CustomPullResult,
} from "../types";

export const getCustomLibrary = (opts?: {
  offset?: number;
  limit?: number;
  search?: string;
}) =>
  invoke<CustomListResult>("get_custom_library", {
    offset: opts?.offset ?? null,
    limit: opts?.limit ?? null,
    search: opts?.search ?? null,
  });

export const resolveCustomThumbnails = (filenames: string[], dpr = 1) =>
  invoke<ThumbnailBatch>("resolve_custom_thumbnails", { filenames, dpr });

export const importCustomFiles = (paths: string[]) =>
  invoke<CustomImportResult>("import_custom_files", { paths });

export const scanCustomFolder = () =>
  invoke<CustomImportResult>("scan_custom_folder");

export const dislikeCustomFiles = (names: string[]) =>
  invoke<number>("dislike_custom_files", { names });

export const syncCustomBackupNow = () =>
  invoke<string>("sync_custom_backup_now");

export const pullCustomFromCloud = () =>
  invoke<CustomPullResult>("pull_custom_from_cloud");
