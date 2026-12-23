/**
 * 歌词来源优先级（设置页歌词分区与桌面歌词设置弹窗共用）：
 * 值为逗号分隔的来源顺序，Rust 侧取歌词时按此顺序尝试（见 src-tauri/src/lyrics.rs lyric_priority）。
 * 模块级共享状态，保证两处挂载时显示与修改即时同步。
 */
import { computed, onMounted, ref } from 'vue'
import { api } from '@/api/commands'
import { usePlayerStore } from '@/stores/player'
import { toast } from '@/composables/useToast'
import { t } from '@/i18n/translate'
import type { SelectOption } from '@/components/ui'

const LYRIC_PRIORITY_KEY = 'lm.lyricPriority'
const LYRIC_PRIORITY_PARTS = ['qrc', 'lrc', 'embedded'] as const
const LYRIC_SRC_LABEL_KEYS = {
  qrc: 'settings.lyricSrcQrc',
  lrc: 'settings.lyricSrcLrc',
  embedded: 'settings.lyricSrcEmbedded',
} as const
type LyricSrcPart = (typeof LYRIC_PRIORITY_PARTS)[number]

/** 解析并修补顺序：非法项忽略、重复去重、缺失层级按默认顺序补齐（三种来源都保留） */
function normalizeLyricPriority(v: string | null | undefined): string {
  const out: LyricSrcPart[] = []
  for (const part of (v ?? '').split(',')) {
    const p = part.trim() as LyricSrcPart
    if ((LYRIC_PRIORITY_PARTS as readonly string[]).includes(p) && !out.includes(p)) {
      out.push(p)
    }
  }
  for (const p of LYRIC_PRIORITY_PARTS) {
    if (!out.includes(p)) out.push(p)
  }
  return out.join(',')
}

/** N 个来源的全排列 → 6 个预设顺序选项（标签形如「外挂 QRC → 外挂 LRC → 内嵌歌词」） */
function permutations<T>(items: T[]): T[][] {
  if (items.length <= 1) return [items]
  return items.flatMap((item, i) =>
    permutations(items.filter((_, j) => j !== i)).map((rest) => [item, ...rest]),
  )
}

const lyricPriority = ref(normalizeLyricPriority(localStorage.getItem(LYRIC_PRIORITY_KEY)))
let lyricPriorityTouched = false

function onLyricPriorityChange(val: string | number) {
  const v = normalizeLyricPriority(String(val))
  lyricPriorityTouched = true // 用户已手动操作：启动期的 SQLite 回读不得再回滚此值
  lyricPriority.value = v
  localStorage.setItem(LYRIC_PRIORITY_KEY, v)
  // 同步到 SQLite，供 Rust 侧取歌词时读取；当前曲目歌词按新优先级立即重载
  api.setSetting(LYRIC_PRIORITY_KEY, v).catch(() => {})
  usePlayerStore().reloadLyrics()
  toast(t('settings.lyricPrioritySaved'))
}

export function useLyricPriority() {
  const lyricPriorityOptions = computed<SelectOption[]>(() =>
    permutations([...LYRIC_PRIORITY_PARTS]).map((order) => ({
      value: order.join(','),
      label: order.map((s) => t(LYRIC_SRC_LABEL_KEYS[s])).join(' → '),
    })),
  )

  onMounted(() => {
    api
      .getSetting(LYRIC_PRIORITY_KEY)
      .then((v) => {
        if (lyricPriorityTouched || !v) return
        const n = normalizeLyricPriority(v)
        lyricPriority.value = n
        localStorage.setItem(LYRIC_PRIORITY_KEY, n)
      })
      .catch(() => {})
  })

  return { lyricPriority, lyricPriorityOptions, onLyricPriorityChange }
}
