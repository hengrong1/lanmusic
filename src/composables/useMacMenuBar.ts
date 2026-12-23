import { ref, watch } from 'vue'
import { api, type MacMenuBarPayload } from '@/api/commands'
import { usePlayerStore } from '@/stores/player'
import { IS_MAC, IS_TAURI } from '@/utils/platform'

/**
 * macOS 菜单栏歌词 / Touch Bar 歌词（原生 AppKit 自绘，见 src-tauri/src/macos_menubar.rs）。
 * - 设置存 localStorage，主窗口（App）初始化后把配置 + 当前歌词 / 进度推给 Rust；
 * - 切歌、换歌词行、播放状态变化即时推送，播放中用 1Hz 心跳更新进度；
 * - 非 macOS 平台不初始化、不推送（设置 UI 也只在 macOS 渲染）。
 */

export interface MacMenuBarConfig {
  /** 菜单栏仅显示图标（开启时不显示歌词，交回应用图标；关闭则显示歌词） */
  iconOnly: boolean
  /** 菜单栏歌词宽度（逻辑像素，135–300） */
  width: number
  /** 歌词下方显示播放进度条 */
  showProgress: boolean
  /** 鼠标移入歌词时显示 上一首 / 播放暂停 / 下一首 */
  showControls: boolean
  /** Touch Bar 显示歌词 */
  touchBar: boolean
}

export const MENUBAR_WIDTH_MIN = 135
export const MENUBAR_WIDTH_MAX = 300
const LS_KEY = 'lm.macMenuBar'
const DEFAULTS: MacMenuBarConfig = {
  iconOnly: true,
  width: 200,
  showProgress: true,
  showControls: true,
  touchBar: true,
}

function clampWidth(v: number): number {
  if (!Number.isFinite(v)) return DEFAULTS.width
  return Math.min(MENUBAR_WIDTH_MAX, Math.max(MENUBAR_WIDTH_MIN, Math.round(v)))
}

function load(): MacMenuBarConfig {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (raw) {
      const s = JSON.parse(raw) as Partial<MacMenuBarConfig>
      return {
        iconOnly: s.iconOnly !== false,
        width: clampWidth(Number(s.width)),
        showProgress: s.showProgress !== false,
        showControls: s.showControls !== false,
        touchBar: s.touchBar !== false,
      }
    }
  } catch {
    /* 损坏则用默认值 */
  }
  return { ...DEFAULTS }
}

// 模块级单例：设置面板与 App 同步共用同一份状态
const config = ref<MacMenuBarConfig>(load())
let started = false
/** 初始化后桥接出的推送函数（App 未挂载时为空，实参由 setMacMenuBar 的预推送兜底） */
let pushFn: (() => void) | null = null

function persist() {
  try {
    localStorage.setItem(LS_KEY, JSON.stringify(config.value))
  } catch {
    /* ignore */
  }
}

/** 更新一项设置（设置面板调用）：限幅 + 持久化 + 立即推送（拖动宽度滑块即时生效） */
export function setMacMenuBar<K extends keyof MacMenuBarConfig>(
  key: K,
  value: MacMenuBarConfig[K],
) {
  const next = (key === 'width' ? clampWidth(Number(value)) : value) as MacMenuBarConfig[K]
  if (config.value[key] === next) return
  config.value = { ...config.value, [key]: next }
  persist()
  pushFn?.()
}

export function useMacMenuBar() {
  if (!started) {
    started = true
    if (IS_MAC) init()
  }
  return { config }
}

function init() {
  const player = usePlayerStore()

  /** 当前歌词行文本（未加载 / 纯文本歌词 / 前奏未到首行时返回空串，由 Rust 回退歌名） */
  function currentLyric(): string {
    const lines = player.lyricsLines
    if (lines?.length) {
      const i = player.activeLyricIndex
      const line = i >= 0 ? lines[i] : undefined
      if (line?.text) return line.text.trim()
    }
    return ''
  }

  /** 当前行的逐字时间轴（行级歌词返回空数组）：与 lyricsLines 行下标一一对应 */
  function currentWords(): MacMenuBarPayload['words'] {
    const wl = player.lyricsWordLines
    if (!wl?.length || !player.lyricsLines?.length) return []
    const i = player.activeLyricIndex
    const line = i >= 0 ? wl[i] : undefined
    return line && line.words.length > 1
      ? line.words.map((w) => ({ word: w.word, startTime: w.startTime, endTime: w.endTime }))
      : []
  }

  function push() {
    if (!IS_TAURI) return
    const cur = player.current
    const dur = cur?.duration ?? 0
    const pos = Number.isFinite(player.position) ? Math.max(0, player.position) : 0
    const durationMs = Number.isFinite(dur) && dur > 0 ? dur * 1000 : 0
    const payload: MacMenuBarPayload = {
      iconOnly: config.value.iconOnly,
      width: config.value.width,
      showProgress: config.value.showProgress,
      showControls: config.value.showControls,
      touchBar: config.value.touchBar,
      text: currentLyric(),
      title: cur?.title ?? '',
      artist: cur?.artist ?? '',
      playing: player.playing,
      running: player.playing && !player.buffering,
      rate: player.rate,
      positionMs: durationMs > 0 ? Math.min(pos * 1000, durationMs) : pos * 1000,
      durationMs,
      // 逐字染色时钟：与 words 同基准（歌词轴，含偏移）；Rust 侧按锚点本地 30fps 插值
      lyricMs: (player.audio.currentTime - player.lyricOffset) * 1000,
      words: currentWords(),
      hasTrack: !!cur,
    }
    void api.macMenuBarUpdate(payload).catch(() => {})
  }
  pushFn = push

  // 启动：推送一次（恢复上次显示 / 应用上次设置）
  push()

  // 切歌、播放暂停、歌词加载 / 换行即时推送
  watch(
    [
      () => player.current,
      () => player.playing,
      () => player.lyricsLines,
      () => player.activeLyricIndex,
      () => player.lyricOffset,
      () => player.rate,
    ],
    () => push(),
  )

  // 进度跳变（seek / 缓冲重定位 / 切到逐字行后首次对齐）：播放中 timeupdate 约 4Hz，
  // 仅在启用 Touch Bar 且当前行有逐字时随进度刷新锚点，避免拖动进度条后逐字高亮延迟
  watch(
    () => player.position,
    () => {
      if (config.value.touchBar && currentWords().length) push()
    },
  )

  // 进度心跳 1Hz（菜单栏进度条 + 逐字锚点校准）；图标模式且 Touch Bar 关闭时无需推送
  window.setInterval(() => {
    if (config.value.iconOnly && !config.value.touchBar) return
    push()
  }, 1000)
}
