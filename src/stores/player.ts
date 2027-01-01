import { computed, markRaw, ref, watch } from 'vue'
import { defineStore } from 'pinia'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type { OnlineTrack, QrcLine, Track } from '@/types'
import { isOnlineTrack } from '@/types'
import { bumpCoverVersion, trackStreamUrl } from '@/api/scheme'
import { api } from '@/api/commands'
import { useLibraryStore } from '@/stores/library'
import { useOnlineSourcesStore } from '@/stores/onlineSources'
import { toast } from '@/composables/useToast'
import { t as tr } from '@/i18n/translate'
import {
  activeLineIndex,
  composeExternalLrc,
  foldQrcSubLines,
  parseLrc,
  parseWordLrc,
  plainLines,
  wordLrcToLineLrc,
  type LrcLine,
  type LyricBundleText,
} from '@/utils/lrc'
import { looksBinaryish, looksLikeHexQrc, qrcToLrcLines } from '@/utils/qrc'
import { insertNextAfter } from '@/utils/queue'
import { selectRestoredLocalQueue } from '@/utils/queueRestore'
import { fetchPreferredOnlineLyric } from '@/utils/onlineLyricChain'
import { applyPowerGuard } from '@/composables/usePowerGuard'
import { consumeSleepStop } from '@/composables/useSleepTimer'
import {
  setNormalizeGain,
  normEnabled,
  setOutputVolume,
  hasAudioGraph,
  resumeAudioContext,
  getAnalyser,
} from '@/composables/useAudioGraph'
import { analyzeTrackLoudness } from '@/composables/useLoudness'
import { errorText } from '@/i18n/error'

export type PlayMode = 'order' | 'loop' | 'one' | 'shuffle'

/** 播放模式白名单：存档被外部改坏时回退到 order，避免 UI 图标与实际行为对不上 */
const PLAY_MODES: PlayMode[] = ['order', 'loop', 'one', 'shuffle']
function normalizeMode(v: unknown): PlayMode {
  return PLAY_MODES.includes(v as PlayMode) ? (v as PlayMode) : 'order'
}

/** 音量默认值：50%（仅首次启动/存档损坏时生效，已存档用户保持自己调过的音量） */
const DEFAULT_VOLUME = 0.5

/** 音量归一化：存档损坏（NaN/越界）时回退默认值，避免 audio.volume = NaN 抛 TypeError */
function normalizeVolume(v: unknown): number {
  const n = Number(v)
  if (!Number.isFinite(n)) return DEFAULT_VOLUME
  return Math.min(1, Math.max(0, n))
}

const LS = {
  volume: 'lm.volume',
  mode: 'lm.mode',
  muted: 'lm.muted',
  rate: 'lm.rate',
  lastTrack: 'lm.lastTrack',
  lastPos: 'lm.lastPos',
  queue: 'lm.queue',
}

/** 可选播放倍速（PlayerBar 点击循环切换） */
export const PLAYBACK_RATES = [0.5, 0.75, 1, 1.25, 1.5, 2]

/** 校验倍速值：不在可选列表内则回退到 1x */
function normalizeRate(v: number): number {
  return PLAYBACK_RATES.includes(v) ? v : 1
}

/** 队列快照：任何队列/索引变化时自动保存 */
function saveQueueSnapshot(queue: Track[], index: number) {
  try {
    localStorage.setItem('lm.queue', JSON.stringify({ ids: queue.map((t) => t.id), index }))
  } catch {
    /* ignore */
  }
}

