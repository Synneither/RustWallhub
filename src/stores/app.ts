/**
 * 全局应用状态（无 pinia，reactive 单例模块）。
 * App.vue 在挂载时调用 bootstrap() 与 registerGlobalListeners()。
 */
import { reactive, computed, shallowRef } from "vue";
import type { UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppConfig,
  DatabaseStatus,
  Source,
  StatsResponse,
  UpdateInfo,
} from "../types";
import {
  checkDatabases,
  getConfig,
  getStats,
  initDatabases,
  onDownloadComplete,
  onDownloadProgress,
  onCustomLibraryChanged,
  onImageDownloaded,
  onSettingsChanged,
  onSyncCompleted,
  onSyncFailed,
  onUpdateAvailable,
  onUpdateInstalling,
  onUpdateProgress,
} from "../utils/api";
import { friendlyError } from "../utils/errors";
import { logger } from "../utils/logger";

/* ── 下载任务状态 ── */
export interface DownloadTaskState {
  active: boolean;
  done: number;
  total: number;
  message: string;
  /** 完成后的汇总（保留展示到下一次启动） */
  lastComplete: { success: number; total: number; message: string } | null;
}

/* ── Toast ── */
export interface ToastItem {
  id: number;
  text: string;
  color: "success" | "error" | "info";
}

/* ── 确认框（Promise 化） ── */
interface ConfirmState {
  visible: boolean;
  title: string;
  text: string;
  danger: boolean;
  confirmText: string;
  resolve: ((ok: boolean) => void) | null;
}

interface NewImageEntry {
  source: string;
  name: string;
  path: string;
}

export const appState = reactive({
  /* 启动 */
  booted: false,
  bootError: "" as string,

  /* 配置 / 数据库 / 统计 */
  config: null as AppConfig | null,
  dbStatus: null as DatabaseStatus | null,
  stats: null as StatsResponse | null,

  /* 下载任务：key = source */
  downloads: {} as Record<string, DownloadTaskState>,

  /* 本次会话新下载的图片（各源页面"新图预览条"消费）。
   * shallowRef：整批下载每张都触发一次 push，若用 reactive 数组会被逐元素深度代理；
   * 这里只在替换引用时触发更新，写入时用不可变替换。 */
  newImages: shallowRef<NewImageEntry[]>([]),

  /* 更新 */
  update: {
    info: null as UpdateInfo | null,
    downloading: false,
    downloaded: 0,
    total: null as number | null,
    installing: false,
  },

  /* UI 基础设施 */
  toasts: [] as ToastItem[],
  confirm: {
    visible: false,
    title: "",
    text: "",
    danger: false,
    confirmText: "确认",
    resolve: null,
  } as ConfirmState,

  /* 图库缓存失效计数：settings-changed 后 +1，图库据此重载 */
  galleryEpoch: 0,
  /* 收集库变更计数：本地写入或备份完成后 +1，驱动数据库页局部刷新 */
  customEpoch: 0,
});

/** 跨页跳转图库时指定要打开的来源 Tab（如从仪表盘直接打开「收集」）。 */
export const galleryTabRequest = shallowRef<string | null>(null);

/* ── 派生 ── */
export const dbReady = computed(() => {
  const s = appState.dbStatus;
  return !!s && s.wallhaven_exists && s.reddit_exists;
});

export const anyDownloadActive = computed(() =>
  Object.values(appState.downloads).some((d) => d.active),
);

/** 正在下载、或刚完成还留着汇总卡的来源，供各页面统一渲染进度卡。
 *  固定顺序避免卡片随下载启动顺序跳动。 */
export const activeDownloadSources = computed<Source[]>(() => {
  const order: Source[] = ["wallhaven", "reddit", "all"];
  return order.filter((s) => {
    const t = appState.downloads[s];
    return !!t && (t.active || !!t.lastComplete);
  });
});

let toastSeq = 0;
/** 同时最多保留的 toast 数量。常驻桌面应用里反复失败会让提示条单调堆积。 */
const MAX_TOASTS = 5;
/** 各 toast 的自动消失定时器，关闭/淘汰时清掉，避免残留定时器。 */
const toastTimers = new Map<number, number>();

