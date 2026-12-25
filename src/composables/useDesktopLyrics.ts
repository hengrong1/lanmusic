import { computed, ref, watch } from 'vue'
import { emit, listen } from '@tauri-apps/api/event'
import { api } from '@/api/commands'
import { usePlayerStore } from '@/stores/player'
import { getAppFont } from '@/composables/useAppFont'
import { toast } from '@/composables/useToast'
import { t } from '@/i18n/translate'
import { errorText } from '@/i18n/error'
import type { QrcWord } from '@/types'

/** 桌面歌词配置 */
export interface DeskLyricsConfig {
  /** 显示行数：1=仅当前行，2=当前行+下一行 */
  lines: 1 | 2
  /** 对齐方式：split=左右分离（仅双行：当前行左对齐、下一行右对齐） */
  align: 'left' | 'center' | 'right' | 'split'
  /** 播放行文字颜色 */
  color: string
  /** 未播放行文字颜色 */
  pendingColor: string
  /** 字号（px，两行相同） */
  fontSize: number
  /** 歌词背景色（配合 bgOpacity 使用） */
  bgColor: string
  /** 背景不透明度 0~0.85（0 = 无背景） */
  bgOpacity: number
  /** 是否显示文字描边 */
  outline: boolean
  /** 描边颜色 */
  outlineColor: string
  /** 是否加粗 */
  bold: boolean
  /** 有翻译的行在歌词下方显示译文副行（一行歌词、一行翻译） */
  showTranslation: boolean
}

/**
 * 空歌词占位符：三个中点（U+00B7）'···'。
 * 与播放页 / 播放条 / 歌词面板保持一致——桌面歌词原先显示「暂无歌词」，
 * 与其它界面不统一，这里统一用省略点。
 */
export const EMPTY_LYRIC = '\u00B7\u00B7\u00B7'

const LS_KEY = 'lm.deskLyrics'
const DEFAULT_CONFIG: DeskLyricsConfig = {
  lines: 2,
  /** 默认「左右分离」：双行时当前行左对齐、下一行右对齐 */
  align: 'split',
  color: '#a78bfa',
  pendingColor: '#22d3ee',
  fontSize: 34,
  bgColor: '#000000',
  bgOpacity: 0.35,
  // 描边默认关闭（逐字渐变本身可读性足够）；开启时默认灰色——黑色在深色壁纸上几乎不可见
  outline: false,
  outlineColor: '#808080',
  bold: true,
  // 翻译副行默认开（有翻译就显示）；旧存档缺该字段时经默认值合并自动获得，无需 bump CONFIG_VERSION
  showTranslation: true,
}
/** 存档版本：v1（无版本号）为旧默认（描边开 + 黑色），v2 为「居中 + 无描边」，v3 为「左右分离」 */
const CONFIG_VERSION = 3

function loadState(): { enabled: boolean; config: DeskLyricsConfig } {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (raw) {
      const s = JSON.parse(raw) as {
        enabled?: boolean
        config?: Partial<DeskLyricsConfig>
        version?: number
      }
      const config = { ...DEFAULT_CONFIG, ...s.config }
      // 旧版存档迁移（先迁移、后校验，否则迁移可能造出非法组合）：
      // · v1（无版本号）：描边收敛到新默认（关闭 + 灰色）
      // · v3：对齐默认由「居中」改为「左右分离」——旧存档里的 'center' 无法区分
      //   「沿用旧默认」与「用户特意选的居中」，一律按默认迁移（可在设置里改回）
      if (!s.version) {
        config.outline = DEFAULT_CONFIG.outline
        config.outlineColor = DEFAULT_CONFIG.outlineColor
      }
      if (!s.version || s.version < 3) {
        if (config.align === 'center') config.align = 'split'
      }
      // 单行不支持「左右分离」：历史存档或手改 localStorage 可能留下非法组合，读取时就收敛，
      // 避免"只有切换行数时才纠正"导致单行 + split 的错位状态一直存在
      if (config.lines === 1 && config.align === 'split') config.align = 'center'
      return { enabled: !!s.enabled, config }
    }
  } catch {
    /* 损坏则用默认值 */
  }
  return { enabled: false, config: { ...DEFAULT_CONFIG } }
}

// 模块级单例：主窗口内各处（播放条开关 / 设置页）共享同一状态
const saved = loadState()
const enabled = ref(saved.enabled)
const config = ref<DeskLyricsConfig>(saved.config)

