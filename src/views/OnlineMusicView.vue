<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { save as saveDialog } from '@tauri-apps/plugin-dialog'
import { MagnifierIcon as Search } from '@solar-icons/vue/linear/magnifier'
import { PlayIcon as Play } from '@solar-icons/vue/linear/play'
import { PlayIcon as PlayBold } from '@solar-icons/vue/bold/play'
import { DownloadIcon as Download } from '@solar-icons/vue/linear/download'
import { DownloadIcon as DownloadBold } from '@solar-icons/vue/bold/download'
import { AddIcon as Plus } from '@solar-icons/vue/linear/add'
import { MusicNoteIcon as MusicNote } from '@solar-icons/vue/linear/music-note'
import { SettingsIcon as SettingsIconComp } from '@solar-icons/vue/linear/settings'
import { InfoCircleIcon as InfoCircle } from '@solar-icons/vue/linear/info-circle'
import { RefreshIcon as LoaderCircle } from '@solar-icons/vue/linear/refresh'
import { useI18n } from 'vue-i18n'
import { api } from '@/api/commands'
import { onlineCoverUrl } from '@/api/scheme'
import { usePlayerStore } from '@/stores/player'
import { storeToRefs } from 'pinia'
import { useOnlineSourcesStore } from '@/stores/onlineSources'
import { useNav } from '@/composables/useNav'
import { useRouteScroll } from '@/composables/useRouteScroll'
import { toast } from '@/composables/useToast'
import { errorText } from '@/i18n/error'
import EmptyState from '@/components/EmptyState.vue'
import ContextMenu from '@/components/ContextMenu.vue'
import type { MenuItem } from '@/components/ContextMenu.vue'
import { BaseButton, BaseInput, BaseSelect } from '@/components/ui'
import type { SelectOption } from '@/components/ui'
import type { OnlineSearchResult, OnlineTrack } from '@/types'
import { isOnlineTrack } from '@/types'
import { composeExternalLrc, wordLrcToLineLrc } from '@/utils/lrc'
import { fetchPreferredOnlineLyric } from '@/utils/onlineLyricChain'
import { stableOnlineTrackId } from '@/utils/onlineTrackId'

const { t } = useI18n()
const player = usePlayerStore()
const online = useOnlineSourcesStore()
const nav = useNav()

// ---- 平台与音质 ----
interface PlatformDef {
  key: string
  label: string
  /** 公开搜索接口暂不可用的平台（脚本仍可解析其直链，仅搜索关闭） */
  searchDisabled?: boolean
}
const PLATFORMS: PlatformDef[] = [
  { key: 'kg', label: '酷狗' },
  { key: 'kw', label: '酷我' },
  { key: 'tx', label: 'QQ' },
  { key: 'wy', label: '网易云' },
  { key: 'mg', label: '咪咕', searchDisabled: true },
]
const LS_QUALITY = 'lm.onlineQuality'
const qualityItems = computed<SelectOption[]>(() =>
  ['any', '128k', '320k', 'flac', 'flac24bit'].map((q) => ({ value: q, label: qualityLabel(q) })),
)
function qualityLabel(q: string): string {
  switch (q) {
    case 'any':
      return t('online.qAny')
    case '128k':
      return t('online.q128k')
    case '320k':
      return t('online.q320k')
    case 'flac':
      return t('online.qFlac')
    case 'flac24bit':
      return t('online.qFlac24bit')
    default:
      return q
  }
}
const quality = ref(localStorage.getItem(LS_QUALITY) ?? 'any')
function onQualityChange(v: string | number) {
  quality.value = String(v)
  localStorage.setItem(LS_QUALITY, quality.value)
}

// ---- 搜索状态（存于 onlineSources store：跨视图保留，切走再回来不清空）----
interface ResultRow extends OnlineSearchResult {
  /** 登记好的封面代理 token（null = 无封面/未登记） */
  coverToken: string | null
}
const {
  searchKeyword: keyword,
  searchResults: results,
  searchErrors,
  searchRunning: searching,
  searchPerformed,
  downloadingKeys: downloading,
} = storeToRefs(online)