export function toast(text: string, color: ToastItem["color"] = "info") {
  const id = ++toastSeq;
  appState.toasts.push({ id, text, color });
  // 错误提示给更长时间（长文案要读得完）但仍然自动消失：此前 error 完全不消失，
  // 反复失败的下载/同步只能靠手点关闭，数组与 DOM 节点会一直涨。
  const ttl = color === "error" ? 10000 : 3000;
  toastTimers.set(
    id,
    window.setTimeout(() => dismissToast(id), ttl),
  );
  // 超上限时先淘汰最早的一条（连同它的定时器）
  while (appState.toasts.length > MAX_TOASTS) {
    const oldest = appState.toasts[0];
    if (!oldest) break;
    clearToastTimer(oldest.id);
    appState.toasts.shift();
  }
}

function clearToastTimer(id: number) {
  const timer = toastTimers.get(id);
  if (timer !== undefined) {
    window.clearTimeout(timer);
    toastTimers.delete(id);
  }
}

export function dismissToast(id: number) {
  clearToastTimer(id);
  const i = appState.toasts.findIndex((t) => t.id === id);
  if (i >= 0) appState.toasts.splice(i, 1);
}

export function toastError(e: unknown) {
  toast(friendlyError(e), "error");
}

/** Promise 化确认框。danger=true 时确认按钮为红色。 */
export function askConfirm(
  title: string,
  text: string,
  opts: { danger?: boolean; confirmText?: string } = {},
): Promise<boolean> {
  // 若已有未决确认框，先以 false 结算旧的，避免旧调用方的 await 永久挂起。
  if (appState.confirm.visible) {
    settleConfirm(false);
  }
  return new Promise((resolve) => {
    appState.confirm = {
      visible: true,
      title,
      text,
      danger: opts.danger ?? false,
      confirmText: opts.confirmText ?? "确认",
      resolve,
    };
  });
}

export function settleConfirm(ok: boolean) {
  appState.confirm.visible = false;
  appState.confirm.resolve?.(ok);
  appState.confirm.resolve = null;
}

function taskOf(source: string): DownloadTaskState {
  if (!appState.downloads[source]) {
    appState.downloads[source] = {
      active: false,
      done: 0,
      total: 0,
      message: "",
      lastComplete: null,
    };
  }
  return appState.downloads[source];
}

/* ── 启动序列 ── */
export async function bootstrap() {
  try {
    const [config, status] = await Promise.all([getConfig(), checkDatabases()]);
    appState.config = config;
    appState.dbStatus = status;

    if (status.wallhaven_exists && status.reddit_exists) {
      await refreshStats();
    }
    // 数据库缺失时由 App.vue 弹确认框引导 initDatabases
  } catch (e) {
    logger.error("Bootstrap", "启动初始化失败", e);
    appState.bootError = friendlyError(e);
  } finally {
    appState.booted = true;
  }
}

/** 创建缺失的数据库（用户确认后调用），返回实际创建的库名 */
export async function ensureDatabases(): Promise<string[]> {
  const created = await initDatabases();
  appState.dbStatus = await checkDatabases();
  if (created.length > 0) {
    await refreshStats();
  }
  return created;
}

export async function refreshStats() {
  try {
    appState.stats = await getStats();
  } catch (e) {
    logger.warn("Stats", "统计刷新失败", e);
  }
}

/* ── 全局事件 ── */
let listenersRegistered = false;

/** 多个下载任务可能几乎同时完成；统计刷新与图库重载合并到 400ms 后执行一次。 */
let postDownloadTimer: ReturnType<typeof setTimeout> | null = null;
let customChangedTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleCustomRefresh() {
  if (customChangedTimer) clearTimeout(customChangedTimer);
  customChangedTimer = setTimeout(() => {
    customChangedTimer = null;
    void refreshStats();
    appState.customEpoch++;
  }, 200);
}

function schedulePostDownloadRefresh() {
  if (postDownloadTimer) clearTimeout(postDownloadTimer);
  postDownloadTimer = setTimeout(() => {
    postDownloadTimer = null;
    refreshStats();
    appState.galleryEpoch++;
  }, 400);
}

