<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { MagnifierIcon as Search } from '@solar-icons/vue/linear/magnifier'
import { RefreshIcon as Spinner } from '@solar-icons/vue/linear/refresh'
import { MusicNoteIcon as MusicNote } from '@solar-icons/vue/linear/music-note'
import { GalleryIcon as Gallery } from '@solar-icons/vue/linear/gallery'
import { BaseButton, BaseCheckbox, BaseInput, BaseModal } from '@/components/ui'
import { api } from '@/api/commands'
import { onlineCoverUrl } from '@/api/scheme'
import { useOnlineSourcesStore } from '@/stores/onlineSources'
import { usePlayerStore } from '@/stores/player'
import { useAmbient } from '@/composables/useAmbient'
import { toast } from '@/composables/useToast'
import { errorText } from '@/i18n/error'
import { fetchOnlineLyricVariants, type OnlineLyricVariant } from '@/utils/onlineLyricChain'
import { lyricPreviewLines, lyricTextKind, researchKeyword, type LyricTextKind } from '@/utils/lyricPreview'
import type { LyricBundleText } from '@/utils/lrc'
import type { OnlineSearchError, OnlineSearchResult } from '@/types'
import { isOnlineTrack } from '@/types'

type ResearchMode = 'lyrics' | 'cover'

interface ResearchRow extends OnlineSearchResult {
  coverToken: string | null
  coverFailed: boolean
}

interface LyricVariantView {
  key: 'builtin' | 'script'
  source: 'builtin' | 'script'
  kind: LyricTextKind
  bundle: LyricBundleText
  lines: string[]
}

const props = defineProps<{
  open: boolean
  mode: ResearchMode
}>()

const emit = defineEmits<{ close: [] }>()

const { t: tr } = useI18n()
const player = usePlayerStore()
const online = useOnlineSourcesStore()
const { setAlbum } = useAmbient()

/** 公开搜索结果稳定的平台集合（mg 搜索接口受风控限制，不参与重搜） */
const RESEARCH_PLATFORMS = ['kg', 'kw', 'tx', 'wy'] as const

const PLATFORMS: Record<string, string> = {
  kg: '酷狗',
  kw: '酷我',
  tx: 'QQ',
  wy: '网易云',
  mg: '咪咕',
}

const keyword = ref('')
const searching = ref(false)
const results = ref<ResearchRow[]>([])
const errors = ref<OnlineSearchError[]>([])
const selectedKey = ref<string | null>(null)
const previewLoading = ref(false)
const lyricError = ref(false)
const lyricVariants = ref<LyricVariantView[]>([])
const selectedVariantKey = ref<string | null>(null)
const writeToFile = ref(false)
const writeToFileSupported = ref(false)
const applying = ref(false)
/** 打开弹窗时锁定的目标曲目：播放中切歌后弹窗自动关闭，防替换误落到新曲目 */
const targetTrackId = ref<number | null>(null)

/** 搜索/预览序号：关闭弹窗或连续切换关键词/结果时丢弃过期的异步回包 */
let searchSeq = 0
let previewSeq = 0
/** 同一结果的歌词预览缓存（platform:songmid → 逐字/逐行候选列表） */
const lyricCache = new Map<string, LyricVariantView[]>()

function rowKey(r: OnlineSearchResult): string {
  return `${r.platform}:${r.songmid}`
}

function platformLabel(platform: string): string {
  return PLATFORMS[platform] ?? platform
}

