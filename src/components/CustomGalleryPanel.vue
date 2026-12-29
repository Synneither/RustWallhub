<script setup lang="ts">
/**
 * 「收集」图库面板（嵌入 GalleryView 顶部 Tab）。
 * 本地收集目录（默认 ~/Pictures/背景）为主，自动增量备份到 OSS custom-backup/。
 */
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { CustomImage, LocalImageEntry } from "../types";
import {
  assetUrl,
  dislikeCustomFiles,
  getCustomLibrary,
  importCustomFiles,
  pullCustomFromCloud,
  resolveCustomThumbnails,
  scanCustomFolder,
  syncCustomBackupNow,
} from "../utils/api";
import { appState, askConfirm, toast, toastError } from "../stores/app";
import EmptyState from "./EmptyState.vue";
import GalleryCard from "./GalleryCard.vue";
import ImageViewer, { type ViewerImage } from "./ImageViewer.vue";
import GridSizeBar from "./GridSizeBar.vue";
import { densityItems, useGridDensity } from "../composables/useGridDensity";
import { maxCoveredWidth, pickThumbDpr, THUMB_MAX_DPR } from "../utils/thumbSize";
import { useEffectiveDpr } from "../composables/useEffectiveDpr";
import { useContainerWidth } from "../composables/useContainerWidth";

const images = ref<CustomImage[]>([]);
const total = ref(0);
const unbacked = ref(0);
const missingLocal = ref(0);
const saveDir = ref("");
const loading = ref(false);
const busy = ref(false);
const loadError = ref("");
const page = ref(1);
const pageSize = ref(48);
const search = ref("");
const searchDebounced = ref("");
const thumbs = ref<Record<string, string>>({});

let searchTimer: ReturnType<typeof setTimeout> | null = null;
watch(search, (v) => {
  if (searchTimer) clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    searchDebounced.value = v.trim();
  }, 300);
});

/* 网格密度：与图库完全同一套容器宽度缩放 + 实测列宽算缩略图档位 */
const gridEl = ref<HTMLElement | null>(null);
const cellCssWidth = ref(0);
function measureCellWidth() {
  const el = gridEl.value;
  if (!el) return;
  const first = getComputedStyle(el).gridTemplateColumns.split(" ")[0];
  const w = Number.parseFloat(first);
  if (Number.isFinite(w) && w > 0) cellCssWidth.value = Math.round(w);
}
const deviceDpr = useEffectiveDpr();
const maxCell = computed(() => maxCoveredWidth(THUMB_MAX_DPR, deviceDpr.value));
const { containerWidth, sync: syncLayout } = useContainerWidth(gridEl, {
  afterMeasure: measureCellWidth,
});
const { density: cellSize, items: SIZE_ITEMS, gridStyle } = useGridDensity(
  "rustwallhub-custom-cell-size",
  densityItems({ compact: "120px", normal: "170px", large: "240px" }),
  "normal",
  { containerWidth, maxCell, minCellHeight: 96 },
);
const thumbDpr = computed(() =>
  pickThumbDpr(cellCssWidth.value || 170, deviceDpr.value, appState.config?.thumbnail_dpr ?? 2),
);
watch(cellSize, () => void syncLayout());


/* 复用图库 GalleryCard：LocalImageEntry 视图映射与缩略图/占位图 */
function toGalleryEntry(img: CustomImage): LocalImageEntry {
  return {
    name: img.name,
    path: img.path,
    thumb_path: null,
    size: img.size,
    is_orphan: false,
    modified_date: null,
  };
}
const byName = computed(() => new Map(images.value.map((i) => [i.name, i])));
function svgPlaceholder(text: string, bg: string, fg: string): string {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400"><rect width="100%" height="100%" fill="${bg}"/><text x="320" y="208" text-anchor="middle" fill="${fg}" font-size="20" font-family="sans-serif">${text}</text></svg>`;
  return "data:image/svg+xml," + encodeURIComponent(svg);
}
const LOADING_PLACEHOLDER = svgPlaceholder("缩略图加载中…", "#1d1f25", "#8b93a5");
const CLOUD_PLACEHOLDER = svgPlaceholder("仅在云端备份 · 可点「从云端拉取」", "#19222c", "#9ec5e8");
function thumbSrcOf(img: CustomImage): string {
  return thumbs.value[img.name] || (img.local_exists ? LOADING_PLACEHOLDER : CLOUD_PLACEHOLDER);
}
function onCardActivate(entry: LocalImageEntry) {
  const t = byName.value.get(entry.name);
  if (t) onCardClick(t);
}
function onCardDetail(entry: LocalImageEntry) {
  const t = byName.value.get(entry.name);
  if (t && t.local_exists) openViewer(t);
  else if (t) toast("这张原图还在云端，点「从云端拉取」下载后可查看大图", "info");
}
function onCardRemove(entry: LocalImageEntry) {
  const t = byName.value.get(entry.name);
  if (t) void onDislikeOne(t);
}