/** 歌词窗口挂载完成后会广播 lyrics:ready，主窗口立即推送一次当前行与配置 */
function push(d: { lines: [string, string]; translations: [string, string]; active: 0 | 1 }) {
  if (!enabled.value) return
  const player = usePlayerStore()
  // font：全局字体随事件同步给浮窗（与设置页修改即时联动）
  // words/anchor：逐字时间轴 + 卡拉OK时钟锚点，浮窗按锚点本地插值自绘逐字渐变（不逐帧通信）
  // translations：各行译文（showTranslation=false 时浮窗忽略）
  // lineTime：当前行时间区间，行级歌词按播放进度滚动；seq：换句计数，浮窗据此归零滚动位移
  void emit('lyrics:sync', {
    lines: d.lines,
    active: d.active,
    translations: d.translations,
    config: config.value,
    playing: player.playing,
    font: getAppFont(),
    words: currentDeskWords(player),
    anchor: lyricAnchor(),
    lineTime: currentLineTime(player),
    seq: syncSeq,
  }).catch(() => {})
}

/**
 * 换句计数：歌词行/逐字行变化时 +1 并随事件推给浮窗。浮窗据此区分「换句」
 * （滚动位移归零重新跟随）与暂停/倍速/seek 等原句重推（滚动位置保持连续）。
 */
let syncSeq = 0

/** 当前行时间区间（歌词轴毫秒，与 anchor.posMs 同基准）：行级歌词随播放进度滚动；
 * 行尾时间缺省用下一行起点，末行兜底 +5s；null = 无同步时间轴（纯文本歌词不滚） */
function currentLineTime(player: ReturnType<typeof usePlayerStore>): { start: number; end: number } | null {
  const lines = player.lyricsLines
  if (!lines?.length) return null
  const i = Math.max(0, player.activeLyricIndex)
  const line = lines[i]
  if (!line) return null
  const end = line.end ?? lines[i + 1]?.time ?? line.time + 5
  return { start: line.time * 1000, end: Math.max(line.time + 0.5, end) * 1000 }
}

/**
 * 当前行逐字时间轴（QRC）：与行下标一一对应（Rust 侧折叠后行数组与逐字数组等长）。
 * null = 行级歌词，浮窗整行纯文本渲染；单词数 ≤1 的行同样按整行处理。
 */
function currentDeskWords(player: ReturnType<typeof usePlayerStore>): QrcWord[] | null {
  const wl = player.lyricsWordLines
  if (!wl?.length || !player.lyricsLines?.length) return null
  const line = wl[Math.max(0, player.activeLyricIndex)]
  return line && line.words.length > 1 ? line.words : null
}

/** 卡拉OK时钟锚点：推送时刻的歌词轴位置（毫秒，含偏移）、播放速率与运行状态；
 * 浮窗按 posMs + (now - at) × rate 插值，running=false（暂停/缓冲）时冻结在 posMs */
function lyricAnchor() {
  const player = usePlayerStore()
  return {
    posMs: (player.audio.currentTime - player.lyricOffset) * 1000,
    rate: player.rate,
    running: player.playing && !player.buffering,
    at: Date.now(),
  }
}

/**
 * 桌面歌词（主窗口侧）：管理开关与配置，向歌词浮窗同步当前歌词行。
 * 在主窗口 App.vue 调用一次完成初始化；播放条 / 设置页调用读取共享状态。
 */