function fmtDuration(ms: number | null): string {
  if (!ms || ms <= 0) return '--:--'
  const total = Math.round(ms / 1000)
  const m = Math.floor(total / 60)
  const s = total % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

const title = computed(() =>
  props.mode === 'lyrics' ? tr('nowPlaying.researchLyrics') : tr('nowPlaying.researchCover'),
)

const currentLabel = computed(() => {
  const cur = player.current
  if (!cur) return ''
  return researchKeyword(cur.title, cur.artist)
})

const selectedRow = computed(
  () => results.value.find((r) => rowKey(r) === selectedKey.value) ?? null,
)

const selectedVariant = computed(
  () => lyricVariants.value.find((v) => v.key === selectedVariantKey.value) ?? null,
)

/** 本地曲目没有专辑信息时无法替换封面（在线曲目直接改当前曲目封面） */
const coverUnsupported = computed(() => {
  const cur = player.current
  if (props.mode !== 'cover' || !cur) return false
  return !isOnlineTrack(cur) && cur.albumId == null
})

const canApply = computed(() => {
  if (applying.value || previewLoading.value || !selectedRow.value) return false
  if (props.mode === 'lyrics') {
    return !!selectedVariant.value?.bundle.lyric?.trim() && selectedVariant.value.lines.length > 0
  }
  return (
    !!selectedRow.value.albumPic &&
    !!selectedRow.value.coverToken &&
    !selectedRow.value.coverFailed &&
    !coverUnsupported.value
  )
})

function lyricKindLabel(kind: LyricTextKind): string {
  if (kind === 'word') return tr('nowPlaying.researchLyricKindWord')
  if (kind === 'line') return tr('nowPlaying.researchLyricKindLine')
  return tr('nowPlaying.researchLyricKindPlain')
}

function lyricSourceLabel(source: 'builtin' | 'script'): string {
  return tr(
    source === 'builtin' ? 'nowPlaying.researchLyricSourceBuiltin' : 'nowPlaying.researchLyricSourceScript',
  )
}

const applyLabel = computed(() =>
  props.mode === 'lyrics'
    ? tr('nowPlaying.researchReplaceLyrics')
    : tr('nowPlaying.researchReplaceCover'),
)

function toVariantViews(variants: OnlineLyricVariant[]): LyricVariantView[] {
  return variants
    .map((v) => ({
      key: v.source,
      source: v.source,
      kind: lyricTextKind(v.bundle.lyric),
      bundle: v.bundle,
      lines: lyricPreviewLines(v.bundle.lyric),
    }))
    .filter((v) => v.lines.length > 0)
}

function applyVariantViews(views: LyricVariantView[]) {
  if (!views.length) return
  lyricVariants.value = views
  const cur = selectedVariantKey.value
  selectedVariantKey.value = cur && views.some((v) => v.key === cur) ? cur : views[0].key
  lyricError.value = false
  previewLoading.value = false
}

async function fetchLyricVariants(
  row: ResearchRow,
  shouldStop: () => boolean,
  onUpdate?: (views: LyricVariantView[]) => void,
): Promise<LyricVariantView[]> {
  const variants = await fetchOnlineLyricVariants(
    row.platform,
    {
      builtin: () => api.onlineLyric(row.platform, row.songmid),
      script: () => online.resolveLyric(row.platform, row.musicInfo),
    },
    shouldStop,
    (partial) => onUpdate?.(toVariantViews(partial)),
  )
  return toVariantViews(variants)
}

async function selectRow(row: ResearchRow) {
  const my = ++previewSeq
  const key = rowKey(row)
  selectedKey.value = key
  previewLoading.value = true
  lyricError.value = false
  lyricVariants.value = []
  selectedVariantKey.value = null

  if (props.mode !== 'lyrics') {
    if (!row.coverToken && row.albumPic) {
      const token = await online.coverToken(row.albumPic).catch(() => null)
      if (my !== previewSeq) return
      row.coverToken = token
    }
    if (my === previewSeq) previewLoading.value = false
    return
  }

  try {
    let views = lyricCache.get(key)
    if (!views) {
      views = await fetchLyricVariants(row, () => my !== previewSeq, (partial) => {
        if (my === previewSeq) applyVariantViews(partial)
      })
      if (my !== previewSeq) return
      if (views.length) lyricCache.set(key, views)
      else {
        lyricError.value = true
        return
      }
    }
    if (my !== previewSeq) return
    applyVariantViews(views)
  } catch {
    if (my === previewSeq) lyricError.value = true
  } finally {
    if (my === previewSeq) previewLoading.value = false
  }
}

async function runSearch() {
  const kw = keyword.value.trim()
  if (!kw) return
  const my = ++searchSeq
  searching.value = true
  results.value = []
  errors.value = []
  selectedKey.value = null
  lyricVariants.value = []
  selectedVariantKey.value = null
  lyricError.value = false
  previewLoading.value = false
  ++previewSeq
  try {
    const outcome = await api.onlineSearch(kw, [...RESEARCH_PLATFORMS], 10)
    if (my !== searchSeq) return
    const rows: ResearchRow[] = outcome.results.map((r) => ({
      ...r,
      coverToken: null,
      coverFailed: false,
    }))
    // 封面模式为每条结果登记缩略图代理 token（并行；失败静默 → 无封面占位）
    if (props.mode === 'cover') {
      await Promise.all(
        rows.map(async (row, i) => {
          if (!row.albumPic) return
          rows[i].coverToken = await online.coverToken(row.albumPic).catch(() => null)
        }),
      )
      if (my !== searchSeq) return
    }
    results.value = rows
    errors.value = outcome.errors
    if (rows.length) {
      const first = props.mode === 'cover' ? rows.find((r) => r.albumPic) ?? rows[0] : rows[0]
      void selectRow(first)
    }
  } catch (err) {
    if (my !== searchSeq) return
    errors.value = [{ platform: '', message: errorText(err) }]
  } finally {
    if (my === searchSeq) searching.value = false
  }
}

async function apply() {
  const row = selectedRow.value
  const targetId = targetTrackId.value
  if (!canApply.value || !row || applying.value) return
  if (targetId == null || player.current?.id !== targetId) {
    toast(tr('nowPlaying.researchTrackChanged'), 'info', 'np-research')
    emit('close')
    return
  }
  applying.value = true
  try {
    const writeFile = writeToFileSupported.value && writeToFile.value
    if (props.mode === 'lyrics') {
      const bundle = selectedVariant.value?.bundle ?? null
      const ok = bundle ? await player.applyLyricChoice(bundle, { writeFile }) : false
      if (player.current?.id !== targetId) {
        emit('close')
        return
      }
      if (!ok) {
        toast(tr('nowPlaying.researchApplyFailed'), 'error', 'np-research')
        return
      }
      toast(tr('nowPlaying.researchLyricsReplaced'), 'info', 'np-research')
    } else {
      let token = row.coverToken
      if (!token && row.albumPic) {
        token = await online.coverToken(row.albumPic).catch(() => null)
      }
      const ok = row.albumPic
        ? await player.applyCoverChoice(row.albumPic, token, { writeFile })
        : false
      if (player.current?.id !== targetId) {
        emit('close')
        return
      }
      if (!ok) {
        toast(tr('nowPlaying.researchApplyFailed'), 'error', 'np-research')
        return
      }
      const albumId = player.current?.albumId
      if (albumId != null) void setAlbum(albumId, true)
      toast(tr('nowPlaying.researchCoverReplaced'), 'info', 'np-research')
    }
    emit('close')
  } catch (err) {
    if (player.current?.id === targetId) toast(errorText(err), 'error', 'np-research')
  } finally {
    applying.value = false
  }
}

function close() {
  emit('close')
}

watch(
  () => [props.open, props.mode] as const,
  ([open]) => {
    if (!open) {
      ++searchSeq
      ++previewSeq
      searching.value = false
      previewLoading.value = false
      applying.value = false
      targetTrackId.value = null
      return
    }
    const cur = player.current
    if (!cur) return
    targetTrackId.value = cur.id
    writeToFile.value = false
    writeToFileSupported.value = false
    if (!isOnlineTrack(cur)) {
      const trackId = cur.id
      void api
        .trackFileWritable(trackId)
        .then((ok) => {
          if (props.open && targetTrackId.value === trackId) writeToFileSupported.value = ok
        })
        .catch(() => {})
    }
    keyword.value = researchKeyword(cur.title, cur.artist)
    results.value = []
    errors.value = []
    selectedKey.value = null
    lyricVariants.value = []
    selectedVariantKey.value = null
    lyricError.value = false
    void runSearch()
  },
  { immediate: true },
)

// 播放中切歌（自然播完自动下一首 / 快捷键等）：关闭弹窗并丢弃旧歌的搜索结果
watch(
  () => player.current?.id ?? null,
  (id) => {
    if (!props.open || targetTrackId.value == null) return
    if (id !== targetTrackId.value) {
      toast(tr('nowPlaying.researchTrackChanged'), 'info', 'np-research')
      emit('close')
    }
  },
)
</script>

<template>
  <BaseModal :open="open" :title="title" size="xl" @close="close">
    <div class="space-y-3">
      <div class="truncate text-xs text-zinc-500 dark:text-zinc-400">
        {{ currentLabel }}
      </div>
      <div class="flex items-center gap-2">
        <BaseInput
          v-model="keyword"
          :placeholder="$t('nowPlaying.researchKeywordPlaceholder')"
          :icon="Search"
          class="flex-1"
          autocomplete="off"
          @keydown.enter="runSearch"
        />
        <BaseButton :loading="searching" :disabled="!keyword.trim()" @click="runSearch">
          {{ $t('nowPlaying.researchSearch') }}
        </BaseButton>
      </div>
      <div v-if="errors.length" class="flex flex-wrap gap-x-3 gap-y-0.5 text-[11px] text-amber-600 dark:text-amber-400">
        <span
          v-for="e in errors"
          :key="e.platform || e.message"
          class="max-w-full truncate"
          :title="`${e.platform ? `${platformLabel(e.platform)}：` : ''}${errorText(e.message)}`"
        >
          {{ e.platform ? `${platformLabel(e.platform)}：` : '' }}{{ errorText(e.message) }}
        </span>
      </div>

      <div class="grid h-[360px] grid-cols-2 gap-3">
        <!-- 搜索结果列表 -->
        <div class="min-h-0 overflow-y-auto rounded-xl border border-zinc-200 bg-white dark:border-zinc-700/60 dark:bg-zinc-900">
          <div v-if="searching" class="flex h-full items-center justify-center gap-2 text-xs text-zinc-400">
            <Spinner class="h-4 w-4 animate-spin" />
            {{ $t('nowPlaying.researchSearching') }}
          </div>
          <div v-else-if="!results.length" class="flex h-full items-center justify-center px-4 text-center text-xs text-zinc-400">
            {{ $t('nowPlaying.researchNoResults') }}
          </div>
          <template v-else>
            <button
              v-for="(r, i) in results"
              :key="rowKey(r)"
              type="button"
              class="flex w-full cursor-pointer items-center gap-2.5 px-3 py-2 text-left transition-colors"
              :class="[
                i > 0 ? 'border-t border-zinc-100 dark:border-zinc-800' : '',
                selectedKey === rowKey(r)
                  ? 'bg-violet-50/80 dark:bg-violet-500/10'
                  : 'hover:bg-zinc-50 dark:hover:bg-zinc-800/60',
              ]"
              @click="selectRow(r)"
            >
              <div class="h-9 w-9 shrink-0 overflow-hidden rounded-md bg-zinc-100 dark:bg-zinc-800">
                <img
                  v-if="mode === 'cover' && r.coverToken && !r.coverFailed"
                  :src="onlineCoverUrl(r.coverToken)"
                  class="h-full w-full object-cover"
                  loading="lazy"
                  alt=""
                  @error="r.coverFailed = true"
                />
                <div v-else class="flex h-full w-full items-center justify-center text-zinc-300 dark:text-zinc-600">
                  <Gallery v-if="mode === 'cover'" class="h-4 w-4" />
                  <MusicNote v-else class="h-4 w-4" />
                </div>
              </div>
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-1.5">
                  <span class="truncate text-sm font-medium text-zinc-800 dark:text-zinc-100">{{ r.name }}</span>
                  <span class="shrink-0 rounded bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                    {{ platformLabel(r.platform) }}
                  </span>
                </div>
                <div class="truncate text-xs text-zinc-400">
                  {{ r.singer || $t('artist.unknownArtist') }}<template v-if="r.album"> · {{ r.album }}</template>
                </div>
              </div>
              <span class="shrink-0 text-xs tabular-nums text-zinc-400">{{ fmtDuration(r.durationMs) }}</span>
            </button>
          </template>
        </div>

        <!-- 预览区：确认替换前先预览所选结果的歌词 / 封面 -->
        <div class="min-h-0 overflow-y-auto rounded-xl border border-zinc-200 bg-zinc-50/60 p-3 dark:border-zinc-700/60 dark:bg-zinc-900/50">
          <div v-if="!selectedRow" class="flex h-full items-center justify-center px-3 text-center text-xs text-zinc-400">
            {{ $t('nowPlaying.researchSelectHint') }}
          </div>

          <div v-else-if="mode === 'cover'" class="flex flex-col items-center gap-3">
            <div class="flex aspect-square w-full max-w-[220px] items-center justify-center overflow-hidden rounded-xl bg-zinc-100 dark:bg-zinc-800">
              <img
                v-if="selectedRow.coverToken && !selectedRow.coverFailed"
                :src="onlineCoverUrl(selectedRow.coverToken)"
                class="h-full w-full object-cover"
                alt=""
                @error="selectedRow.coverFailed = true"
              />
              <Gallery v-else class="h-10 w-10 text-zinc-300 dark:text-zinc-600" />
            </div>
            <div class="w-full text-center">
              <div class="truncate text-sm font-medium text-zinc-800 dark:text-zinc-100">{{ selectedRow.name }}</div>
              <div class="truncate text-xs text-zinc-400">
                {{ selectedRow.singer || $t('artist.unknownArtist') }}<template v-if="selectedRow.album"> · {{ selectedRow.album }}</template>
              </div>
              <div v-if="previewLoading" class="mt-2 flex items-center justify-center gap-1.5 text-xs text-zinc-400">
                <Spinner class="h-3.5 w-3.5 animate-spin" />
              </div>
              <div
                v-else-if="!selectedRow.albumPic || !selectedRow.coverToken || selectedRow.coverFailed"
                class="mt-2 text-xs text-zinc-400"
              >
                {{ $t('nowPlaying.researchNoCoverResult') }}
              </div>
              <div v-else-if="coverUnsupported" class="mt-2 text-xs text-amber-600 dark:text-amber-400">
                {{ $t('nowPlaying.researchCoverNoAlbum') }}
              </div>
            </div>
          </div>

          <template v-else>
            <div v-if="previewLoading" class="flex h-full items-center justify-center gap-2 text-xs text-zinc-400">
              <Spinner class="h-4 w-4 animate-spin" />
              {{ $t('nowPlaying.researchLyricsLoading') }}
            </div>
            <div v-else-if="lyricError || !selectedVariant" class="flex h-full flex-col items-center justify-center gap-1 px-3 text-center text-xs text-zinc-400">
              <span>{{ $t('nowPlaying.researchNoLyricsResult') }}</span>
              <span>{{ $t('nowPlaying.researchNoLyricsHint') }}</span>
            </div>
            <div v-else class="space-y-2">
              <div class="truncate text-xs text-zinc-400">
                {{ selectedRow.name }}<template v-if="selectedRow.singer"> · {{ selectedRow.singer }}</template>
              </div>
              <!-- 歌词候选：逐字/逐行 + 来源（平台接口/音源脚本），多候选可点击切换预览 -->
              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  v-for="v in lyricVariants"
                  :key="v.key"
                  type="button"
                  class="inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[11px] transition-colors"
                  :class="
                    v.key === selectedVariantKey
                      ? 'border-violet-300 bg-violet-50 text-violet-700 dark:border-violet-400/40 dark:bg-violet-500/10 dark:text-violet-300'
                      : 'border-zinc-200 bg-white text-zinc-500 hover:text-zinc-700 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200'
                  "
                  @click="selectedVariantKey = v.key"
                >
                  <span class="font-medium">{{ lyricKindLabel(v.kind) }}</span>
                  <span class="opacity-70">{{ lyricSourceLabel(v.source) }}</span>
                </button>
              </div>
              <div class="pt-1 text-[13px] leading-6 text-zinc-700 dark:text-zinc-200">
                <div v-for="(line, i) in selectedVariant.lines" :key="i">{{ line }}</div>
              </div>
            </div>
          </template>
        </div>
      </div>
    </div>

    <template #footer>
      <span class="me-auto self-center text-xs text-zinc-400">
        {{ coverUnsupported ? $t('nowPlaying.researchCoverNoAlbum') : $t('nowPlaying.researchApplyHint') }}
      </span>
      <BaseCheckbox
        v-if="writeToFileSupported && !coverUnsupported"
        v-model="writeToFile"
        size="sm"
        :label="$t('nowPlaying.researchWriteFile')"
        class="me-2 self-center"
      />
      <BaseButton variant="ghost" size="sm" @click="close">{{ $t('dialog.cancel') }}</BaseButton>
      <BaseButton size="sm" :disabled="!canApply" :loading="applying" @click="apply">
        {{ applyLabel }}
      </BaseButton>
    </template>
  </BaseModal>
</template>