/** 平台选择：store 存 string[] | null，视图按 Set 消费；null = 未选择过，用默认平台
 *  （mg 搜索被风控禁用）；[] = 用户明确取消全部勾选，不能回落为默认全选 */
const selected = computed<Set<string>>({
  get() {
    if (online.searchPlatforms !== null) return new Set(online.searchPlatforms)
    return new Set(PLATFORMS.filter((p) => !p.searchDisabled).map((p) => p.key))
  },
  set(v) {
    online.searchPlatforms = [...v]
  },
})
function togglePlatform(key: string) {
  const def = PLATFORMS.find((p) => p.key === key)
  if (def?.searchDisabled) return
  const next = new Set(selected.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  selected.value = next
}

onMounted(() => {
  void online.init()
})

/** 结果列表滚动容器：返回本页时恢复离开时的滚动位置（搜索状态在 store 里保留，
 *  结果列表挂载即撑开高度，见 useRouteScroll） */
const listEl = ref<HTMLElement | null>(null)
useRouteScroll(listEl)

async function doSearch() {
  const kw = keyword.value.trim()
  if (!kw) return
  if (!selected.value.size) {
    toast(t('online.selectPlatformFirst'), 'error')
    return
  }
  online.searchKeyword = kw
  try {
    const { allFailed } = await online.searchOnline(kw, [...selected.value])
    if (allFailed) toast(t('online.searchAllFailed'), 'error')
  } catch (err) {
    toast(errorText(err), 'error')
  }
}

// ---- 结果 → 播放队列 ----
function toQueueTrack(r: ResultRow, id: number): OnlineTrack {
  return {
    kind: 'online',
    id,
    // Track 必备字段（中性值）：组件按 Track 消费完全兼容
    title: r.name,
    artist: r.singer || null,
    artistId: null,
    album: r.album,
    albumId: null,
    trackNo: null,
    discNo: null,
    duration: r.durationMs ? Math.round(r.durationMs / 1000) : null,
    bitrate: null,
    sampleRate: null,
    bitDepth: null,
    format: null,
    path: '',
    hasLyrics: false,
    hasMv: false,
    fav: false,
    platform: r.platform,
    songmid: r.songmid,
    coverToken: r.coverToken,
    albumPic: r.albumPic,
    musicInfo: r.musicInfo,
  }
}

// id 分配：模块级会话单例分配稳定负数 id（视图卸载重进也不会与队列中旧曲目撞号）
function queueTracks(): OnlineTrack[] {
  return results.value.map((r) => toQueueTrack(r, stableOnlineTrackId(r.platform, r.songmid)))
}

function enqueueRow(r: ResultRow) {
  player.enqueue(toQueueTrack(r, stableOnlineTrackId(r.platform, r.songmid)))
}

/** 封面图加载失败（代理 404/上游无图）：撤掉 img 露出占位图标，避免破图 */
function onCoverError(row: ResultRow) {
  row.coverToken = null
}

function playRow(i: number) {
  player.playList(queueTracks(), i)
}

/** 当前行高亮：当前播放的是同平台同 songmid 的在线曲目 */
const activeIndex = computed(() => {
  const cur = player.current
  if (!cur || !isOnlineTrack(cur)) return -1
  return results.value.findIndex((r) => r.platform === cur.platform && r.songmid === cur.songmid)
})

// ---- 下载 ----
interface LyricBundle {
  lyric: string | null
  trans: string | null
  roma: string | null
}

// 下载音质菜单：点击下载按钮弹出（复用 ContextMenu，与「添加到歌单」同款交互），
// 选定档位后按该档解析直链并下载。未声明档位禁用——选中未声明档会被
// pickQuality 静默降级，禁用比降级后拿到与预期不符的文件更透明。
const DL_QUALITIES = ['any', '128k', '320k', 'flac', 'flac24bit'] as const
const dlMenu = ref<{ x: number; y: number; row: ResultRow } | null>(null)
const dlMenuItems = computed<MenuItem[]>(() => {
  const row = dlMenu.value?.row
  if (!row) return []
  const declared = new Set(online.qualitysFor(row.platform))
  const busy = downloading.value.has(`${row.platform}:${row.songmid}`)
  return DL_QUALITIES.map((q) => ({
    label: qualityLabel(q),
    disabled: busy || (q !== 'any' && !declared.has(q)),
    action: () => void downloadRow(row, q),
  }))
})

function openDownloadMenu(r: ResultRow, e: MouseEvent) {
  const btn = (e.currentTarget as HTMLElement | null) ?? (e.target as HTMLElement)
  const rect = btn.getBoundingClientRect()
  dlMenu.value = { x: rect.left, y: rect.bottom + 2, row: r }
}

/** 取歌词：与播放端共用同一取词链（kg/tx 内置逐字优先 + 平台接口补齐翻译/罗马音） */
async function fetchLyricForDownload(r: ResultRow): Promise<LyricBundle> {
  return fetchPreferredOnlineLyric(r.platform, {
    builtin: () => api.onlineLyric(r.platform, r.songmid),
    script: () => online.resolveLyric(r.platform, r.musicInfo),
  })
}

/** 拼接目录与文件名（兼容 Windows 反斜杠路径；去掉目录尾部多余分隔符） */
function joinPath(dir: string, name: string): string {
  const sep = dir.includes('\\') && !dir.includes('/') ? '\\' : '/'
  return `${dir.replace(/[\\/]+$/, '')}${sep}${name}`
}

async function downloadRow(r: ResultRow, q: string) {
  const key = `${r.platform}:${r.songmid}`
  if (downloading.value.has(key)) return
  try {
    downloading.value.add(key)
    // 预先解析（下载对直链时效敏感：强制取新直链，不吃可能已过期的 8 分钟缓存），失败尽早提示；歌词并行取
    const [{ url }, lyricBundle] = await Promise.all([
      online.resolveMusicUrl(r.platform, r.musicInfo, q, true),
      fetchLyricForDownload(r),
    ])
    // 内置歌词只写行级（kg 逐字格式降级）；外置 .lrc 保留逐字 + 罗马音/译文副行
    const embeddedLyric = lyricBundle.lyric ? wordLrcToLineLrc(lyricBundle.lyric) : null
    const externalLrc = lyricBundle.lyric
      ? composeExternalLrc(lyricBundle.lyric, { trans: lyricBundle.trans, roma: lyricBundle.roma })
      : null
    const baseName = `${r.singer || '未知歌手'} - ${r.name}`
    const ext = online.extFromUrl(url) || 'mp3'
    const safeName = `${baseName}.${ext}`.replace(/[\\/:*?"<>|]/g, ' ').replace(/\s+/g, ' ').trim()
    // 静默模式：勾选「默认下载到该目录」后不再弹保存对话框
    let dir: string
    let fileName: string
    if (online.downloadUseDefault && online.downloadDir) {
      dir = online.downloadDir
      fileName = safeName
    } else {
      // 保存对话框预填「设置 → 音源」里配置的下载目录；未设置时只给文件名，
      // 沿用系统记忆位置（与设置页占位文案一致）。此前只传文件名，系统会记住
      // 上次浏览的位置（常是曲库来源目录），表现为「默认目录不生效」
      const path = await saveDialog({
        defaultPath: online.downloadDir ? joinPath(online.downloadDir, safeName) : safeName,
        filters: [
          { name: '音频', extensions: ['mp3', 'flac', 'm4a', 'aac', 'ogg', 'wav'] },
          { name: '所有文件', extensions: ['*'] },
        ],
      })
      if (!path) return
      // save 对话框返回完整文件路径：拆成目录 + 文件名交给 Rust
      const idx = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'))
      dir = idx > 0 ? path.slice(0, idx) : path
      fileName = idx > 0 ? path.slice(idx + 1) : path
    }
    // 标签写入项按设置页偏好过滤（标题/歌手/封面始终写入）
    const dest = await api.onlineDownload(url, [], dir, fileName, {
      title: r.name,
      artist: r.singer || null,
      album: online.tagWriteAlbum ? r.album : null,
      year: online.tagWriteYear ? r.year : null,
      coverToken: r.coverToken,
      lyric: online.tagWriteLyric ? embeddedLyric : null,
      externalLrc: online.tagWriteExternalLrc ? externalLrc : null,
    })
    toast(t('online.downloadDone', { path: dest }), 'info', 'online-download')
  } catch (err) {
    toast(t('online.downloadFailed', { msg: errorText(err) }), 'error', 'online-download')
  } finally {
    downloading.value.delete(key)
  }
}

function fmtDuration(ms: number | null): string {
  if (!ms || ms <= 0) return '--:--'
  const total = Math.round(ms / 1000)
  const m = Math.floor(total / 60)
  const s = total % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

const hasScripts = computed(() => online.enabledScripts.length > 0)
/** 当前音源脚本支持的平台集合：chips 据此显示「无源」状态（切换音源后自动跟随） */
const supportedKeys = computed(() => new Set(online.platformSupport.keys()))
/** 顶部平台列表：每个平台名后跟一个信息图标，悬停图标显示该平台的具体音质档位 */
const supportedPlatforms = computed(() =>
  PLATFORMS.filter((p) => supportedKeys.value.has(p.key)).map((p) => ({
    key: p.key,
    label: p.label,
    qualitys: online.platformSupport.get(p.key)?.qualitys ?? [],
  })),
)
function platformQualityTip(p: { label: string; qualitys: string[] }): string {
  return `${p.label}：${p.qualitys.length ? p.qualitys.join(' / ') : '—'}`
}
function platformLabel(p: string): string {
  return PLATFORMS.find((x) => x.key === p)?.label ?? p
}

function goSourceSettings() {
  nav.go({ view: 'settings', section: 'online' })
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <!-- 顶栏：关键词 + 平台 + 音质 -->
    <div class="shrink-0 px-6 pt-5 pb-3">
      <div class="mb-3 flex items-center gap-3">
        <h1 class="shrink-0 text-lg font-semibold text-zinc-800 dark:text-zinc-100">{{ $t('online.title') }}</h1>
        <div
          v-if="supportedPlatforms.length"
          class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-zinc-400"
        >
          <span
            v-for="p in supportedPlatforms"
            :key="p.key"
            class="flex shrink-0 items-center gap-0.5"
          >
            <span>{{ p.label }}</span>
            <span
              class="-m-0.5 flex cursor-help items-center rounded p-0.5 transition-colors hover:text-zinc-600 dark:hover:text-zinc-200"
              v-tooltip="platformQualityTip(p)"
            >
              <InfoCircle class="h-3 w-3" />
            </span>
          </span>
        </div>
        <div class="ms-auto flex shrink-0 items-center gap-2 whitespace-nowrap">
          <span class="shrink-0 whitespace-nowrap text-xs text-zinc-400">{{ $t('online.quality') }}</span>
          <BaseSelect
            :model-value="quality"
            :options="qualityItems"
            size="sm"
            class="w-40 shrink-0"
            @update:model-value="onQualityChange"
          />
          <BaseButton
            variant="outline"
            size="sm"
            :icon="SettingsIconComp"
            :aria-label="$t('online.sourceSettings')"
            v-tooltip="$t('online.sourceSettings')"
            @click="goSourceSettings"
          >
            {{ $t('online.sourceSettings') }}
          </BaseButton>
        </div>
      </div>
      <div class="flex items-center gap-2">
        <BaseInput
          v-model="keyword"
          :placeholder="$t('online.searchPlaceholder')"
          :icon="Search"
          class="max-w-md flex-1"
          autocomplete="off"
          @keydown.enter="doSearch"
        />
        <BaseButton :loading="searching" :disabled="!keyword.trim()" @click="doSearch">
          {{ $t('online.search') }}
        </BaseButton>
      </div>
      <!-- 平台 chips -->
      <div class="mt-3 flex flex-wrap items-center gap-2">
        <button
          v-for="p in PLATFORMS"
          :key="p.key"
          type="button"
          class="group rounded-full border px-3 py-1 text-xs transition-colors"
          :class="
            p.searchDisabled
              ? 'cursor-not-allowed border-zinc-200 text-zinc-300 dark:border-zinc-700 dark:text-zinc-600'
              : selected.has(p.key)
                ? 'border-transparent bg-violet-500 text-white'
                : !supportedKeys.has(p.key)
                  ? 'border-dashed border-zinc-200 text-zinc-400 dark:border-zinc-700 dark:text-zinc-500'
                  : 'hover-accent-border border-zinc-300 text-zinc-500 dark:border-zinc-600 dark:text-zinc-400'
          "
          v-tooltip="
            p.searchDisabled
              ? $t('online.platformDisabled')
              : !supportedKeys.has(p.key)
                ? $t('online.platformNoSource')
                : ''
          "
          @click="togglePlatform(p.key)"
        >
          {{ p.label }}
        </button>
        <span class="ms-1 text-xs text-zinc-400">{{ $t('online.disclaimer') }}</span>
      </div>
    </div>

    <!-- 结果列表 -->
    <div ref="listEl" class="min-h-0 flex-1 overflow-y-auto px-6 pb-6" data-stagger>
      <template v-if="results.length">
        <div class="overflow-hidden rounded-xl border border-zinc-200 bg-white dark:border-zinc-700/60 dark:bg-zinc-900">
          <div
            v-for="(r, i) in results"
            :key="`${r.platform}:${r.songmid}`"
            class="group flex cursor-default items-center gap-3 px-4 py-2.5 transition-colors select-none"
            :class="[
              i > 0 ? 'border-t border-zinc-100 dark:border-zinc-800' : '',
              i === activeIndex
                ? 'bg-violet-50/80 shadow-[inset_3px_0_0_0_var(--color-violet-500)] ring-1 ring-inset ring-violet-200/60 dark:bg-violet-500/10 dark:ring-violet-400/20'
                : 'hover:bg-zinc-50 dark:hover:bg-zinc-800/60',
            ]"
            @dblclick="playRow(i)"
          >
            <!-- 封面 -->
            <div class="h-10 w-10 shrink-0 overflow-hidden rounded-md bg-zinc-100 dark:bg-zinc-800">
              <img
                v-if="r.coverToken"
                :src="onlineCoverUrl(r.coverToken)"
                class="h-full w-full object-cover"
                loading="lazy"
                alt=""
                @error="onCoverError(r)"
              />
              <div v-else class="flex h-full w-full items-center justify-center text-zinc-300 dark:text-zinc-600">
                <MusicNote class="h-4 w-4" />
              </div>
            </div>
            <!-- 信息 -->
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <!-- 播放行标识：跳动音条（暂停时静止） -->
                <span
                  v-if="i === activeIndex"
                  class="flex h-3.5 w-4 shrink-0 items-end justify-center gap-[2.5px]"
                  :class="player.playing ? '' : 'eq-paused'"
                  aria-hidden="true"
                >
                  <span class="eq-bar w-[3px] rounded-full bg-gradient-to-t from-violet-600 to-violet-400" style="animation-delay: 0s"></span>
                  <span class="eq-bar w-[3px] rounded-full bg-gradient-to-t from-violet-600 to-violet-400" style="animation-delay: 0.25s"></span>
                  <span class="eq-bar w-[3px] rounded-full bg-gradient-to-t from-violet-600 to-violet-400" style="animation-delay: 0.5s"></span>
                </span>
                <span
                  class="truncate text-sm font-medium"
                  :class="i === activeIndex ? 'text-violet-600 dark:text-violet-400' : 'text-zinc-800 dark:text-zinc-100'"
                >{{ r.name }}</span>
                <span
                  class="shrink-0 rounded bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400"
                >{{ platformLabel(r.platform) }}</span>
              </div>
              <div class="truncate text-xs text-zinc-400">
                {{ r.singer || $t('artist.unknownArtist') }}<template v-if="r.album"> · {{ r.album }}</template>
              </div>
            </div>
            <!-- 时长 -->
            <span class="shrink-0 text-xs tabular-nums text-zinc-400">{{ fmtDuration(r.durationMs) }}</span>
            <!-- 操作 -->
            <div class="flex shrink-0 items-center gap-1">
              <button
                type="button"
                class="hover-accent-border rounded-lg border border-transparent p-1.5 text-zinc-400 transition-colors hover:text-violet-500 dark:text-zinc-500"
                v-tooltip:right="$t('online.play')"
                @click="playRow(i)"
                @dblclick.stop
              >
                <component :is="i === activeIndex ? PlayBold : Play" class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="hover-accent-border rounded-lg border border-transparent p-1.5 text-zinc-400 transition-colors hover:text-violet-500 dark:text-zinc-500"
                v-tooltip:right="$t('online.addToQueue')"
                @click="enqueueRow(r)"
                @dblclick.stop
              >
                <Plus class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="hover-accent-border rounded-lg border border-transparent p-1.5 text-zinc-400 transition-colors hover:text-violet-500 disabled:opacity-40 dark:text-zinc-500"
                :disabled="downloading.has(`${r.platform}:${r.songmid}`)"
                v-tooltip:right="$t('online.download')"
                @click="openDownloadMenu(r, $event)"
                @dblclick.stop
              >
                <component
                  :is="downloading.has(`${r.platform}:${r.songmid}`) ? LoaderCircle : (i === activeIndex ? DownloadBold : Download)"
                  class="h-4 w-4"
                  :class="downloading.has(`${r.platform}:${r.songmid}`) ? 'animate-spin' : ''"
                />
              </button>
            </div>
          </div>
        </div>
        <!-- 逐平台失败信息 -->
        <div v-if="searchErrors.length" class="mt-3 space-y-1">
          <div
            v-for="e in searchErrors"
            :key="e.platform"
            class="flex items-center gap-1.5 text-xs text-amber-600 dark:text-amber-400"
          >
            <InfoCircle class="h-3.5 w-3.5 shrink-0" />
            <span
              class="min-w-0 truncate"
              :title="`${platformLabel(e.platform)}：${errorText(e.message)}`"
            >{{ platformLabel(e.platform) }}：{{ errorText(e.message) }}</span>
          </div>
        </div>
      </template>

      <!-- 空态 -->
      <template v-else>
        <div v-if="!hasScripts" class="flex h-full items-center justify-center">
          <EmptyState
            :icon="MusicNote"
            :title="$t('online.noScriptsTitle')"
            :description="$t('online.noScriptsHint')"
          >
            <BaseButton variant="outline" size="sm" :icon="SettingsIconComp" @click="goSourceSettings">
              {{ $t('online.gotoSourceSettings') }}
            </BaseButton>
          </EmptyState>
        </div>
        <div v-else-if="searching" class="flex h-full items-center justify-center">
          <div class="flex items-center gap-2 text-sm text-zinc-400">
            <LoaderCircle class="h-4 w-4 animate-spin" />
            {{ $t('online.searching') }}
          </div>
        </div>
        <div v-else class="flex h-full items-center justify-center">
          <EmptyState
            v-if="!searchPerformed"
            :icon="MusicNote"
            :title="$t('online.idleTitle')"
            :description="$t('online.idleHint')"
          />
          <EmptyState
            v-else
            :icon="MusicNote"
            :title="$t('online.emptyTitle')"
            :description="$t('online.emptyHint')"
          />
        </div>
      </template>
    </div>

    <!-- 下载音质菜单（Teleport 在组件内部处理） -->
    <ContextMenu
      v-if="dlMenu"
      :x="dlMenu.x"
      :y="dlMenu.y"
      :items="dlMenuItems"
      @close="dlMenu = null"
    />
  </div>
</template>

<style scoped>
/* 播放行跳动音条（与 TrackTable 同款动效；暂停时静止） */
.eq-paused .eq-bar {
  animation-play-state: paused;
}
.eq-bar {
  height: 100%;
  transform: scaleY(0.4);
  transform-origin: bottom;
  animation: eq 0.9s ease-in-out infinite alternate;
}
@keyframes eq {
  from {
    transform: scaleY(0.2);
  }
  to {
    transform: scaleY(1);
  }
}
</style>
