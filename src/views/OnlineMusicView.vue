<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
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
import { useOnlineSourcesStore } from '@/stores/onlineSources'
import { useNav } from '@/composables/useNav'
import { toast } from '@/composables/useToast'
import { errorText } from '@/i18n/error'
import EmptyState from '@/components/EmptyState.vue'
import { BaseButton, BaseInput, BaseSelect } from '@/components/ui'
import type { SelectOption } from '@/components/ui'
import type { OnlineSearchResult, OnlineTrack } from '@/types'
import { isOnlineTrack } from '@/types'
import { composeExternalLrc, wordLrcToLineLrc } from '@/utils/lrc'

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
  { key: 'kw', label: '酷我' },
  { key: 'kg', label: '酷狗' },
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
      return '不限'
    case '128k':
      return '标准 128k'
    case '320k':
      return '高品 320k'
    case 'flac':
      return '无损 FLAC'
    case 'flac24bit':
      return 'Hi-Res 24bit'
    default:
      return q
  }
}
const quality = ref(localStorage.getItem(LS_QUALITY) ?? '320k')
function onQualityChange(v: string | number) {
  quality.value = String(v)
  localStorage.setItem(LS_QUALITY, quality.value)
}

const selected = ref<Set<string>>(new Set(PLATFORMS.filter((p) => !p.searchDisabled).map((p) => p.key)))
function togglePlatform(key: string) {
  const def = PLATFORMS.find((p) => p.key === key)
  if (def?.searchDisabled) return
  const next = new Set(selected.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  selected.value = next
}

// ---- 搜索 ----
const keyword = ref('')
const searching = ref(false)
interface ResultRow extends OnlineSearchResult {
  /** 登记好的封面代理 token（null = 无封面/未登记） */
  coverToken: string | null
}
const results = ref<ResultRow[]>([])
const searchErrors = ref<{ platform: string; message: string }[]>([])

onMounted(() => {
  void online.init()
  // 下载进度事件：toast 原地更新（key = 文件名）
  void listen<{ downloaded: number; total: number }>('online:download-progress', (e) => {
    const { downloaded, total } = e.payload
    if (total > 0) {
      const pct = Math.min(100, Math.round((downloaded / total) * 100))
      toast(t('online.downloadProgress', { pct: String(pct) }), 'info', 'online-download')
    }
  })
})

async function doSearch() {
  const kw = keyword.value.trim()
  if (!kw) return
  if (!selected.value.size) {
    toast(t('online.selectPlatformFirst'), 'error')
    return
  }
  searching.value = true
  searchErrors.value = []
  try {
    const outcome = await api.onlineSearch(kw, [...selected.value], 20)
    // 逐条登记封面代理 token（并行；失败静默 → 无封面占位）
    const rows: ResultRow[] = outcome.results.map((r) => ({ ...r, coverToken: null }))
    await Promise.all(
      rows.map(async (row, i) => {
        if (!row.albumPic) return
        const token = await online.coverToken(row.albumPic).catch(() => null)
        rows[i].coverToken = token
      }),
    )
    results.value = rows
    searchErrors.value = outcome.errors
    if (!rows.length && outcome.errors.length) {
      toast(t('online.searchAllFailed'), 'error')
    }
  } catch (err) {
    toast(errorText(err), 'error')
  } finally {
    searching.value = false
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
    musicInfo: r.musicInfo,
  }
}

let seq = -1
// id 分配：会话内按结果行分配稳定负数 id（重复搜索同一行复用同一 id，队列判重才生效）
const rowIds = new Map<string, number>()
function idFor(key: string): number {
  let id = rowIds.get(key)
  if (id === undefined) {
    id = --seq
    rowIds.set(key, id)
  }
  return id
}

function queueTracks(): OnlineTrack[] {
  return results.value.map((r) => toQueueTrack(r, idFor(`${r.platform}:${r.songmid}`)))
}

function enqueueRow(r: ResultRow) {
  player.enqueue(toQueueTrack(r, idFor(`${r.platform}:${r.songmid}`)))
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
const downloading = ref(new Set<string>())

interface LyricBundle {
  lyric: string | null
  trans: string | null
  roma: string | null
}

/** 取歌词（脚本 lyric → 平台公开接口回退），带翻译/罗马音；失败静默 */
async function fetchLyricForDownload(r: ResultRow): Promise<LyricBundle> {
  try {
    const s = await online.resolveLyric(r.platform, r.musicInfo)
    if (s?.lyric) return { lyric: s.lyric, trans: s.tlyric, roma: s.rlyric }
  } catch {
    /* 脚本不支持 */
  }
  try {
    const res = await api.onlineLyric(r.platform, r.songmid)
    if (res?.lyric) return { lyric: res.lyric, trans: res.trans, roma: res.roma }
  } catch {
    /* 接口不可用 */
  }
  return { lyric: null, trans: null, roma: null }
}

async function downloadRow(r: ResultRow) {
  const key = `${r.platform}:${r.songmid}`
  if (downloading.value.has(key)) return
  try {
    downloading.value.add(key)
    // 预先解析（复用队列里已解析过的缓存），失败尽早提示；歌词并行取
    const [{ url }, lyricBundle] = await Promise.all([
      online.resolveMusicUrl(r.platform, r.musicInfo, quality.value),
      fetchLyricForDownload(r),
    ])
    // 内置歌词只写行级（kg 逐字格式降级）；外置 .lrc 保留逐字 + 罗马音/译文副行
    const embeddedLyric = lyricBundle.lyric ? wordLrcToLineLrc(lyricBundle.lyric) : null
    const externalLrc = lyricBundle.lyric
      ? composeExternalLrc(lyricBundle.lyric, { trans: lyricBundle.trans, roma: lyricBundle.roma })
      : null
    const baseName = `${r.singer || '未知歌手'} - ${r.name}`
    const ext = online.extFromUrl(url) || 'mp3'
    // 静默模式：勾选「默认下载到该目录」后不再弹保存对话框
    let dir: string
    let fileName: string
    if (online.downloadUseDefault && online.downloadDir) {
      dir = online.downloadDir
      fileName = `${baseName}.${ext}`.replace(/[\\/:*?"<>|]/g, ' ').replace(/\s+/g, ' ').trim()
    } else {
      const path = await saveDialog({
        defaultPath: `${baseName}.${ext}`,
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
const supportLabel = computed(() => {
  const entries = [...online.platformSupport.entries()]
  if (!entries.length) return ''
  return entries.map(([p, info]) => `${platformLabel(p)}(${info.qualitys.join('/')})`).join(' · ')
})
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
        <h1 class="text-lg font-semibold text-zinc-800 dark:text-zinc-100">{{ $t('online.title') }}</h1>
        <span
          v-if="supportLabel"
          class="truncate text-xs text-zinc-400"
          v-tooltip="supportLabel"
        >{{ supportLabel }}</span>
        <div class="flex items-center gap-2 whitespace-nowrap">
          <span class="shrink-0 whitespace-nowrap text-xs text-zinc-400">{{ $t('online.quality') }}</span>
          <BaseSelect
            :model-value="quality"
            :options="qualityItems"
            size="sm"
            class="w-40 shrink-0"
            @update:model-value="onQualityChange"
          />
        </div>
      </div>
      <div class="flex items-center gap-2">
        <BaseInput
          v-model="keyword"
          :placeholder="$t('online.searchPlaceholder')"
          :icon="Search"
          class="max-w-md flex-1"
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
    <div class="min-h-0 flex-1 overflow-y-auto px-6 pb-6" data-stagger>
      <template v-if="results.length">
        <div class="overflow-hidden rounded-xl border border-zinc-200 bg-white dark:border-zinc-700/60 dark:bg-zinc-900">
          <div
            v-for="(r, i) in results"
            :key="`${r.platform}:${r.songmid}`"
            class="group flex items-center gap-3 px-4 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60"
            :class="i > 0 ? 'border-t border-zinc-100 dark:border-zinc-800' : ''"
          >
            <!-- 封面 -->
            <div class="h-10 w-10 shrink-0 overflow-hidden rounded-md bg-zinc-100 dark:bg-zinc-800">
              <img
                v-if="r.coverToken"
                :src="onlineCoverUrl(r.coverToken)"
                class="h-full w-full object-cover"
                loading="lazy"
                alt=""
              />
              <div v-else class="flex h-full w-full items-center justify-center text-zinc-300 dark:text-zinc-600">
                <MusicNote class="h-4 w-4" />
              </div>
            </div>
            <!-- 信息 -->
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <span class="truncate text-sm font-medium text-zinc-800 dark:text-zinc-100">{{ r.name }}</span>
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
              >
                <component :is="i === activeIndex ? PlayBold : Play" class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="hover-accent-border rounded-lg border border-transparent p-1.5 text-zinc-400 transition-colors hover:text-violet-500 dark:text-zinc-500"
                v-tooltip:right="$t('online.addToQueue')"
                @click="enqueueRow(r)"
              >
                <Plus class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="hover-accent-border rounded-lg border border-transparent p-1.5 text-zinc-400 transition-colors hover:text-violet-500 disabled:opacity-40 dark:text-zinc-500"
                :disabled="downloading.has(`${r.platform}:${r.songmid}`)"
                v-tooltip:right="$t('online.download')"
                @click="downloadRow(r)"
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
            <InfoCircle class="h-3.5 w-3.5" />
            <span>{{ platformLabel(e.platform) }}：{{ e.message }}</span>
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
          <EmptyState :icon="MusicNote" :title="$t('online.emptyTitle')" :description="$t('online.emptyHint')" />
        </div>
      </template>
    </div>
  </div>
</template>