const shortSaveDir = computed(() => {
  const s = saveDir.value.replace(/[\\/]+$/, "");
  const parts = s.split(/[\\/]/).filter(Boolean);
  return parts.length >= 2 ? parts.slice(-2).join("\\") : s;
});
const totalPages = computed(() => Math.max(1, Math.ceil(total.value / pageSize.value)));
let loadSeq = 0;

async function load() {
  const seq = ++loadSeq;
  loading.value = true;
  loadError.value = "";
  try {
    const res = await getCustomLibrary({
      offset: (page.value - 1) * pageSize.value,
      limit: pageSize.value,
      search: searchDebounced.value || undefined,
    });
    if (seq !== loadSeq) return;
    images.value = res.images;
    total.value = res.total;
    unbacked.value = res.unbacked;
    missingLocal.value = res.missing_local;
    saveDir.value = res.save_dir;
    if (res.total > 0 && (page.value - 1) * pageSize.value >= res.total) {
      page.value = Math.max(1, Math.ceil(res.total / pageSize.value));
      return;
    }
    await loadThumbs(seq);
  } catch (e) {
    if (seq === loadSeq) {
      loadError.value = e instanceof Error ? e.message : String(e);
    }
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

async function loadThumbs(seq: number) {
  const names = images.value.filter((i) => i.local_exists).map((i) => i.name);
  if (names.length === 0) {
    thumbs.value = {};
    return;
  }
  const dpr = thumbDpr.value;
  try {
    const batch = await resolveCustomThumbnails(names, dpr);
    if (seq !== loadSeq) return;
    const map: Record<string, string> = {};
    for (const it of batch.items) map[it.name] = assetUrl(it.thumb_path);
    thumbs.value = map;
  } catch {
    if (seq === loadSeq) thumbs.value = {};
  }
}

watch([page, pageSize, searchDebounced], () => {
  void load();
});
watch(thumbDpr, () => {
  if (images.value.length) void loadThumbs(loadSeq);
});

/* 多选与操作 */
const selectionMode = ref(false);
const selected = ref<Set<string>>(new Set());
function toggleSelect(name: string) {
  const next = new Set(selected.value);
  if (next.has(name)) next.delete(name);
  else next.add(name);
  selected.value = next;
}
function clearSelection() {
  selected.value = new Set();
  selectionMode.value = false;
}
function onCardClick(img: CustomImage) {
  if (selectionMode.value) {
    toggleSelect(img.name);
  } else if (img.local_exists) {
    openViewer(img);
  }
}

async function onImport() {
  try {
    const picked = await openDialog({
      multiple: true,
      title: "选择要收进收集库的图片",
      filters: [{ name: "图片", extensions: ["jpg", "jpeg", "png", "gif", "webp"] }],
    });
    const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
    if (paths.length === 0) return;
    busy.value = true;
    const res = await importCustomFiles(paths);
    toast(
      `导入 ${res.imported} 张（跳过重复/已不喜欢 ${res.skipped} 张${res.failed ? `，失败 ${res.failed} 张` : ""}）${res.imported ? "，后台自动备份中" : ""}`,
      res.failed ? "info" : "success",
    );
    page.value = 1;
    await load();
  } catch (e) {
    toastError(e);
  } finally {
    busy.value = false;
  }
}

async function onScan() {
  busy.value = true;
  try {
    const res = await scanCustomFolder();
    toast(
      `扫描完成：新收录 ${res.imported} 张，跳过 ${res.skipped} 张（已入库/不喜欢/属于 Wallhaven 或 Reddit）`,
      "success",
    );
    await load();
  } catch (e) {
    toastError(e);
  } finally {
    busy.value = false;
  }
}

async function onBackupNow() {
  busy.value = true;
  try {
    const msg = await syncCustomBackupNow();
    toast(msg, "success");
    await load();
  } catch (e) {
    toastError(e);
  } finally {
    busy.value = false;
  }
}

async function onPullFromCloud() {
  const ok = await askConfirm(
    "从云端拉取收集库",
    "只下载喜欢且本地缺失的原图；标记为不喜欢的图片绝不会拉下来。不会删除本地任何现有文件。确定继续？",
    { confirmText: "开始拉取" },
  );
  if (!ok) return;
  busy.value = true;
  try {
    const res = await pullCustomFromCloud();
    toast(res.message, res.failed > 0 ? "info" : "success");
    await load();
  } catch (e) {
    toastError(e);
  } finally {
    busy.value = false;
  }
}

async function onDislikeSelected() {
  const names = [...selected.value];
  if (names.length === 0) return;
  const ok = await askConfirm(
    "标记不喜欢并移入回收站",
    `将把 ${names.length} 张图片标记为不喜欢并移入系统回收站。云端备份默认保留，但以后从云端拉取时不会再把它们拉下来。`,
    { danger: true, confirmText: "确认" },
  );
  if (!ok) return;
  busy.value = true;
  try {
    const n = await dislikeCustomFiles(names);
    toast(`已标记 ${n} 张为不喜欢`, "success");
    clearSelection();
    await load();
  } catch (e) {
    toastError(e);
  } finally {
    busy.value = false;
  }
}

async function onDislikeOne(img: CustomImage) {
  const ok = await askConfirm(
    "标记不喜欢",
    `将「${img.name}」移入系统回收站；以后从云端拉取不会再下载它。`,
    { danger: true, confirmText: "确认" },
  );
  if (!ok) return;
  try {
    await dislikeCustomFiles([img.name]);
    toast("已标记为不喜欢", "success");
    await load();
  } catch (e) {
    toastError(e);
  }
}

/* 全屏查看器 */
const viewerOpen = ref(false);
const viewerIndex = ref(0);
const viewerImages = computed<ViewerImage[]>(() =>
  images.value.filter((i) => i.local_exists).map((i) => ({ name: i.name, path: i.path })),
);
function openViewer(img: CustomImage) {
  const localOnly = images.value.filter((i) => i.local_exists);
  viewerIndex.value = Math.max(0, localOnly.findIndex((i) => i.name === img.name));
  viewerOpen.value = true;
}

let unlisten: UnlistenFn | null = null;
let panelActive = false;
let activatedOnce = false;

async function ensureListener() {
  if (unlisten) return;
  unlisten = await listen("custom-library-changed", () => {
    if (panelActive) void load();
  });
}
function releaseListener() {
  if (unlisten) {
    unlisten();
    unlisten = null;
  }
}

onMounted(() => {
  panelActive = true;
  void load();
  void ensureListener();
});
onActivated(() => {
  panelActive = true;
  void ensureListener();
  // 首次挂载紧跟 onMounted，已加载过一次；之后从 KeepAlive 切回时补一次最新数据。
  if (activatedOnce) void load();
  activatedOnce = true;
  void syncLayout();
});
onDeactivated(() => {
  panelActive = false;
  releaseListener();
});
onBeforeUnmount(() => {
  panelActive = false;
  releaseListener();
  if (searchTimer) clearTimeout(searchTimer);
});
</script>

<template>
  <div class="custom-panel">
    <div class="custom-toolbar">
      <v-btn class="custom-action-btn" color="primary" variant="flat" prepend-icon="mdi-plus" :disabled="busy" @click="onImport">导入图片</v-btn>
      <v-btn class="custom-action-btn" variant="outlined" prepend-icon="mdi-folder-search-outline" :disabled="busy" @click="onScan">扫描背景目录</v-btn>
      <v-btn class="custom-action-btn" variant="outlined" prepend-icon="mdi-cloud-upload-outline" :loading="busy" @click="onBackupNow">立即备份</v-btn>
      <v-btn class="custom-action-btn" variant="outlined" prepend-icon="mdi-cloud-download-outline" :disabled="busy" @click="onPullFromCloud">从云端拉取</v-btn>
      <v-spacer />
      <span class="custom-dir" :title="saveDir">
        <v-icon icon="mdi-folder-outline" size="14" />
        {{ shortSaveDir || "…" }}
      </span>
    </div>

    <div class="custom-meta text-caption">
      <span class="custom-count">共 <strong>{{ total }}</strong> 张</span>
      <span class="custom-dot">·</span>
      <span :class="{ 'custom-unbacked-warn': unbacked > 0 }">未备份 {{ unbacked }}</span>
      <template v-if="missingLocal > 0">
        <span class="custom-dot">·</span>
        <span>云端可恢复 {{ missingLocal }}</span>
      </template>
      <span class="custom-auto-hint" title="导入或扫描后自动增量备份到 OSS custom-backup/；不喜欢只移本地、保留云端">
        <v-icon icon="mdi-cloud-check-outline" size="14" />
        自动备份已开启
      </span>
      <v-spacer />
      <v-text-field
        v-model="search"
        placeholder="搜索文件名…"
        prepend-inner-icon="mdi-magnify"
        density="compact"
        hide-details
        clearable
        class="custom-search"
      />
      <GridSizeBar v-model="cellSize" :items="SIZE_ITEMS" />
      <v-btn variant="text" prepend-icon="mdi-checkbox-multiple-outline" @click="selectionMode ? clearSelection() : (selectionMode = true)">
        {{ selectionMode ? `完成（${selected.size}）` : "选择" }}
      </v-btn>
      <v-btn icon="mdi-refresh" variant="text" size="small" :loading="loading" @click="load" />
    </div>

    <div v-if="selectionMode && selected.size > 0" class="custom-batch">
      <span class="text-caption">已选 {{ selected.size }} 张</span>
      <v-btn color="error" variant="tonal" :disabled="busy" @click="onDislikeSelected">标记不喜欢并移入回收站</v-btn>
    </div>

    <div v-if="loadError" class="custom-empty">
      <EmptyState error icon="mdi-alert-circle-outline" title="收集库加载失败" :desc="loadError">
        <v-btn variant="tonal" size="small" @click="load">重试</v-btn>
      </EmptyState>
    </div>
    <div v-else-if="images.length === 0 && !loading" class="custom-empty">
      <EmptyState
        icon="mdi-image-multiple-outline"
        title="收集库还是空的"
        desc="点「导入图片」从外部选择图片，或点「扫描背景目录」收录背景文件夹里不属于 Wallhaven/Reddit 的现有图片。"
      />
    </div>
    <div
      v-else
      ref="gridEl"
      class="custom-grid"
      :class="{ 'custom-grid--busy': loading }"
      :style="gridStyle"
      :aria-busy="loading"
    >
      <div v-for="img in images" :key="img.name" class="custom-grid-item">
        <GalleryCard
          :img="toGalleryEntry(img)"
          :thumb-src="thumbSrcOf(img)"
          :selection-mode="selectionMode"
          :selected="selected.has(img.name)"
          :is-current="false"
          :db-mode="true"
          @activate="onCardActivate"
          @detail="onCardDetail"
          @remove="onCardRemove"
        />
        <span v-if="!img.backed_up" class="custom-badge custom-badge--unbacked">未备份</span>
        <span v-if="!img.local_exists" class="custom-badge custom-badge--remote">云端</span>
      </div>
    </div>

    <div v-if="totalPages > 1" class="custom-pager">
      <v-pagination
        v-model="page"
        :length="totalPages"
        :total-visible="7"
        density="compact"
        :disabled="loading"
      />
    </div>

    <ImageViewer
      v-if="viewerOpen"
      :images="viewerImages"
      :start-index="viewerIndex"
      @update:index="viewerIndex = $event"
      @close="viewerOpen = false"
    />
  </div>
</template>

<style scoped>
.custom-panel {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}
.custom-toolbar,
.custom-meta {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}
.custom-toolbar {
  row-gap: var(--space-2);
  padding: var(--space-1) 0;
}
.custom-action-btn {
  font-size: 0.875rem;
  letter-spacing: 0.03em;
  padding: 0 var(--space-4);
}
.custom-dir {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 0.8125rem;
  color: var(--text-tertiary);
  flex: none;
}
.custom-search {
  width: 220px;
}
.custom-count {
  color: var(--text-secondary);
}
.custom-count strong {
  color: var(--text-primary);
  font-weight: 600;
}
.custom-dot {
  color: var(--text-disabled);
}
.custom-unbacked-warn {
  color: var(--accent-warning);
}
.custom-auto-hint {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: var(--space-1);
  color: var(--text-tertiary);
  cursor: default;
}
.custom-batch {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: var(--space-1) 0;
}
.custom-grid {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(var(--grid-cell-min, 170px), 1fr));
  grid-auto-rows: min-content;
  gap: var(--space-2);
  align-content: start;
  padding-bottom: var(--space-4);
}
.custom-grid--busy {
  opacity: 0.45;
  pointer-events: none;
  transition: opacity 0.15s;
}
.custom-grid-item {
  position: relative;
  min-width: 0;
}
.custom-empty {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
}
.custom-badge {
  position: absolute;
  z-index: 2;
  pointer-events: none;
  font-size: 0.625rem;
  line-height: 1.4;
  padding: 1px 7px;
  border-radius: var(--radius-full);
  color: #fff;
}
.custom-badge--unbacked {
  left: 6px;
  top: 6px;
  background: color-mix(in srgb, var(--accent-warning) 88%, black);
}
.custom-badge--remote {
  right: 6px;
  bottom: 6px;
  background: rgba(0, 0, 0, 0.7);
}
.custom-pager {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
}
</style>