/** 已注册的全局监听器卸载函数，供 unregisterGlobalListeners() 与 HMR 统一解绑。 */
const unlistenFns: UnlistenFn[] = [];

export async function registerGlobalListeners() {
  if (listenersRegistered) return;
  listenersRegistered = true;

  // 并行注册。每个 listen 都是一次 IPC，串行会让首屏前多花 11 个往返；更要紧的是
  // 串行时中途任一 reject 会让它后面的监听器全部注册不上。用 allSettled 让个别失败
  // 不影响其余，同时仍然逐个保存卸载函数——此前返回值全部丢弃，dev 下 HMR 重新执行
  // 本模块时监听器会叠加（表现为 toast 重复弹出、galleryEpoch 一次事件自增多次）。
  const results = await Promise.allSettled([
    onDownloadProgress((p) => {
      const t = taskOf(p.source);
      t.active = true;
      t.done = p.done;
      t.total = p.total;
      t.message = p.message;
    }),

    onDownloadComplete((p) => {
      const t = taskOf(p.source);
      t.active = false;
      t.done = p.total;
      t.total = p.total;
      t.message = p.message;
      t.lastComplete = { success: p.success, total: p.total, message: p.message };
      // 取消/部分失败不能被误报成绿色成功，按结果选类型。
      const cancelled = p.message?.includes("取消");
      const allSuccess = p.success === p.total;
      const msg = p.message || `下载完成：成功 ${p.success}/${p.total}`;
      toast(msg, cancelled ? "info" : allSuccess ? "success" : "error");
      schedulePostDownloadRefresh();
    }),

    onImageDownloaded((p) => {
      // newImages 是 shallowRef（reactive 单例里自动解包，读写直接当数组用）。
      // 用不可变替换而非 push，触发 shallowRef 的替换更新，且避免逐元素深代理。
      appState.newImages = [...appState.newImages, { source: p.source, name: p.name, path: p.path }];
      // 预览条最多展示 12 张，这里限制会话内累积数量，避免长任务让数组无限增长。
      const MAX_NEW_IMAGES = 120;
      if (appState.newImages.length > MAX_NEW_IMAGES) {
        appState.newImages = appState.newImages.slice(appState.newImages.length - MAX_NEW_IMAGES);
      }
    }),

    onSettingsChanged(() => {
      appState.galleryEpoch++;
    }),

    onCustomLibraryChanged(() => {
      scheduleCustomRefresh();
    }),

    onUpdateAvailable((info) => {
      appState.update.info = info;
    }),

    onUpdateProgress((p) => {
      appState.update.downloaded = p.downloaded;
      appState.update.total = p.total;
    }),

    onUpdateInstalling(() => {
      appState.update.installing = true;
    }),

    // 启动自动拉取的结果：成功后刷新统计与图库，失败只提示
    onSyncCompleted((msg) => {
      toast(`云端同步：${msg}`, "success");
      refreshStats();
      appState.galleryEpoch++;
    }),

    onSyncFailed((msg) => {
      toast(`云端同步失败：${msg}`, "error");
    }),
  ]);

  for (const r of results) {
    if (r.status === "fulfilled") unlistenFns.push(r.value);
    else logger.warn("App", "全局监听器注册失败", r.reason);
  }
}

/** 解绑全部全局监听器并复位注册标志（HMR / 卸载时调用）。 */
export function unregisterGlobalListeners() {
  if (customChangedTimer) {
    clearTimeout(customChangedTimer);
    customChangedTimer = null;
  }
  for (const unlisten of unlistenFns.splice(0)) unlisten();
  listenersRegistered = false;
}

// Vite 热更新会重新执行本模块，此时必须解绑旧监听器，否则与新的那套并存。
if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    unregisterGlobalListeners();
  });
}

/** 清除某源的最后完成记录（页面关闭卡片时调用） */
export function dismissComplete(source: string) {
  const t = taskOf(source);
  t.lastComplete = null;
}

/** 清空某源的新图列表（页面卸载或新任务启动时调用） */
export function clearNewImages(source?: string) {
  if (!source) {
    appState.newImages = [];
    return;
  }
  appState.newImages = appState.newImages.filter((i) => i.source !== source);
}