export const usePlayerStore = defineStore('player', () => {
  // 单例 audio 元素（非响应式）
  const audio = markRaw(new Audio())
  audio.preload = 'auto'
  // 频谱用 captureStream 复制音频流，需要 CORS 干净的媒体源（流协议响应带 ACAO:*）
  audio.crossOrigin = 'anonymous'

  // ---------- 状态 ----------
  const queue = ref<Track[]>([])
  const index = ref(-1)
  const playing = ref(false)
  /** 启动恢复队列快照中（restore 异步加载曲目期间）：此时 current 落位不算切歌 */
  const restoring = ref(false)
  const buffering = ref(false)
  const position = ref(0)
  const duration = ref(0)
  const mode = ref<PlayMode>(normalizeMode(localStorage.getItem(LS.mode)))
  const volume = ref(normalizeVolume(localStorage.getItem(LS.volume) ?? DEFAULT_VOLUME))
  const muted = ref(localStorage.getItem(LS.muted) === '1')
  /** 播放倍速：持久化；换歌加载新 src 时由 defaultPlaybackRate 延续 */
  const rate = ref(normalizeRate(Number(localStorage.getItem(LS.rate) ?? 1)))

  // ---------- 歌词 ----------
  const lyricsLines = ref<LrcLine[] | null>(null)
  const lyricsPlain = ref<string[] | null>(null)
  /** QRC 逐字歌词（Rust 侧解密+解析，毫秒时间轴）；非逐字歌词为 null */
  const lyricsWordLines = ref<QrcLine[] | null>(null)
  /** 歌词是加密/二进制内容，无法解析显示 */
  const lyricsUnsupported = ref(false)
  const lyricsLoading = ref(false)
  /** 歌词偏移（秒）：>0 歌词延后显示，<0 提前。按曲目持久化，用于校准 LRC 时间轴与音频不同步 */
  const lyricOffset = ref(0)
  /**
   * 双语歌词两条副行的显示开关：**默认都关闭**（键不存在即关，只有显式存 '1' 才算开），
   * 按曲目记忆，切歌时随曲目重读。界面只在当前歌词确实带该副行时显示对应按钮
   * （见 hasLyricTransliteration / hasLyricTranslation），点开后才在原文上下显示。
   * - lyricTransliteration：音译 / 罗马字（显示在原文上方）
   * - lyricTranslation：译文（显示在原文下方）
   */
  const lyricTransliteration = ref(false)
  const lyricTranslation = ref(false)
  /** 当前歌词是否带音译 / 译文：决定播放页歌词区那两颗开关图标显不显示（没有的整颗隐藏） */
  const hasLyricTransliteration = computed(() => !!lyricsLines.value?.some((l) => !!l.transliteration))
  const hasLyricTranslation = computed(() => !!lyricsLines.value?.some((l) => !!l.translation))
  const activeLyricIndex = computed(() =>
    lyricsLines.value ? activeLineIndex(lyricsLines.value, position.value - lyricOffset.value) : -1,
  )

  /** 歌词请求序号：连续切歌时旧请求的慢回包直接丢弃，防止 A 的歌词写到 B 身上 */
  let lyricsSeq = 0
  /** 在线曲目歌词请求序号（重搜确认替换时作废旧的后台加载） */
  let onlineLyricSeq = 0
  /** 本会话内用户手动替换的在线歌词（在线曲目不入库，切歌回来仍保留选择） */
  const onlineLyricOverrides = new Map<number, LyricBundleText>()
  /** 歌词文本 → 解析应用（QRC 逐字 / 字级 LRC / 行级 LRC / 纯文本）；isStale 防旧回包写脏。
   *  库曲目（getLyrics → parseQrc）与在线曲目（脚本 lyric）共用这一条解析管线 */
  /** 子歌词（翻译/音译）行与主歌词行的起点匹配容差：酷狗 KRC 转换是同毫秒精确对齐，
   *  网易云 tlyric/romalrc 与 lrc 的时间戳有独立漂移（几十到几百毫秒），取「最近邻」时放宽 */
  const SUB_MATCH_TOLERANCE_MS = 1500

  /** 子歌词文本 → 起点时间(ms) → 文本 映射。逐字格式（酷狗 KRC 罗马音）优先按多标签
   *  逐字解析，普通行级 LRC（翻译 / 网易云罗马音）退 parseLrc；空文本行跳过 */
  function buildSubTimeMap(text?: string | null): Map<number, string> {
    const map = new Map<number, string>()
    if (!text) return map
    const words = parseWordLrc(text)
    if (words) {
      for (const l of words) {
        const t = l.text.trim()
        if (t && !map.has(l.startTime)) map.set(l.startTime, t)
      }
      return map
    }
    const { lines, synced } = parseLrc(text)
    if (synced) {
      for (const l of lines) {
        const t = l.text.trim()
        if (t) map.set(Math.round(l.time * 1000), t)
      }
    }
    return map
  }

  /** 按行起点时间把子歌词挂到主歌词行上（最近邻 ± 容差，单调推进）。
   *  子歌词是独立解析的（不混进主文本），已挂过的行不覆盖 */
  function attachSubsToLines(
    lines: { startTime?: number; time?: number; translation?: string; transliteration?: string }[],
    get: Map<number, string>,
    key: 'translation' | 'transliteration',
  ) {
    if (!get.size || !lines.length) return
    const entries = [...get.entries()].sort((a, b) => a[0] - b[0])
    let cursor = 0
    for (const [t, text] of entries) {
      while (cursor < lines.length && (lines[cursor].startTime ?? (lines[cursor].time ?? 0) * 1000) < t - SUB_MATCH_TOLERANCE_MS) {
        cursor++
      }
      let best = -1
      let bestDt = Number.POSITIVE_INFINITY
      for (let i = cursor; i < lines.length; i++) {
        const st = lines[i].startTime ?? (lines[i].time ?? 0) * 1000
        if (st > t + SUB_MATCH_TOLERANCE_MS) break
        const dt = Math.abs(st - t)
        if (dt < bestDt) {
          bestDt = dt
          best = i
        }
      }
      if (best >= 0 && !lines[best][key]) lines[best][key] = text
    }
  }

  async function applyLyricRaw(
    raw: string,
    isStale: () => boolean,
    subs?: { trans?: string | null; roma?: string | null },
  ) {
    // 子歌词（在线歌词的翻译 / 罗马音）：与主歌词独立解析，解析主文本后按起点时间合并
    const transMap = buildSubTimeMap(subs?.trans)
    const romaMap = buildSubTimeMap(subs?.roma)
    const hasSubs = transMap.size > 0 || romaMap.size > 0
    // QRC 逐字歌词优先（Rust 侧解密+解析，兼容新旧加密/明文/XML/行式）：
    // 行级时间轴复用现有滚动/跳转链路（偏移由 activeLyricIndex 统一处理），单词级另存供逐字高亮
    const qrc = await api.parseQrc(raw).catch(() => null)
    if (isStale()) return
    if (qrc && qrc.length) {
      // 双语/音译歌词：同起点的副行并进上一行（与 parseWordLrc 同口径，两条链路行数口径一致）
      const folded = foldQrcSubLines(qrc)
      if (hasSubs) {
        attachSubsToLines(folded, romaMap, 'transliteration')
        attachSubsToLines(folded, transMap, 'translation')
      }
      lyricsWordLines.value = folded
      lyricsLines.value = qrcToLrcLines(folded)
      return
    }
    // 字级歌词（A2 `<mm:ss.xx>` 写法 与 多标签逐字 `[00:00.000]身[00:00.582]骑` 两种结构）：
    // 产出与 QRC 同构的逐字数据，复用同一套渲染链路；
    // 须放在 parseLrc 之前，否则字级时间标签会被当普通文本显示
    const wordLrc = parseWordLrc(raw)
    if (isStale()) return
    if (wordLrc && wordLrc.length) {
      if (hasSubs) {
        attachSubsToLines(wordLrc, romaMap, 'transliteration')
        attachSubsToLines(wordLrc, transMap, 'translation')
      }
      lyricsWordLines.value = wordLrc
      lyricsLines.value = qrcToLrcLines(wordLrc)
      return
    }
    const { lines, synced } = parseLrc(raw)
    if (synced) {
      if (hasSubs) {
        attachSubsToLines(lines, romaMap, 'transliteration')
        attachSubsToLines(lines, transMap, 'translation')
      }
      lyricsLines.value = lines
      return
    }
    // 加密/二进制内容（如未知方案的加密 QRC）：明确提示，不展示乱码
    if (looksLikeHexQrc(raw) || looksBinaryish(raw)) {
      lyricsUnsupported.value = true
      return
    }
    lyricsPlain.value = plainLines(raw)
  }

  async function loadLyrics(t: Track) {
    const my = ++lyricsSeq
    const trackId = t.id
    lyricsLines.value = null
    lyricsPlain.value = null
    lyricsWordLines.value = null
    lyricsUnsupported.value = false
    lyricOffset.value = readLrcOffset(trackId)
    lyricTransliteration.value = readLyricTransliteration(trackId)
    lyricTranslation.value = readLyricTrans(trackId)
    lyricsLoading.value = true
    try {
      // 不以 hasLyrics 标志为前置条件：旧库的标志可能过期（快速导入/旧版本扫描）
      const raw = await api.getLyrics(trackId)
      // 切歌后旧回包直接丢弃（歌词与偏移都是按曲目记的，不能落到新歌上）
      if (my !== lyricsSeq || current.value?.id !== trackId) return
      if (!raw) return
      await applyLyricRaw(raw, () => my !== lyricsSeq || current.value?.id !== trackId)
    } catch {
      /* 歌词获取失败静默忽略 */
    } finally {
      // 只有最新请求能关 loading：旧请求的 finally 不能灭掉新歌的加载态
      if (my === lyricsSeq) lyricsLoading.value = false
    }
  }

  /** 当前曲目歌词按最新设置重新加载（歌词来源优先级等设置变更后调用） */
  function reloadLyrics() {
    const t = current.value
    if (!t) return
    if (isOnlineTrack(t)) {
      lyricsLines.value = null
      lyricsPlain.value = null
      lyricsWordLines.value = null
      lyricsUnsupported.value = false
      void loadOnlineLyrics(t, ++onlineLyricSeq)
      return
    }
    void loadLyrics(t)
  }

  function hasDisplayableLyrics(): boolean {
    return !!(
      lyricsLines.value?.length ||
      lyricsWordLines.value?.length ||
      lyricsPlain.value?.length ||
      lyricsUnsupported.value
    )
  }

  /** 应用用户在重搜歌词弹窗中预览并确认替换的歌词：
   *  - 在线曲目：直接应用（渲染状态 + 本会话覆盖缓存，避免重播同曲时被默认歌词覆盖）；
   *  - 本地/WebDAV 曲目：把选定歌词合成副行后写入后端覆盖表，再按现有歌词链路重读；
   *    `writeFile=true` 时额外把主歌词降为行级 LRC 写入本地音频文件内嵌歌词标签。
   *  只有用户确认选择后才调用，不再一进来就替换当前歌词 */
  async function applyLyricChoice(
    bundle: LyricBundleText,
    opts?: { writeFile?: boolean },
  ): Promise<boolean> {
    const t = current.value
    const lyric = bundle.lyric?.trim()
    if (!t || !lyric) return false
    if (isOnlineTrack(t)) {
      ++onlineLyricSeq
      lyricsLoading.value = false
      lyricsLines.value = null
      lyricsPlain.value = null
      lyricsWordLines.value = null
      lyricsUnsupported.value = false
      const chosen: LyricBundleText = {
        lyric: bundle.lyric ?? null,
        trans: bundle.trans ?? null,
        roma: bundle.roma ?? null,
      }
      onlineLyricOverrides.set(t.id, chosen)
      const trackId = t.id
      await applyLyricRaw(lyric, () => current.value?.id !== trackId, {
        trans: chosen.trans,
        roma: chosen.roma,
      })
      return current.value?.id === trackId && hasDisplayableLyrics()
    }
    const raw = composeExternalLrc(lyric, { trans: bundle.trans, roma: bundle.roma })
    const writeFile = opts?.writeFile ?? false
    await api.saveLyricOverride(
      t.id,
      raw,
      writeFile,
      writeFile ? wordLrcToLineLrc(lyric) : null,
    )
    // 保存期间已切歌：不要在此时 loadLyrics(t)（会清空并占用新曲目的歌词状态）
    if (current.value?.id !== t.id) return false
    await loadLyrics(t)
    return current.value?.id === t.id && hasDisplayableLyrics()
  }

  /** 读取某曲目的持久化歌词偏移 */
  function readLrcOffset(trackId: number): number {
    const v = Number(localStorage.getItem(`lm.lrcOffset.${trackId}`) ?? 0)
    return Number.isFinite(v) ? v : 0
  }

  /** 调整歌词偏移（delta 秒，UI 步进 ±0.5s），clamp 到 ±10s 并按曲目持久化；每次生效后 toast 反馈累计量 */
  function setLyricOffset(delta: number) {
    const t = current.value
    if (!t) return
    const prev = lyricOffset.value
    const v = Math.round(Math.min(10, Math.max(-10, prev + delta)) * 10) / 10
    if (v === prev) return // 无变化（如已还原后再点还原）不反馈
    lyricOffset.value = v
    try {
      localStorage.setItem(`lm.lrcOffset.${t.id}`, String(v))
    } catch {
      /* ignore */
    }
    // 固定 key：连续校准时提示原地更新，不叠加多个提示框
    toast(
      v === 0
        ? tr('toast.lyricOffsetReset')
        : tr(v > 0 ? 'toast.lyricOffsetDelay' : 'toast.lyricOffsetAdvance', {
            value: Math.abs(v).toFixed(1),
          }),
      'info',
      'lyric-offset',
    )
  }

  /** 读取某曲目的音译（罗马字）开关（**默认关闭**：键不存在即关，只有显式存 '1' 才算开） */
  function readLyricTransliteration(trackId: number): boolean {
    return localStorage.getItem(`lm.lrcTranslit.${trackId}`) === '1'
  }

  /** 读取某曲目的译文开关（同上口径，默认关闭） */
  function readLyricTrans(trackId: number): boolean {
    return localStorage.getItem(`lm.lrcTrans.${trackId}`) === '1'
  }

  /** 写回某曲目的副行开关（音译 / 译文）；写失败不抛错，本次会话内的显隐照样生效 */
  function writeLyricSubFlag(key: string, trackId: number, on: boolean) {
    try {
      localStorage.setItem(`${key}.${trackId}`, on ? '1' : '0')
    } catch {
      /* ignore */
    }
  }

  /** 切换音译（罗马字）显示：按曲目持久化，纯前端显隐，不需要重载歌词 */
  function toggleLyricTransliteration() {
    const t = current.value
    if (!t) return
    lyricTransliteration.value = !lyricTransliteration.value
    writeLyricSubFlag('lm.lrcTranslit', t.id, lyricTransliteration.value)
  }

  /** 切换译文显示：同上口径 */
  function toggleLyricTranslation() {
    const t = current.value
    if (!t) return
    lyricTranslation.value = !lyricTranslation.value
    writeLyricSubFlag('lm.lrcTrans', t.id, lyricTranslation.value)
  }

  const current = computed<Track | null>(() => queue.value[index.value] ?? null)

  // ---------- audio 事件收口 ----------
  // 实际输出的时间线音量（未乘静音）：无 WebAudio 图时写 audio.volume/audio.muted；
  // WebKit 在 createMediaElementSource 后会忽略元素音量（WebKit bug 233204），
  // 图存在时改由共享图的 inputGain 承担（见 useAudioGraph::setOutputVolume）
  let timelineVolume = volume.value
  function applyOutput() {
    const v = Math.min(1, Math.max(0, Number.isFinite(timelineVolume) ? timelineVolume : 0))
    // 无图时只记录待应用值；建图瞬间由 ensureGraph 落到 inputGain
    setOutputVolume(muted.value ? 0 : v)
    if (hasAudioGraph()) {
      audio.volume = 1
      audio.muted = false
    } else {
      audio.volume = v
      audio.muted = muted.value
    }
  }
  applyOutput()
  // 倍速：换源加载新 src 时 playbackRate 会重置，defaultPlaybackRate 保证新歌延续倍速
  audio.playbackRate = rate.value
  audio.defaultPlaybackRate = rate.value

  // 连续播放失败计数：连续失败达到上限就停止跳歌（见 error 监听器），成功播放即归零。
  // 上限固定而非「整轮队列长度」：远端限流（如 OpenList 的 WebDAV 登录锁定）期间，
  // 顺着队列一路跳会持续发请求，反而把封锁窗口不断续期，越跳越恢复不了。
  const MAX_AUTO_SKIP = 5
  let errorStreak = 0
  // 失败自动跳歌的延时器：用户在窗口期内手动选歌要作废它，否则会覆盖用户的选择
  let autoSkipTimer: ReturnType<typeof setTimeout> | null = null
  // requestPlay 的 canplay 重试监听：换源/暂停时摘除，避免残留的 once 监听
  // 在用户已经暂停后把播放悄悄拉起来
  let pendingCanplayRetry: (() => void) | null = null
  function cancelAutoSkip() {
    if (autoSkipTimer !== null) {
      clearTimeout(autoSkipTimer)
      autoSkipTimer = null
    }
  }
  function cancelCanplayRetry() {
    if (pendingCanplayRetry) {
      audio.removeEventListener('canplay', pendingCanplayRetry)
      pendingCanplayRetry = null
    }
  }

  // ---------- 听歌统计：实际收听心跳 ----------
  // 只计「真实在听」的秒数：暂停/缓冲不派发 timeupdate 天然不计，快进跳过的段落不在
  // 推进时刻内也不计。累计满 30s 落一条流水（play_history），暂停/切歌时把不足 30s 的
  // 尾巴结算掉——一次连续收听可能对应多条流水，统计口径是 SUM(seconds)，行数无意义。
  const LISTEN_FLUSH_THRESHOLD = 30
  let listenTrackId = 0 // 当前累计所属曲目 id（0 = 无）
  let listenSeconds = 0 // 未结算的累计收听秒数（浮点累加，结算时取整）
  let lastListenTick = 0 // 上次心跳时刻（performance.now()）
  let playStartTick = 0 // 播放启动延迟统计起点（performance.now()；0 = 无待结算）
  /** 结算并上报未落库的收听片段；force=false 时不足阈值就不写（防碎片行） */
  function flushListen(force = false) {
    if (!listenTrackId) return
    const secs = Math.round(listenSeconds)
    if (secs < (force ? 1 : LISTEN_FLUSH_THRESHOLD)) return
    api.reportListen(listenTrackId, secs, mode.value).catch(() => {})
    listenSeconds = 0
  }

  // ---------- 淡入淡出 ----------
  // 开关存 localStorage lm.fade（**默认开启**：只有显式存 '0' 才算关闭，键不存在时按开启）。
  // 淡入：每曲开头 800ms 从 0 升至目标音量；淡出：暂停/切歌前 600ms 平滑降至 0，避免突兀截断。
  const FADE_IN_MS = 800
  const FADE_OUT_MS = 600
  function fadeEnabled(): boolean {
    return localStorage.getItem('lm.fade') !== '0'
  }
  let fadeRaf = 0
  let fadeSeq = 0
  /** 当前动画方向；null = 无淡入淡出进行 */
  let fadeDir: 'in' | 'out' | null = null
  /** 淡出用途（仅 fadeDir==='out' 时有意义）：'pause'=暂停/播完即停——toggle
   * 连点第二下可取消挂起的暂停续播；'switch'=换歌——toggle 视作暂停请求 */
  let fadeOutKind: 'pause' | 'switch' | null = null
  /** 淡入淡出期间禁止 watch(volume) 直接接管输出音量（避免与逐帧渐变打架） */
  let suppressVolSync = false
  /** 本曲是否已处理过播放结束（ended 事件与 timeupdate 兜底检测共用，防重复触发） */
  let endHandled = false
  function cancelFade() {
    if (fadeRaf) clearInterval(fadeRaf)
    fadeRaf = 0
    fadeSeq++
    suppressVolSync = false
    fadeDir = null
    fadeOutKind = null
  }
  /** 平滑淡入：从当前音量升到用户设定音量 */
  function fadeIn() {
    cancelFade()
    // 后台窗口（document.hidden）：timer 被强节流（挂机数分钟后每分钟才 tick 一次），
    // 800ms 的淡入会拖到几十秒，期间音量贴 0 ≈ 无声——用户会以为「播放没反应」。
    // 后台听不见过渡，直接到位（前台行为不变）。
    if (!fadeEnabled() || document.hidden) {
      timelineVolume = volume.value
      applyOutput()
      return
    }
    const seq = ++fadeSeq
    fadeDir = 'in'
    const from = timelineVolume
    const start = performance.now()
    suppressVolSync = true
    // 用定时器而非 rAF 驱动：窗口被遮挡/最小化时 rAF 停摆，音量会永远卡在起点（无声播放）
    const step = () => {
      if (fadeSeq !== seq) return
      const t = Math.min(1, (performance.now() - start) / FADE_IN_MS)
      // 目标读实时 volume.value：淡入期间用户拖音量条，渐变朝最新目标收拢
      // （旧实现用开始时快照的 to，用户中途调的音量要等淡入结束才回弹到新值）
      timelineVolume = from + (volume.value - from) * t
      applyOutput()
      if (t < 1) return
      clearInterval(fadeRaf)
      fadeRaf = 0
      suppressVolSync = false
      timelineVolume = volume.value // 结束校正：若过程中用户调了音量则落在最新值
      applyOutput()
    }
    step()
    fadeRaf = setInterval(step, 16)
  }
  /** 平滑淡出：降到 0 后执行回调。kind：'pause'=暂停/播完即停（toggle 连点第二下
   * 可取消挂起的暂停续播）；'switch'=换歌（toggle 期间按下视作暂停请求） */
  function fadeOut(cb?: () => void, kind: 'pause' | 'switch' = 'pause') {
    // 后台窗口直达（原因同 fadeIn）：睡眠定时器挂机触发时尤其重要，
    // 别让 600ms 的动画在强节流下把暂停拖到几十秒之后
    if (!fadeEnabled() || audio.paused || document.hidden) {
      cancelFade() // 有残留动画（如后台窗口里打断淡入）一并停掉，别让旧帧继续接管音量
      timelineVolume = 0
      applyOutput()
      cb?.()
      return
    }
    cancelFade()
    const seq = ++fadeSeq
    fadeDir = 'out'
    fadeOutKind = kind
    const from = timelineVolume
    const start = performance.now()
    suppressVolSync = true
    const step = () => {
      if (fadeSeq !== seq) return
      const t = Math.min(1, (performance.now() - start) / FADE_OUT_MS)
      timelineVolume = from * (1 - t)
      applyOutput()
      if (t < 1) return
      clearInterval(fadeRaf)
      fadeRaf = 0
      suppressVolSync = false
      fadeDir = null
      fadeOutKind = null
      timelineVolume = 0
      applyOutput()
      cb?.()
    }
    step()
    fadeRaf = setInterval(step, 16)
  }
  /** 设置淡入淡出开关（设置页调用）；关闭时立即恢复当前音量 */
  function setFadeEnabled(v: boolean) {
    localStorage.setItem('lm.fade', v ? '1' : '0')
    if (!v) {
      cancelFade()
      timelineVolume = volume.value
      applyOutput()
    }
  }

  // lastPos 落盘节流：timeupdate 约 4Hz，localStorage 是同步 IO，逐次写会在慢盘上
  // 造成主线程毛刺。2s 一次足够（恢复进度误差 ≤2s，且暂停/换曲时都有强制落盘点）
  let lastPosSavedAt = 0
  // ---- 输出链自愈与诊断（见下方 timeupdate 内使用）----
  /** 数字静默起始时刻（0 = 当前有信号） */
  let silentSince = 0
  /** 上次静默诊断落日志的时刻（同一轮故障 30s 内不重复记） */
  let silenceDiagAt = 0
  audio.addEventListener('timeupdate', () => {
    position.value = audio.currentTime
    const now = performance.now()
    if (audio.currentTime > 0 && now - lastPosSavedAt >= 2000) {
      lastPosSavedAt = now
      localStorage.setItem(LS.lastPos, String(audio.currentTime))
    }
    // 输出链自愈：图接管后真实音量在 inputGain（timelineVolume 承载）。若被异常路径
    // 钳在 0，而「playing + 无淡变 + 未静音 + 用户音量 > 0」成立，输出必然无声——
    // 直接恢复到用户音量（正常淡出/暂停路径都会挂起淡变或退出 playing，不会误触发）
    if (playing.value && fadeRaf === 0 && !muted.value && volume.value > 0.001 && timelineVolume <= 0.001) {
      timelineVolume = volume.value
      applyOutput()
      api.frontendLog('warn', '[player] 音量链路自愈：输出增益为 0，已恢复到用户音量').catch(() => {})
    }
    // 数字静默诊断：增益正常（>0.05）但分析器连续 3s 读到全零 PCM = 元素→扬声器链路
    // 断裂（典型：AudioContext 被关闭后元素仍被其 MediaElementSource 绑死，无法重建，
    // 只能重启应用）——先落证，给「播放没声音」这类现场留下唯一可远程排查的证据
    else if (playing.value && fadeRaf === 0 && !muted.value && timelineVolume > 0.05 && hasAudioGraph()) {
      const an = getAnalyser()
      if (an) {
        const buf = new Uint8Array(an.fftSize)
        an.getByteTimeDomainData(buf)
        const alive = buf.some((s) => Math.abs(s - 128) > 1)
        if (!alive) {
          if (silentSince === 0) silentSince = now
          else if (now - silentSince > 3000 && now - silenceDiagAt > 30000) {
            silenceDiagAt = now
            api
              .frontendLog(
                'error',
                `[player] 输出链静默：增益 ${timelineVolume.toFixed(2)} 但分析器连续 3s 无信号（AudioContext 可能已失效，重启应用可恢复）`,
              )
              .catch(() => {})
          }
        } else {
          silentSince = 0
        }
      }
    } else {
      silentSince = 0
    }
    // 收听心跳：timeupdate 仅在播放推进时派发（暂停/缓冲不触发，天然不计）；
    // delta 用墙钟差并钳制 5s，防后台节流/睡眠唤醒后一次补算出巨大时长
    if (listenTrackId && current.value?.id === listenTrackId) {
      const delta = Math.min((performance.now() - lastListenTick) / 1000, 5)
      if (delta > 0) listenSeconds += delta
      flushListen()
    }
    lastListenTick = performance.now()
    // 播完兜底：WKWebView 接 Web Audio（createMediaElementSource）后，曲尾的
    // ended / pause 事件在部分版本可能不派发或明显滞后，只有 timeupdate 会带着
    // audio.ended=true 到一次——不处理就会停在「播放中」、进度停在曲尾不动
    if (audio.ended) handleTrackEnd()
  })
  audio.addEventListener('durationchange', () => {
    if (Number.isFinite(audio.duration)) duration.value = audio.duration
  })
  audio.addEventListener('playing', () => {
    playing.value = true
    endHandled = false // 新曲开始 / 单曲重播：解除结束处理锁
    buffering.value = false
    onlineLoadPending = false
    onlineSrcLoading.value = false
    errorStreak = 0
    // 上下文可能在暂停期间被系统中断（WebKit interrupted 态）：出声瞬间拉起一次，
    // 失败（无手势）也无害——armGesture 会在下次点击再试
    resumeAudioContext()
    // 播放启动延迟：从 requestPlay 到真正出声（每次加载只报一次，恢复播放不报）
    if (playStartTick > 0) {
      const ms = Math.round(performance.now() - playStartTick)
      playStartTick = 0
      if (ms > 0 && ms < 60_000) api.reportPlayLatency(ms).catch(() => {})
    }
    lastListenTick = performance.now() // 恢复播放：心跳基准重置（暂停期间不计秒）
  })
  audio.addEventListener('pause', () => {
    playing.value = false
    // 换在线歌解析前对旧 audio 的 pause 事件可能在新加载开始后才派发：
    // 若正处于新的在线解析/转码期，不能误把新加载的 spinner 关掉。
    if (!onlineLoadPending) onlineSrcLoading.value = false
    flushListen(true) // 暂停即结算本片段（恢复后另起一条流水）
  })
  audio.addEventListener('waiting', () => {
    buffering.value = true
  })
  audio.addEventListener('canplay', () => {
    buffering.value = false
  })
  audio.addEventListener('ended', handleTrackEnd)
  audio.addEventListener('error', () => {
    if (!current.value) return
    // 媒体错误观测：code 1=加载中止 2=网络错误 3=解码错误 4=源不支持；
    // 在线曲目（负 id）播不出时重点看这里——解析成功但流失败/解码失败都在这层
    const srcHost = (() => {
      try {
        return new URL(audio.src).host || audio.src.slice(0, 48)
      } catch {
        return audio.src.slice(0, 48)
      }
    })()
    const mediaErr = audio.error as { code?: number; message?: string } | null
    api
      .frontendLog(
        'error',
        `[player] audio error code=${mediaErr?.code ?? '?'} (${mediaErr?.message ?? ''}) current=${isOnlineTrack(current.value) ? `online/${current.value.platform}/${current.value.songmid}` : `id=${current.value.id}`} srcHost=${srcHost}`,
      )
      .catch(() => {})
    resetPlaybackState()
    if (isOnlineTrack(current.value)) {
      // 在线曲目：播放失败不自动跳下一首（用户明确要求停留原地，手动选歌继续）
      toast(
        tr('online.playFailedReason', {
          title: current.value.title,
          msg: `媒体错误 code=${mediaErr?.code ?? '?'}`,
        }),
        'error',
      )
      return
    }
    toast(tr('toast.playFailed', { title: current.value.title }), 'error')
    // 连续失败保护：连续失败达上限就停下，不再顺着队列一路请求
    // （远端限流期间那样做会把封锁窗口不断续期，越跳越恢复不了）
    errorStreak++
    if (errorStreak < MAX_AUTO_SKIP) {
      autoSkipTimer = setTimeout(() => {
        autoSkipTimer = null
        next(true)
      }, 400)
    } else {
      toast(tr('toast.playFailedTooMany', { count: errorStreak }), 'error')
      errorStreak = 0
    }
  })

  // 窗口关闭/刷新：尽力结算未落库的收听尾巴（丢失上限 = 一个心跳周期 30s）
  window.addEventListener('pagehide', () => flushListen(true))

  // ---------- 控制 ----------
  /**
   * 发起播放:在调用方（用户手势）内立即调用 play()，数据未就绪时浏览器会挂起直到可播。
   * 不能等 loadedmetadata 再播——该事件每次加载只触发一次，若已被消费（如启动恢复进度的
   * seek 场景，readyState 因 seek 未完成停在 HAVE_METADATA），监听永远不会触发，播放死等。
   * play() 拒绝时若非换源打断（AbortError），等 canplay 后重试一次。
   */
  function requestPlay() {
    buffering.value = true
    playStartTick = performance.now() // 播放启动延迟统计起点
    const failPlay = () => {
      buffering.value = false
      onlineLoadPending = false
      onlineSrcLoading.value = false
    }
    const attempt = () => {
      audio.play()?.catch((e: unknown) => {
        if ((e as DOMException | undefined)?.name === 'AbortError') return
        if (audio.readyState >= 2) {
          void audio.play().catch(failPlay)
        } else {
          const retry = () => {
            pendingCanplayRetry = null
            void audio.play().catch(failPlay)
          }
          pendingCanplayRetry = retry
          audio.addEventListener('canplay', retry, { once: true })
        }
      })
    }
    attempt()
  }

  function load(t: Track, autoplay = true) {
    // 在线曲目（音源脚本）：解析直链为异步路径，不接听歌统计/播放上报/曲库歌词
    if (isOnlineTrack(t)) {
      void loadOnline(t, autoplay)
      return
    }
    // 切到本地曲目立即作废任何尚未完成的在线直链解析/转码加载状态
    ++onlineLoadSeq
    onlineLoadPending = false
    onlineSrcLoading.value = false
    const doLoad = () => {
      // 换曲：结算上一首未落库的收听尾巴，并切换心跳归属
      flushListen(true)
      // 作废还在等待的失败自动跳歌（用户手动选歌优先）与 canplay 重试监听
      cancelAutoSkip()
      cancelCanplayRetry()
      listenTrackId = t.id
      listenSeconds = 0
      lastListenTick = performance.now()
      releaseLastOnlineToken()
      audio.src = trackStreamUrl(t.id)
      // 归一化增益必须与换源同一时刻切换（瞬跳）：此刻旧曲已切断、新曲还没出声。
      // 若跟着 current 的 watch 走，会早于换源 600ms 生效——而那 600ms 里旧曲正在淡出，
      // 会顶着新曲的增益出声（从低调音量的歌切到高增益的歌时就是「突然响一声」）
      setNormalizeGain(t.rgTrackGain ?? 0, t.rgTrackPeak ?? null, true)
      position.value = 0
      duration.value = t.duration ?? 0
      // 切换新歌立即进入加载态，直到 canplay/playing 事件清除
      buffering.value = true
      localStorage.setItem(LS.lastPos, '0')
      // 注意：这里不能清 errorStreak——自动跳歌链路也走 doLoad，
      // 清零会让 MAX_AUTO_SKIP 熔断永不触发（成功出声在 playing 事件清、
      // 用户手动选择在 playAt/playList 清）
      void loadLyrics(t)
      if (autoplay) {
        timelineVolume = 0 // 淡入起点
        applyOutput()
        requestPlay()
        api.reportPlay(t.id).catch(() => {})
        fadeIn()
      }
    }
    if (audio.paused) {
      cancelFade()
      doLoad()
    } else {
      // 正在播放：先淡出旧曲再换源（自然衔接）；kind='switch'——这 600ms 里按
      // 暂停键视作暂停请求（取消挂起的换源），而不是「续播旧曲」
      fadeOut(doLoad, 'switch')
    }
  }

  /** 判断当前队列与传入列表是否为同一份（同长度、同顺序） */
  function sameQueueAs(list: Track[]): boolean {
    return queue.value.length === list.length && queue.value.every((t, i) => t.id === list[i].id)
  }

  // ---------- 在线音源播放 ----------
  // 解析序号：快速切歌时旧直链解析回包直接丢弃（在线解析是秒级异步，用户不会等）
  let onlineLoadSeq = 0
  /** 在线加载进行中（解析 + 转码 + 等待出声）：显式驱动播放条的旋转图标，
   *  不依赖 buffering（转码期间媒体引擎拿不到数据，中间事件可能在出声前
   *  把 buffering 关掉——实测转码时旋转图标会提前消失） */
  const onlineSrcLoading = ref(false)
  /** 当前是否正处于在线直链解析/转码加载中（区分旧曲延迟到达的 pause 事件与用户主动取消） */
  let onlineLoadPending = false
  /** 当前在线曲目的代理 token：换源成功后释放上一条，防 Rust 注册表无限增长 */
  let lastOnlineToken: string | null = null

  function releaseLastOnlineToken() {
    if (lastOnlineToken) {
      useOnlineSourcesStore().releaseToken(lastOnlineToken)
      lastOnlineToken = null
    }
  }

  /** 在线曲目歌词：
   *  - kg（KRC）/ tx（QRC）：内置逐字歌词优先（含译文/罗马音，严格优于脚本的行级），拿不到再回脚本；
   *  - 其余平台（kw/wy）：先脚本 lyric 动作，失败再走平台公开接口（行级 LRC）。都拿不到则静默无歌词 */
  async function loadOnlineLyrics(t: OnlineTrack, seq: number) {
    lyricsLoading.value = true
    try {
      const online = useOnlineSourcesStore()
      const stale = () => seq !== onlineLyricSeq || current.value?.id !== t.id
      // 本会话手动替换过歌词：直接用所选内容，避免重播时被默认歌词覆盖
      const chosen = onlineLyricOverrides.get(t.id)
      if (chosen?.lyric) {
        if (stale()) return
        await applyLyricRaw(chosen.lyric, stale, { trans: chosen.trans, roma: chosen.roma })
        return
      }
      // 与下载共用的取词优先级：kg/tx 内置逐字优先，其余先脚本；脚本缺副歌词时平台接口补齐
      const bundle = await fetchPreferredOnlineLyric(
        t.platform,
        {
          builtin: () => api.onlineLyric(t.platform, t.songmid),
          script: () => online.resolveLyric(t.platform, t.musicInfo),
        },
        stale,
      )
      if (stale() || !bundle.lyric) return
      await applyLyricRaw(
        bundle.lyric,
        stale,
        { trans: bundle.trans, roma: bundle.roma },
      )
    } catch {
      /* 脚本/接口都不支持：静默无歌词 */
    } finally {
      if (seq === onlineLyricSeq && current.value?.id === t.id) lyricsLoading.value = false
    }
  }

  /** 应用用户在重搜封面弹窗中预览并确认替换的封面：
   *  - 在线曲目：直接更新曲目封面 URL/token（播放页与播放条即时刷新）；
   *  - 本地/WebDAV：下载所选远端封面写入专辑封面缓存（Rust apply_album_cover），
   *    `writeFile=true` 时同时写入当前本地曲目的内嵌封面标签；
   *    成功后 bump 封面 URL 版本号让各处封面图即时刷新 */
  async function applyCoverChoice(
    albumPic: string | null,
    token?: string | null,
    opts?: { writeFile?: boolean },
  ): Promise<boolean> {
    const t = current.value
    if (!t || !albumPic) return false
    if (isOnlineTrack(t)) {
      let coverToken = token ?? null
      if (!coverToken) {
        coverToken = await useOnlineSourcesStore().coverToken(albumPic).catch(() => null)
      }
      if (!coverToken || current.value?.id !== t.id) return false
      t.albumPic = albumPic
      t.coverToken = coverToken
      return true
    }
    if (t.albumId == null) return false
    const ok = await api.applyAlbumCover(t.albumId, albumPic, t.id, opts?.writeFile ?? false)
    if (ok) bumpCoverVersion(t.albumId)
    return ok
  }

  async function loadOnline(t: OnlineTrack, autoplay = true) {
    // 与库曲目 load 相同的清场，但不接入听歌统计（listenTrackId=0 即不计秒）
    flushListen(true)
    cancelAutoSkip()
    cancelCanplayRetry()
    listenTrackId = 0
    listenSeconds = 0
    playStartTick = performance.now()
    buffering.value = true
    onlineSrcLoading.value = true
    // 解析前先停掉正在播的旧曲：解析是秒级异步，期间旧曲继续出声像「点了没反应」；
    // 解析失败更要停——UI 已切到新曲、旧曲还在响 = 「标题/封面是新歌、放出来的是别的歌」
    cancelFade()
    if (!audio.paused) audio.pause()
    onlineLoadPending = true
    onlineSrcLoading.value = true
    position.value = 0
    duration.value = t.duration ?? 0
    // 在线曲目不落库：歌词按 loadOnlineLyrics 的优先级（kg 内置 KRC 逐字优先，
    // 其余先脚本 lyric 动作再回退平台公开接口）；副歌词开关按曲目 id 读取记忆
    lyricsLines.value = null
    lyricsPlain.value = null
    lyricsWordLines.value = null
    lyricsUnsupported.value = false
    lyricsLoading.value = false
    lyricOffset.value = 0
    lyricTransliteration.value = readLyricTransliteration(t.id)
    lyricTranslation.value = readLyricTrans(t.id)
    localStorage.setItem(LS.lastPos, '0')
    const my = ++onlineLoadSeq
    const stale = () => my !== onlineLoadSeq || current.value?.id !== t.id
    const quality = localStorage.getItem('lm.onlineQuality') ?? 'any'
    const resolveStart = Date.now()
    void loadOnlineLyrics(t, ++onlineLyricSeq)
    try {
      const online = useOnlineSourcesStore()
      const { src, token, quality: resolvedQuality } = await online.trackSrc(t, quality)
      if (stale()) {
        online.releaseToken(token)
        return
      }
      online.releaseToken(lastOnlineToken)
      lastOnlineToken = token
      // 观测日志：区分「解析失败」与「解析成功但音频流失败」——
      // 看到这条成功日志 + 无 music:// 代理日志 = 媒体引擎根本没来请求
      api
        .frontendLog(
          'info',
          `[online] 解析成功 ${t.platform}/${t.songmid} q=${resolvedQuality} (${Date.now() - resolveStart}ms)`,
        )
        .catch(() => {})
      // 归一化增益清零：在线曲目无 ReplayGain 数据
      setNormalizeGain(0, null, true)
      audio.src = src
      if (autoplay) {
        onlineLoadPending = true
        buffering.value = true
        onlineSrcLoading.value = true
        timelineVolume = 0
        applyOutput()
        requestPlay()
        fadeIn()
      } else {
        // 暂停态预载下一首：只准备 src 与歌词，保持播放/加载按钮静止
        onlineLoadPending = false
        buffering.value = false
        onlineSrcLoading.value = false
      }
    } catch (err) {
      if (stale()) return
      // 解析失败：提示具体原因后**停留原地**（在线曲目不自动跳下一首——
      // 失败往往是该曲的上游问题，顺延只会把整个队列都烧一遍）
      const msg = err instanceof Error ? err.message : String(err)
      api.frontendLog('warn', `[online] 解析播放地址失败 ${t.platform}/${t.songmid}: ${msg}`).catch(() => {})
      // 作废并发中的歌词加载（当前曲与 seq 仍匹配，不主动作废会把歌词写到失败曲目上）
      ++onlineLoadSeq
      ++onlineLyricSeq
      lyricsLoading.value = false
      resetPlaybackState()
      toast(tr('online.playFailedReason', { title: t.title, msg }), 'error')
    }
  }

  function playList(list: Track[], startIndex = 0) {
    if (!list.length) return
    const idx = Math.max(0, Math.min(startIndex, list.length - 1))
    // 同一播放列表内点击正在播放的歌曲：暂停/继续，而不是重新开始
    if (sameQueueAs(list) && list[idx].id === current.value?.id) {
      toggle()
      return
    }
    queue.value = [...list]
    errorStreak = 0
    playAt(idx)
  }

  function playAt(i: number, fromAutoSkip = false) {
    if (i < 0 || i >= queue.value.length) return
    // 用户手动选歌/切换=重新开始计数；fromAutoSkip（失败自动跳歌）不清零，
    // 否则连续失败熔断（MAX_AUTO_SKIP）永远不会触发
    if (!fromAutoSkip) errorStreak = 0
    index.value = i
    load(queue.value[i])
    snapshotQueue()
  }

  function toggle() {
    if (!current.value) return
    // 暂停淡出进行中（600ms 窗口，audio 尚未真正 pause）：这次点击 = 「再播」——
    // 取消挂起的暂停，从已衰减的音量淡回升。否则连点暂停/播放会被当成两次暂停、
    // 以暂停收场（QQ 音乐手感：按钮意图立即生效，淡出只是音量动画）。
    // 守卫：音频已被外部停下（出错/自然播完，ended 已吞掉自动切歌）时不续播，
    // 交给下面的播放路径重新起播。
    if (fadeDir === 'out' && fadeOutKind === 'pause' && !audio.paused && !audio.ended) {
      cancelFade()
      playing.value = true // 音频从未真正暂停，不会有 playing 事件来置位，需回填
      fadeIn()
      return
    }
    // 在线解析/转码期间（尚未出声）：点击旋转加载按钮 = 取消本次在线加载并回到暂停态；
    // 旧异步解析完成后会因 onlineLoadSeq 变化判定 stale 并释放新 token。
    if (onlineLoadPending && isOnlineTrack(current.value)) {
      ++onlineLoadSeq
      onlineLoadPending = false
      resetPlaybackState()
      return
    }
    if (audio.paused) {
      // 解析失败/清场后元素无 src：按播放 = 对当前曲重新解析一次（而不是把
      // 旧地址再放一遍——那是「播的是别的歌」的另一个来源）
      if (!audio.currentSrc) {
        if (current.value) {
          cancelFade()
          load(current.value)
        }
        return
      }
      cancelFade()
      timelineVolume = 0 // 淡入起点
      applyOutput()
      requestPlay()
      fadeIn()
      return
    }
    // 暂停前先淡出，避免音量突变。同时：摘除挂起的 canplay 重试（用户要暂停，
    // 不能让残留监听在缓冲完成后把播放悄悄拉起）、强制落盘一次进度
    // （timeupdate 的 lastPos 写入有节流，暂停点要存准确值）。
    // playing 先行置 false：按钮立即变「播放」图标，不等 600ms 淡出结束的
    // pause 事件（连点第二下命中上面的淡出分支即可续播）
    playing.value = false
    onlineLoadPending = false
    onlineSrcLoading.value = false
    fadeOut(() => {
      cancelCanplayRetry()
      localStorage.setItem(LS.lastPos, String(audio.currentTime))
      audio.pause()
    })
  }

  /** 音源时长异常检测与提示：QQ 等平台对 VIP 曲目，音源脚本常返回试听片段或
   *  低质回退——资源比搜索元数据的完整时长短很多。资源是真播完了（ended 触发
   *  自动跳下一首），但用户看到的是「歌没播完就跳」——把原因讲清楚，不再无声跳。
   *  每首曲只提示一次（单曲循环重播不重复轰炸）。 */
  let shortSourceWarnedKey: string | null = null
  function warnShortSource() {
    const cur = current.value
    if (!cur || !isOnlineTrack(cur)) return
    const actual = audio.duration
    const expected = cur.duration
    if (!Number.isFinite(actual) || actual <= 0 || !expected || expected <= 0) return
    // 5s 容差：元数据按秒取整、现场版/广播剪辑等合法差异不算
    if (actual >= expected - 5) return
    const key = `${cur.platform}/${cur.songmid}`
    if (shortSourceWarnedKey === key) return
    shortSourceWarnedKey = key
    const fmt = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s) % 60).padStart(2, '0')}`
    api
      .frontendLog(
        'warn',
        `[player] 音源时长异常 ${key}: 实际 ${fmt(actual)} / 预期 ${fmt(expected)}（试听片段或低质回退）`,
      )
      .catch(() => {})
    toast(
      tr('online.shortSource', { title: cur.title, actual: fmt(actual), expected: fmt(expected) }),
      'error',
      `short-source:${key}`,
    )
  }

  /** 播放结束统一入口（ended 事件 + timeupdate 的 audio.ended 兜底共用）：
   *  - 手动切歌的淡出正在进行（fadeOut 的 600ms 窗口内旧曲自然播完）：以用户选择为准，
   *    自动推进作废，否则会取消掉用户刚点的歌；
   *  - 睡眠定时器「播完当前曲」：停在暂停态、进度归零；
   *  - 单曲循环：回到开头重播（play 被拒则按结束收尾，不留在假「播放中」态）；
   *  - 其余：next()（队列末尾由 next 决定循环或停在暂停态）。 */
  function handleTrackEnd() {
    if (fadeRaf !== 0) return
    if (endHandled) return
    endHandled = true
    warnShortSource()
    if (consumeSleepStop()) {
      finishPlayback()
      return
    }
    if (mode.value === 'one') {
      audio.currentTime = 0
      position.value = 0
      void audio.play().catch(() => finishPlayback())
    } else {
      next()
    }
  }

  /** 播放自然结束（或停在队列末尾）后的收尾：退出播放态、进度归零到暂停态。
   *  自然播完（ended）时 audio.paused 已为 true，调用 pause() 不会触发 pause 事件，
   *  必须显式把 playing 置 false，否则按钮仍显示「暂停」且进度停在末尾 */
  function finishPlayback() {
    cancelFade()
    cancelCanplayRetry()
    audio.pause()
    audio.currentTime = 0
    timelineVolume = 0
    applyOutput()
    position.value = 0
    playing.value = false
    localStorage.setItem(LS.lastPos, '0')
    flushListen(true)
  }

  function next(fromError = false) {
    const n = queue.value.length
    if (!n) return
    if (mode.value === 'shuffle' && n > 1) {
      let r = index.value
      while (r === index.value) r = Math.floor(Math.random() * n)
      playAt(r, fromError)
      return
    }
    const i = index.value + 1
    if (i >= n) {
      if (mode.value === 'loop') {
        playAt(0, fromError)
      } else if (!fromError) {
        // 队列最后一首播完（或手动在最后一首点下一曲）：回到暂停态、进度归零。
        // 不能只 audio.pause()：自然播完时 audio.paused 已是 true，pause 事件不会
        // 补发，playing 会停留在 true（UI 仍显示暂停图标、进度停在曲尾）
        finishPlayback()
      }
    } else {
      playAt(i, fromError)
    }
  }

  /**
   * 上一曲：**永远切到队列里的上一首**。
   * 刻意不做「播放超过 3 秒就先回到本曲开头」那套（iTunes / Spotify 的老习惯）：
   * 那会让按钮时灵时不灵——同一颗按钮点下去去哪，取决于当前播到第几秒，用户没法预期。
   * 想回到本曲开头用进度条拖回去即可。
   * 队列第一首时：循环模式回到末尾，否则原地回到开头（没有上一首可切）。
   */
  function prev() {
    if (!queue.value.length) return
    const i = index.value - 1
    if (i < 0) {
      if (mode.value === 'loop') playAt(queue.value.length - 1)
      else audio.currentTime = 0
    } else {
      playAt(i)
    }
  }

  function seek(t: number) {
    if (!Number.isFinite(t)) return
    // 元数据未就绪时 duration 为 0：直接透传 currentTime，不能被钳死在 0
    const target = duration.value > 0 ? Math.min(Math.max(0, t), duration.value) : Math.max(0, t)
    try {
      audio.currentTime = target
    } catch {
      /* 元数据未就绪时浏览器可能拒绝 seek，忽略 */
    }
    position.value = target
  }

  function setVolume(v: number) {
    volume.value = Math.min(1, Math.max(0, v))
    if (volume.value > 0 && muted.value) muted.value = false
  }

  function toggleMute() {
    muted.value = !muted.value
  }

  /** 播放失败兜底：清掉坏歌残留的时长/进度（queue/index 已指向坏歌，不能留上一首的值误导 UI）。
   *  必须真正停掉音频并清 src：失败后 UI 已指向新曲目——旧 src 继续出声就是
   *  「标题/封面是新歌、放出来的却是别的歌」；不清 src，随后按播放键还会把旧歌地址再放一遍 */
  function resetPlaybackState() {
    cancelFade()
    cancelCanplayRetry()
    onlineLoadPending = false
    audio.pause()
    audio.removeAttribute('src')
    try {
      audio.load() // 无 src 的 load() 干净重置元素，不发 error
    } catch {
      /* ignore */
    }
    releaseLastOnlineToken()
    position.value = 0
    duration.value = 0
    buffering.value = false
    onlineSrcLoading.value = false
    playing.value = false
  }

  /** 设置播放倍速（不在可选列表内的值回退到 1x） */
  function setRate(v: number) {
    rate.value = normalizeRate(v)
  }

  // ---------- 队列操作 ----------
  /** 下一首播放：队列里已有这首时不再新增条目（挪到下一首 / 本来就是下一首则只提示） */
  function playNextInQueue(t: Track) {
    if (index.value === -1) {
      playList([t], 0)
      return
    }
    const r = insertNextAfter(queue.value, index.value, t)
    if (r.action === 'noop') return
    if (r.action === 'alreadyNext') {
      toast(tr('toast.alreadyPlayNext', { title: t.title }))
      return
    }
    queue.value = r.queue
    index.value = r.index
    snapshotQueue()
    toast(
      r.action === 'moved'
        ? tr('toast.movedToPlayNext', { title: t.title })
        : tr('toast.playNextAfter', { title: current.value?.title ?? '' }),
    )
  }

  function enqueue(t: Track) {
    if (index.value === -1) {
      playList([t], 0)
      return
    }
    queue.value.push(t)
    snapshotQueue()
    toast(tr('toast.addedToQueue'))
  }

  function removeFromQueue(i: number) {
    if (i < 0 || i >= queue.value.length) return
    const removingCurrent = i === index.value
    queue.value.splice(i, 1)
    if (i < index.value) {
      index.value--
    } else if (removingCurrent) {
      // 移除的是当前曲目：指针指向下一首，播放状态延续——
      // 之前在放就接着播下一首（走完整 load：换源 + 淡入 + 播放记录），
      // 之前暂停则保持暂停（预载 src，播放键可直接续播）。
      if (index.value >= queue.value.length) index.value = queue.value.length - 1
      const wasPlaying = !audio.paused
      ++onlineLoadSeq // 作废被移除曲目的任何挂起在线解析
      cancelFade()
      audio.pause()
      resetPlaybackState()
      lyricsLines.value = null
      lyricsPlain.value = null
      lyricsWordLines.value = null
      lyricsUnsupported.value = false
      const next = current.value
      if (next) {
        if (wasPlaying) {
          load(next)
        } else if (isOnlineTrack(next)) {
          // 下一首是在线曲目：绝不能拼 trackStreamUrl(负 id)，走在线预载（解析 src + 歌词，不自动播）
          void loadOnline(next, false)
        } else {
          audio.src = trackStreamUrl(next.id)
          setNormalizeGain(next.rgTrackGain ?? 0, next.rgTrackPeak ?? null, true)
          duration.value = next.duration ?? 0
          void loadLyrics(next)
        }
      } else {
        audio.removeAttribute('src')
        setNormalizeGain(0, null, true)
      }
    }
    snapshotQueue()
  }

  function clearQueue() {
    queue.value = []
    index.value = -1
    ++onlineLoadSeq // 作废挂起在线解析，防迟到的 token 写回
    ++lyricsSeq
    cancelFade()
    cancelCanplayRetry()
    onlineLoadPending = false
    audio.pause()
    audio.removeAttribute('src')
    try {
      audio.load()
    } catch {
      /* ignore */
    }
    releaseLastOnlineToken()
    setNormalizeGain(0, null, true)
    lyricsLines.value = null
    lyricsPlain.value = null
    lyricsWordLines.value = null
    lyricsUnsupported.value = false
    lyricsLoading.value = false
    buffering.value = false
    onlineSrcLoading.value = false
    playing.value = false
    position.value = 0
    duration.value = 0
    snapshotQueue()
  }

  // ---------- 持久化 ----------
  watch(volume, (v) => {
    // 只有淡变确实在跑（fadeRaf 非 0）时才交给淡变接管输出；否则立即应用——
    // 防止 suppressVolSync 因任何意外残留 true 时把音量条永久变成「拖了没反应」
    if (!suppressVolSync || fadeRaf === 0) {
      timelineVolume = v
      applyOutput()
    }
    localStorage.setItem(LS.volume, String(v))
  })
  watch(muted, () => {
    applyOutput()
    localStorage.setItem(LS.muted, muted.value ? '1' : '0')
  })
  watch(mode, (m) => localStorage.setItem(LS.mode, m))
  watch(rate, (r) => {
    audio.playbackRate = r
    audio.defaultPlaybackRate = r
    localStorage.setItem(LS.rate, String(r))
  })
  watch(current, (t) => {
    // 在线曲目不写「最后一首」存档（重启后不可还原，避免无效 id 落盘）
    if (t && !isOnlineTrack(t)) localStorage.setItem(LS.lastTrack, String(t.id))
  })
  // 队列快照：在各变更点显式保存（避免 watch 里对大队列反复 map/join 的开销）
  function snapshotQueue() {
    saveQueueSnapshot(queue.value, index.value)
  }

  // ---------- 音量归一化（ReplayGain）：切歌应用 + 自动分析 ----------
  // 开启归一化后，切到「库中无增益数据」的曲目时后台自动分析（useLoudness：拉前缀
  // 字节 + WebView 解码），完成后落库并（若仍是当前曲目）应用增益，实现切歌即自动拉齐。
  // 调度规则：同刻最多一首在算（解码吃 CPU，串行），等待位只保留最新切到的曲目——
  // 连续快切不会为「路过的歌」堆积任务；已开算的会跑完并落库（数据仍有长期价值，
  // 只是不再应用到音量）。全程静默：失败仅由 useLoudness 落盘日志，无 toast。
  /** 本会话内自动分析失败过的曲目：不再自动重试（防格式不支持/解码失败的歌
   *  每次切到都反复拉取解码）；手动点「分析当前歌曲」不受此限，仍可主动重试 */
  const autoLoudnessFailed = new Set<number>()
  /** 切歌后延迟启动的句柄：停留时长超过延迟才真正开算，快速连切不为路过的歌白跑 */
  let autoLoudnessTimer: ReturnType<typeof setTimeout> | undefined
  let autoLoudnessBusy = false
  let autoLoudnessPending: Track | null = null

  /** 切歌后多久（ms）仍停留在该曲目才启动自动分析。
   *  3s 而不是 1s：刚切歌时 <audio> 正在猛拉缓冲，此时再并发拉分析前缀会抢同一个
   *  host 的连接，实测出现过单块卡住 30s+ 的超时；等播放稳定后再算，冲突小得多 */
  const AUTO_LOUDNESS_DELAY_MS = 3000

  /** 后台自动分析某曲目的响度：完成后落库，并（若仍是当前曲目）应用到播放 */
  async function runAutoLoudness(t: Track) {
    if (isOnlineTrack(t)) return
    autoLoudnessBusy = true
    try {
      const r = await analyzeTrackLoudness(t.id, t.duration)
      t.rgTrackGain = r.gainDb
      t.rgTrackPeak = r.peak
      api
        .frontendLog('info', `[loudness] auto analyzed trackId=${t.id} gain=${r.gainDb}`)
        .catch(() => {})
      // 分析期间用户可能已切歌：增益照常记到分析的那首上，但只有它仍是当前曲目才应用到播放
      if (current.value?.id === t.id) setNormalizeGain(r.gainDb, r.peak)
    } catch {
      // 静默失败：日志已由 useLoudness 落盘；手动分析时会向用户提示
      autoLoudnessFailed.add(t.id)
    } finally {
      autoLoudnessBusy = false
      const next = autoLoudnessPending
      autoLoudnessPending = null
      if (next && normEnabled.value && next.rgTrackGain == null && !autoLoudnessFailed.has(next.id)) {
        void runAutoLoudness(next)
      }
    }
  }

  /** 按当前曲目调度自动分析：无数据且开关开 → 延迟起步（busy 时占住等待位）；
   *  其余情况清掉尚未开始的旧任务（用户已切走，不必再为它耗费解码） */
  function scheduleAutoLoudness(t: Track | null) {
    if (autoLoudnessTimer !== undefined) {
      clearTimeout(autoLoudnessTimer)
      autoLoudnessTimer = undefined
    }
    if (!t || isOnlineTrack(t) || !normEnabled.value || t.rgTrackGain != null || autoLoudnessFailed.has(t.id)) {
      autoLoudnessPending = null
      return
    }
    if (autoLoudnessBusy) {
      autoLoudnessPending = t
      return
    }
    autoLoudnessTimer = setTimeout(() => {
      autoLoudnessTimer = undefined
      // 延迟期间可能已切歌/已补上数据：仅当它仍是当前曲目且仍缺数据才启动
      if (current.value?.id === t.id && t.rgTrackGain == null && normEnabled.value) {
        void runAutoLoudness(t)
      }
    }, AUTO_LOUDNESS_DELAY_MS)
  }

  /**
   * 音量归一化（ReplayGain）：把当前曲目的增益写入共享音频图的归一化节点。
   * 无增益数据时写 0（增益=1，不改变音量）；无数据的曲目另行触发后台自动分析
   * （见 scheduleAutoLoudness），完成后自动拉齐音量。
   *
   * 关键：增益切换必须跟「换源」对齐，不能跟 `current` 对齐。切歌是先 fadeOut
   * 旧曲 600ms 再换源，`current` 在那之前就变了；若此刻就把新曲增益写进去，
   * 正在淡出的旧曲会顶着新曲增益出声——从低增益的歌切到 +12dB 的歌时，就是
   * 用户听到的「突然响一声然后声音变小」。所以换源路径（load / 预载 / 清空 /
   * 启动恢复）各自在 audio.src 变更处直接调 setNormalizeGain(..., true)。
   */
  function applyCurrentNormalize(immediate = false) {
    const t = current.value
    // 同时写入峰值：图里的归一化节点据此做削波保护（增益过大时自动压到安全电平）
    setNormalizeGain(t?.rgTrackGain ?? 0, t?.rgTrackPeak ?? null, immediate)
  }
  // current 变化只负责调度后台自动分析；增益在换源处同步切换（见 load）
  watch(current, (t) => scheduleAutoLoudness(t))
  // 开关切换不涉及换源，立即生效
  watch(normEnabled, () => {
    applyCurrentNormalize(true)
    scheduleAutoLoudness(current.value)
  })

  // 系统托盘控制（M2）
  void listen<string>('tray', (e) => {
    if (e.payload === 'toggle') toggle()
    else if (e.payload === 'next') next()
    else if (e.payload === 'prev') prev()
    else if (e.payload === 'fav') toggleFav()
  })

  // Windows 任务栏缩略图工具栏：播放状态变化时同步中间按钮的播放/暂停图标
  watch(playing, (p) => {
    api.setThumbbarPlaying(p).catch(() => {})
    // 播放时阻止系统休眠/锁屏（开关见设置，默认启用）
    applyPowerGuard(p)
  })

  // 窗口标题跟随当前歌曲：任务栏悬停预览 / Alt+Tab 顶部显示歌名（类似 QQ 音乐）
  const appWindow = getCurrentWindow()
  watch(current, (t) => {
    const title = t ? `${t.title} - ${t.artist ?? tr('artist.unknownArtist')}` : 'LanMusic'
    void appWindow.setTitle(title).catch(() => {})
    // 任务栏悬停预览整块显示当前歌曲的专辑封面（无曲目/无专辑时传 null 关闭封面预览）
    api.setThumbbarAlbum(t?.albumId ?? null).catch(() => {})
  })

  /** 在线曲目的封面代理 token（cover://online/{token}）；库曲目为 null。
   *  PlayerBar / NowPlaying / 播放页封面组件按此接在线封面 */
  const onlineCoverToken = computed(() => (isOnlineTrack(current.value) ? current.value.coverToken : null))

  /** 切换当前歌曲的喜欢状态（在线曲目不入库，不支持收藏） */
  function toggleFav() {
    const t = current.value
    if (!t || isOnlineTrack(t)) return
    api
      .favoriteToggle(t.id, !t.fav)
      .then(() => {
        t.fav = !t.fav
        // 刷新侧边栏「我的喜欢」计数
        void useLibraryStore().loadStats()
      })
      .catch((e) => toast(errorText(e), 'error'))
  }

  /** 启动时恢复完整播放队列（快照中的歌曲已删除则跳过），并恢复歌词与进度 */
  async function restore() {
    restoring.value = true
    try {
      await restoreInner()
    } finally {
      restoring.value = false
    }
  }

  async function restoreInner() {
    let tracks: Track[] = []
    let startIndex = 0

    // 1. 队列快照
    const raw = localStorage.getItem(LS.queue)
    if (raw) {
      try {
        const snap = JSON.parse(raw) as { ids?: unknown[]; index?: number }
        if (Array.isArray(snap.ids) && snap.ids.length) {
          // 负 ID 为会话级在线曲目（重启不恢复），只把正整数本地 ID 发给后端查询
          const localIds = [...new Set(snap.ids.filter((id): id is number => typeof id === 'number' && id > 0))]
          const fetched = localIds.length
            ? await api.getTracksByIds(localIds).catch(() => [] as Track[])
            : []
          const restored = selectRestoredLocalQueue(snap.ids, snap.index, fetched)
          tracks = restored.tracks
          startIndex = restored.startIndex
        }
      } catch {
        /* 快照损坏，走兜底 */
      }
    }

    // 2. 兜底：无快照时恢复最后一首
    if (!tracks.length) {
      const id = Number(localStorage.getItem(LS.lastTrack))
      if (!id) return
      const t = await api.getTrack(id).catch(() => null)
      if (!t) return
      tracks = [t]
      startIndex = 0
    }

    queue.value = tracks
    index.value = startIndex
    const first = tracks[startIndex]
    audio.src = trackStreamUrl(first.id)
    setNormalizeGain(first.rgTrackGain ?? 0, first.rgTrackPeak ?? null, true)
    duration.value = first.duration ?? 0
    void loadLyrics(first)
    const pos = Number(localStorage.getItem(LS.lastPos) ?? 0)
    if (pos > 0) {
      // 先把进度同步到 UI：媒体是分块流式加载，seek 校准可能要等数秒，
      // 期间用户不应看到进度归零
      position.value = pos
      const restoreSrc = audio.src
      const apply = () => {
        // 触发即摘除（非 once 监听）：若此刻 src 已被切歌替换，说明用户在恢复曲目
        // 元数据加载完成前就点了新歌——进度绝不能应用到新歌上（否则新歌从旧进度开播）
        audio.removeEventListener('loadedmetadata', apply)
        if (audio.src !== restoreSrc) return
        if (pos < (audio.duration || Infinity)) audio.currentTime = pos
      }
      audio.addEventListener('loadedmetadata', apply)
    }
  }

  return {
    audio,
    queue,
    index,
    playing,
    restoring,
    buffering,
    position,
    duration,
    mode,
    volume,
    muted,
    rate,
    setRate,
    current,
    lyricsLines,
    lyricsPlain,
    lyricsWordLines,
    lyricsUnsupported,
    lyricsLoading,
    lyricOffset,
    setLyricOffset,
    lyricTransliteration,
    hasLyricTransliteration,
    toggleLyricTransliteration,
    lyricTranslation,
    hasLyricTranslation,
    toggleLyricTranslation,
    reloadLyrics,
    applyLyricChoice,
    applyCoverChoice,
    activeLyricIndex,
    playList,
    playAt,
    toggle,
    next,
    prev,
    seek,
    setVolume,
    toggleMute,
    setFadeEnabled,
    // 与 fadeEnabled() 同源（存 '0' 才算关，默认开启）：否则全新安装时设置页开关显示
    // 「已关闭」而实际行为是开启，两者对不上
    isFadeOn: fadeEnabled,
    playNextInQueue,
    enqueue,
    removeFromQueue,
    clearQueue,
    toggleFav,
    restore,
    onlineCoverToken,
    onlineSrcLoading,
  }
})