export function useDesktopLyrics() {
  const player = usePlayerStore()

  /**
   * 双行交替滚动：播放行在第一行/第二行之间交替（播完一句换到另一行），
   * 另一行显示下一句歌词。按行号奇偶决定播放行所在位置：
   * - 偶数行播放：[当前行(播放), 下一行]
   * - 奇数行播放：[下一行, 当前行(播放)]
   * 无同步歌词时降级为纯文本前两行（无交替）。
   */
  const deskLines = computed<{ lines: [string, string]; translations: [string, string]; active: 0 | 1 }>(() => {
    if (player.lyricsLines && player.lyricsLines.length) {
      const i = Math.max(0, player.activeLyricIndex)
      const cur = player.lyricsLines[i]?.text ?? ''
      const next = player.lyricsLines[i + 1]?.text ?? ''
      // 译文与文本同源（foldQrcSubLines/parseLrc 折叠时写入 translation，与副行显示开关无关）
      const curTr = player.lyricsLines[i]?.translation ?? ''
      const nextTr = player.lyricsLines[i + 1]?.translation ?? ''
      return i % 2 === 0
        ? { lines: [cur, next], translations: [curTr, nextTr], active: 0 }
        : { lines: [next, cur], translations: [nextTr, curTr], active: 1 }
    }
    if (player.lyricsPlain && player.lyricsPlain.length) {
      return {
        lines: [player.lyricsPlain[0] ?? '', player.lyricsPlain[1] ?? ''],
        translations: ['', ''],
        active: 0,
      }
    }
    return { lines: [EMPTY_LYRIC, ''], translations: ['', ''], active: 0 }
  })

  /**
   * 当前行逐字时间轴（QRC）：与 deskLines 的行下标一一对应。单独暴露成 computed
   * 是为了覆盖「相邻两行文本完全相同」的场景——行文本不变时 deskLines 不触发，
   * 逐字数据仍需重推，否则浮窗拿旧词继续走字。
   */
  const deskWords = computed(() => currentDeskWords(player))

  function persist() {
    try {
      localStorage.setItem(LS_KEY, JSON.stringify({ enabled: enabled.value, config: config.value, version: CONFIG_VERSION }))
    } catch {
      /* ignore */
    }
  }

  /** 开关桌面歌词浮窗，返回最终状态（Rust 侧确认） */
  async function toggle(): Promise<boolean> {
    const next = !enabled.value
    // 开启时先乐观置位：新歌词窗加载很快，可能在 IPC 返回前就挂载并发来
    // lyrics:ready——若此时 enabled 仍为 false，push() 会被守卫吞掉，浮窗要等下一句
    // 歌词变化才显示内容（表现为点开后空白/占位好几秒）
    if (next) enabled.value = true
    try {
      const ok = await api.desktopLyricsSet(next)
      enabled.value = ok === true
      // 仅开启失败才提示（关闭成功时后端返回 false，属正常结果）
      if (next && !ok) toast(t('toast.desktopLyricsOpenFailed'), 'error')
      // 兜底：万一 ready 事件早于上方置位已经错过，成功开启后再主动推一次
      if (enabled.value) push(deskLines.value)
    } catch (e) {
      toast(t('toast.desktopLyricsFailed', { error: errorText(e) }), 'error')
      enabled.value = false
    }
    persist()
    return enabled.value
  }

  if (!started) {
    started = true
    // 歌词行 / 逐字行变化：换句计数 +1 并推送到浮窗（每句切行一次，不写磁盘）
    watch([deskLines, deskWords], () => {
      syncSeq++
      push(deskLines.value)
    })
    // 配置变化：持久化 + 推送（低频，仅用户改设置时）
    watch(
      config,
      () => {
        persist()
        push(deskLines.value)
      },
      { deep: true },
    )
    // 播放状态变化：同步浮窗控制条的播放/暂停图标
    watch(
      () => player.playing,
      () => push(deskLines.value),
    )
    // 倍速变化：卡拉OK流逝速度随之变化，重推锚点
    watch(
      () => player.rate,
      () => push(deskLines.value),
    )
    // 拖动进度（seeked）与缓冲停顿（waiting）：位置发生跳变/冻结，重推锚点。
    // 常规播放不逐帧同步——浮窗按锚点 + 本地时钟插值即可平滑走字
    const onAudioJump = () => push(deskLines.value)
    player.audio.addEventListener('seeked', onAudioJump)
    player.audio.addEventListener('waiting', onAudioJump)
    player.audio.addEventListener('ratechange', onAudioJump)
    // 歌词浮窗就绪后立即补推一次（覆盖窗口刚创建/无新歌词行变化的场景）
    void listen('lyrics:ready', () => push(deskLines.value))
    // 全局字体变更（设置页）：立即同步给歌词浮窗
    void listen<string>('font:changed', () => push(deskLines.value))
    // 歌词浮窗控制条指令：转发给播放器（校准与播放页 [ ] / 还原语义一致）
    void listen<DeskControl>('lyrics:control', (e) => {
      switch (e.payload) {
        case 'prev':
          player.prev()
          break
        case 'toggle':
          player.toggle()
          break
        case 'next':
          player.next()
          break
        case 'close':
          api
            .desktopLyricsSet(false)
            .then(() => {
              enabled.value = false
              persist()
            })
            .catch(() => {})
          break
        case 'calib-back': // 歌词后退 0.5s（延后显示）
          player.setLyricOffset(0.5)
          break
        case 'calib-forward': // 歌词前进 0.5s（提前显示）
          player.setLyricOffset(-0.5)
          break
        case 'calib-reset': // 还原为默认时间轴
          player.setLyricOffset(-player.lyricOffset)
          break
        case 'toggle-translation': // 译文副行开关：config deep watch 自动持久化并回推浮窗
          config.value.showTranslation = !config.value.showTranslation
          break
      }
    })
    // 恢复上次开启状态
    if (enabled.value) {
      api
        .desktopLyricsSet(true)
        .then((ok) => {
          enabled.value = ok === true
          persist()
        })
        .catch(() => {
          enabled.value = false
          persist()
        })
    }
  }

  return { enabled, config, toggle }
}

let started = false

/** 歌词浮窗控制条 → 主窗口的指令 */
export type DeskControl =
  | 'prev'
  | 'toggle'
  | 'next'
  | 'close'
  | 'calib-back'
  | 'calib-forward'
  | 'calib-reset'
  | 'toggle-translation'