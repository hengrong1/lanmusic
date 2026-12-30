import { computed, reactive, ref, watch } from 'vue'
import { defineStore } from 'pinia'
import { listen } from '@tauri-apps/api/event'
import type { OnlineSearchResult, OnlineSourceInfo, OnlineTrack, SourceScript } from '@/types'
import { api } from '@/api/commands'
import { onlineCoverUrl, proxyRemoteUrl } from '@/api/scheme'
import { toast } from '@/composables/useToast'
import { t as tr } from '@/i18n/translate'

/** 洛雪协议白名单（与 Rust/洛雪 preload 一致；脚本多报的源/音质会被过滤）。
 *  顺序即界面展示顺序（平台支持摘要等）：酷狗在前、酷我在后 */
const ALL_SOURCES = ['kg', 'kw', 'tx', 'wy', 'mg', 'local'] as const
const SUPPORT_QUALITYS = ['128k', '320k', 'flac', 'flac24bit'] as const

/** musicUrl 解析结果缓存时长（直链一般有时效，取保守的 8 分钟） */
const URL_CACHE_TTL = 8 * 60 * 1000
/** 单次解析超时（含脚本内部多跳请求） */
const RESOLVE_TIMEOUT = 30_000

export type ScriptStatus = 'loading' | 'ready' | 'error'

interface PendingResolve {
  resolve: (v: string) => void
  reject: (e: Error) => void
  timer: ReturnType<typeof setTimeout>
}

/**
 * 在线音源管理（前端侧）：
 * - 加载脚本列表、启动 Worker 沙箱、维护各脚本的源/音质信息
 * - resolveMusicUrl：按平台找「已就绪且支持该平台」的脚本 → 解析播放直链
 *   （缓存 + 去重；直链注册为 music://remote/{token} 代理，见 api/scheme.ts）
 * - trackSrc：给播放器的完整可播 src（resolve + 代理登记）
 * - coverToken：搜索结果封面 URL → cover://online/{token}
 * - downloadFile：解析直链后交 Rust 流式下载（进度事件 online:download-progress）
 */
export const useOnlineSourcesStore = defineStore('onlineSources', () => {
  const scripts = ref<SourceScript[]>([])
  /** scriptId → 源信息（inited 事件上报，经白名单过滤） */
  const sourcesByScript = reactive(new Map<number, Record<string, OnlineSourceInfo>>())
  const statusByScript = reactive(new Map<number, ScriptStatus>())

  let worker: Worker | null = null
  let loadSeq = 0
  /** scriptId → 主线程脚本初始化看门狗（防脚本同步死循环让 Worker 永不回包） */
  const scriptLoadTimers = new Map<number, ReturnType<typeof setTimeout>>()
  const SCRIPT_LOAD_WATCHDOG_MS = 35_000 // 略大于 Worker 内部 30s 初始化超时

  const pendingResolves = new Map<number, PendingResolve>()
  let resolveSeq = 0

  /** 直链缓存 key = `${scriptId}|${platform}|${songmid}|${quality}` */
  const urlCache = new Map<string, { url: string; expires: number }>()
  const pendingByUrl = new Map<string, Promise<string>>()
  /** 封面 URL → token（跨会话去重，注册表在 Rust 侧持续存活） */
  const coverTokens = new Map<string, string>()
  /** 搜索结果行：搜索结果 + 已登记的封面代理 token */
  type OnlineSearchRow = OnlineSearchResult & { coverToken: string | null }

  const enabledScripts = computed(() => scripts.value.filter((s) => s.enabled))

  // ---- 在线搜索状态（跨视图保留：视图切换销毁重建组件，本地状态会被清空）----
  const searchKeyword = ref('')
  /** 搜索平台标签的勾选状态（本机持久化，重启后保留）。
   *  null = 未选择过（视图按默认平台渲染）；[] = 明确全不选（不能与「未初始化」混用，
   *  否则取消最后一个平台会被 getter 当成未选择过而立刻跳回全选）。 */
  const SEARCH_PLATFORMS_STORAGE_KEY = 'lm.onlineSearchPlatforms'
  function loadSearchPlatforms(): string[] | null {
    try {
      if (typeof localStorage === 'undefined') return null
      const raw = localStorage.getItem(SEARCH_PLATFORMS_STORAGE_KEY)
      if (raw === null) return null
      const parsed: unknown = JSON.parse(raw)
      if (!Array.isArray(parsed)) return null
      return parsed.filter(
        (v): v is string => typeof v === 'string' && (ALL_SOURCES as readonly string[]).includes(v),
      )
    } catch {
      return null
    }
  }
  const searchPlatforms = ref<string[] | null>(loadSearchPlatforms())
  watch(
    searchPlatforms,
    (v) => {
      try {
        if (v === null) localStorage.removeItem(SEARCH_PLATFORMS_STORAGE_KEY)
        else localStorage.setItem(SEARCH_PLATFORMS_STORAGE_KEY, JSON.stringify(v))
      } catch {
        /* 存储不可用时仅本次会话生效 */
      }
    },
    { deep: true },
  )
  const searchResults = ref<OnlineSearchRow[]>([])
  const searchErrors = ref<{ platform: string; message: string }[]>([])
  const searchRunning = ref(false)
  /** 是否已执行过至少一次搜索：区分「尚未搜索」的引导空态与「搜索无结果」空态 */
  const searchPerformed = ref(false)
  /** 搜索请求序号：Enter 在搜索中仍可触发，只允许最后一次搜索写结果/清 loading */
  let searchSeq = 0
  /** 下载中的结果行 key（platform:songmid）集合 */
  const downloadingKeys = ref(new Set<string>())

  /** 搜索结果替换前：释放新结果不再引用的封面 token（Rust 注册表防无限增长）。
   *  封面下载失败只会导致标签缺封面（fetch_cover_bytes 静默跳过），提前释放无副作用 */
  function pruneCoverTokens(keepUrls: Set<string>) {
    for (const [url, token] of coverTokens) {
      if (!keepUrls.has(url)) {
        coverTokens.delete(url)
        api.onlineProxyRelease(token).catch(() => {})
      }
    }
  }

  async function searchOnline(
    keyword: string,
    platforms: string[],
  ): Promise<{ count: number; allFailed: boolean }> {
    const my = ++searchSeq
    searchRunning.value = true
    searchPerformed.value = true
    searchErrors.value = []
    try {
      const outcome = await api.onlineSearch(keyword, platforms, 20)
      const rows: OnlineSearchRow[] = outcome.results.map((r) => ({ ...r, coverToken: null }))
      // 逐条登记封面代理 token（并行；失败静默 → 无封面占位）
      await Promise.all(
        rows.map(async (row, i) => {
          if (!row.albumPic) return
          rows[i].coverToken = await coverToken(row.albumPic).catch(() => null)
        }),
      )
      if (my !== searchSeq) return { count: rows.length, allFailed: false } // 过期搜索：不改状态、不弹全失败提示
      const keepUrls = new Set(rows.map((r) => r.albumPic).filter((u): u is string => !!u))
      // 队列与当前曲目可能仍引用旧搜索结果的封面 token：一并保留，
      // 否则新搜索会释放它们正在使用的代理目标（播放条/播放页封面 404）
      try {
        const { usePlayerStore } = await import('@/stores/player')
        const player = usePlayerStore()
        const keepTrack = (t: unknown) => {
          const pic = t && typeof t === 'object' ? (t as { albumPic?: unknown }).albumPic : undefined
          if (typeof pic === 'string' && pic) keepUrls.add(pic)
        }
        keepTrack(player.current)
        for (const t of player.queue) keepTrack(t)
      } catch {
        /* 玩家 store 不可用时只保留新结果封面 */
      }
      pruneCoverTokens(keepUrls)
      searchResults.value = rows
      searchErrors.value = outcome.errors
      return { count: rows.length, allFailed: !rows.length && outcome.errors.length > 0 }
    } finally {
      if (my === searchSeq) searchRunning.value = false
    }
  }

  // ---- 下载偏好（app_settings KV 持久化）----
  /** 下载目录：空 = 未设置（保存对话框用系统记忆）；有值 = 保存对话框预填该目录 */
  const downloadDir = ref('')
  /** 勾选后：下载不再弹保存对话框，直接落到 downloadDir */
  const downloadUseDefault = ref(false)

  async function loadDownloadPrefs() {
    downloadDir.value = (await api.getSetting('lm.onlineDownloadDir').catch(() => null)) ?? ''
    downloadUseDefault.value = (await api.getSetting('lm.onlineDownloadToDefault').catch(() => null)) === '1'
  }

  async function setDownloadDir(dir: string) {
    downloadDir.value = dir
    await api.setSetting('lm.onlineDownloadDir', dir).catch(() => {})
  }

  async function setDownloadUseDefault(on: boolean) {
    downloadUseDefault.value = on
    await api.setSetting('lm.onlineDownloadToDefault', on ? '1' : '0').catch(() => {})
  }

  // ---- 下载歌曲标签偏好（标题/歌手/封面始终写入，不设开关）----
  const tagWriteYear = ref(true)
  const tagWriteAlbum = ref(true)
  const tagWriteLyric = ref(true)
  const tagWriteExternalLrc = ref(true)

  const TAG_PREF_KEYS = {
    year: 'lm.downloadTagYear',
    album: 'lm.downloadTagAlbum',
    lyric: 'lm.downloadTagLyric',
    externalLrc: 'lm.downloadTagExternalLrc',
  } as const
  type TagPrefKey = keyof typeof TAG_PREF_KEYS

  async function loadTagPrefs() {
    const [y, a, l, e] = await Promise.all([
      api.getSetting(TAG_PREF_KEYS.year).catch(() => null),
      api.getSetting(TAG_PREF_KEYS.album).catch(() => null),
      api.getSetting(TAG_PREF_KEYS.lyric).catch(() => null),
      api.getSetting(TAG_PREF_KEYS.externalLrc).catch(() => null),
    ])
    // 默认全开：仅显式存过 '0' 才视为关闭
    tagWriteYear.value = y !== '0'
    tagWriteAlbum.value = a !== '0'
    tagWriteLyric.value = l !== '0'
    tagWriteExternalLrc.value = e !== '0'
  }

  async function setTagPref(key: TagPrefKey, on: boolean) {
    if (key === 'year') tagWriteYear.value = on
    else if (key === 'album') tagWriteAlbum.value = on
    else if (key === 'lyric') tagWriteLyric.value = on
    else tagWriteExternalLrc.value = on
    await api.setSetting(TAG_PREF_KEYS[key], on ? '1' : '0').catch(() => {})
  }

  /** 至少有一个脚本就绪且带可用源 */
  const hasReadySource = computed(() =>
    [...sourcesByScript.entries()].some(([id, sources]) => {
      const st = statusByScript.get(id)
      return st === 'ready' && !!sources && Object.keys(sources).length > 0
    }),
  )
  /** 汇总信息：平台 → 支持的脚本与音质（在线音乐页展示用） */
  const platformSupport = computed(() => {
    const map = new Map<string, { scripts: string[]; qualitys: string[] }>()
    for (const [id, sources] of sourcesByScript.entries()) {
      if (statusByScript.get(id) !== 'ready') continue
      const meta = scripts.value.find((s) => s.id === id)
      for (const [platform, info] of Object.entries(sources)) {
        if (!info?.actions?.includes('musicUrl') || platform === 'local') continue
        const entry = map.get(platform) ?? { scripts: [], qualitys: [] }
        if (!entry.scripts.includes(meta?.name ?? `#${id}`)) entry.scripts.push(meta?.name ?? `#${id}`)
        for (const q of info.qualitys ?? []) if (!entry.qualitys.includes(q)) entry.qualitys.push(q)
        map.set(platform, entry)
      }
    }
    return map
  })

  // ---------- Worker 消息处理 ----------

  function handleWorkerMessage(e: MessageEvent) {
    const msg = e.data as Record<string, unknown>
    switch (msg.type) {
      case 'inited': {
        const scriptId = Number(msg.scriptId)
        clearScriptLoadTimer(scriptId)
        // 白名单过滤（与洛雪 preload.js 一致：只保留已知源/音质/musicUrl 动作）
        const raw = (msg.sources ?? {}) as Record<string, { name?: string; type?: string; actions?: string[]; qualitys?: string[] }>
        const filtered: Record<string, OnlineSourceInfo> = {}
        for (const key of ALL_SOURCES) {
          const s = raw[key]
          if (!s || s.type !== 'music') continue
          const actions = (s.actions ?? []).filter((a) => a === 'musicUrl' || (key === 'local' && (a === 'lyric' || a === 'pic')))
          const qualitys = (s.qualitys ?? []).filter((q) => (SUPPORT_QUALITYS as readonly string[]).includes(q))
          if (!actions.length) continue
          filtered[key] = { name: s.name, actions, qualitys }
        }
        sourcesByScript.set(scriptId, filtered)
        statusByScript.set(scriptId, 'ready')
        break
      }
      case 'load-error': {
        const scriptId = Number(msg.scriptId)
        clearScriptLoadTimer(scriptId)
        statusByScript.set(scriptId, 'error')
        const meta = scripts.value.find((s) => s.id === scriptId)
        toast(tr('online.scriptLoadFailed', { name: meta?.name ?? `#${scriptId}`, msg: String(msg.message ?? '') }), 'error')
        api.frontendLog('warn', `[online] 脚本加载失败 ${meta?.name ?? scriptId}: ${msg.message}`).catch(() => {})
        break
      }
      case 'request-result': {
        const pending = pendingResolves.get(Number(msg.reqId))
        if (!pending) break
        clearTimeout(pending.timer)
        pendingResolves.delete(Number(msg.reqId))
        if (msg.ok) pending.resolve(String(msg.result))
        else pending.reject(new Error(String(msg.error ?? '解析失败')))
        break
      }
      case 'http': {
        void handleBridgeHttp(Number(msg.httpId), String(msg.url), msg.options as Record<string, unknown>)
        break
      }
      case 'http-cancel': {
        // v1：不做服务端真中止（reqwest blocking 无法中途取消已发出的请求），
        // 结果回包时 worker 已不再等待，无副作用
        break
      }
      case 'log': {
        // worker 内部诊断（如 utils.crypto 失败的模式/密钥细节）：脚本自己的
        // race/chain 会吞掉单链错误，只有这里能看到根因。
        // 级别按原样映射（console.log 是脚本的常规输出，不该在日志里虚标 warn）
        const level = msg.level === 'error' ? 'error' : msg.level === 'warn' ? 'warn' : 'info'
        api.frontendLog(level, `[worker] ${String(msg.msg ?? '')}`).catch(() => {})
        break
      }
      case 'update-alert': {
        const log = String(msg.log ?? '')
        const scriptId = Number(msg.scriptId)
        const meta = scripts.value.find((s) => s.id === scriptId)
        toast(`${meta?.name ?? '音源'}：${log}`, 'info', 'online-update-alert')
        break
      }
      default:
        break
    }
  }

  async function handleBridgeHttp(httpId: number, url: string, options: Record<string, unknown>) {
    try {
      const resp = await api.onlineProxyHttp({
        url,
        method: (options.method as string) || 'GET',
        headers: (options.headers as [string, string][]) || [],
        bodyText: (options.body as { text?: string } | null)?.text ?? null,
        bodyB64: (options.body as { b64?: string } | null)?.b64 ?? null,
        timeoutMs: (options.timeout as number | null) ?? null,
      })
      worker?.postMessage({ type: 'http-result', httpId, resp })
    } catch (err) {
      worker?.postMessage({
        type: 'http-result',
        httpId,
        error: { message: err instanceof Error ? err.message : String(err) },
      })
    }
  }

  // ---------- Worker 生命周期 ----------

  function clearScriptLoadTimer(scriptId: number) {
    const t = scriptLoadTimers.get(scriptId)
    if (t !== undefined) {
      clearTimeout(t)
      scriptLoadTimers.delete(scriptId)
    }
  }

  function clearAllScriptLoadTimers() {
    for (const t of scriptLoadTimers.values()) clearTimeout(t)
    scriptLoadTimers.clear()
  }

  /** Worker 整体不可用（脚本同步死循环、模块加载异常等）：终止并重置所有等待中的加载状态 */
  function handleWorkerFatal(message: string) {
    const loadingIds = [...statusByScript.entries()]
      .filter(([, st]) => st === 'loading')
      .map(([id]) => id)
    const ids = loadingIds.length ? loadingIds : enabledScripts.value.map((s) => s.id)
    terminateWorker()
    for (const id of ids) statusByScript.set(id, 'error')
    if (ids.length) {
      const names = ids.map((id) => scripts.value.find((s) => s.id === id)?.name ?? `#${id}`).join('、')
      toast(tr('online.scriptLoadFailed', { name: names, msg: message }), 'error')
    }
    api.frontendLog('error', `[online] worker 不可用: ${message}`).catch(() => {})
  }

  function terminateWorker() {
    ++loadSeq // 作废仍在运行的 startWorker 循环
    clearAllScriptLoadTimers()
    if (worker) {
      worker.terminate()
      worker = null
    }
    for (const pending of pendingResolves.values()) {
      clearTimeout(pending.timer)
      pending.reject(new Error(tr('online.scriptBusyReset')))
    }
    pendingResolves.clear()
    sourcesByScript.clear()
    statusByScript.clear()
    urlCache.clear()
    pendingByUrl.clear()
  }

  async function startWorker() {
    terminateWorker()
    const seq = loadSeq
    const enabled = enabledScripts.value
    if (!enabled.length) return
    const w = new Worker(new URL('../worker/sourceWorker.ts', import.meta.url), { type: 'module' })
    worker = w
    w.onmessage = (e) => {
      if (w !== worker) return
      handleWorkerMessage(e)
    }
    w.onerror = (e) => {
      e.preventDefault?.()
      handleWorkerFatal(e.message || 'Worker 运行异常')
    }
    w.onmessageerror = () => {
      if (w === worker) handleWorkerFatal('Worker 消息反序列化失败')
    }
    // 逐个装载（Worker 内部串行处理 load，互不干扰）
    for (const script of enabled) {
      if (seq !== loadSeq || !worker) return // 期间被重载
      statusByScript.set(script.id, 'loading')
      try {
        const text = await api.sourceScriptGetScript(script.id)
        if (seq !== loadSeq || !worker) return
        worker.postMessage({
          type: 'load',
          scriptId: script.id,
          script: text,
          meta: {
            name: script.name,
            description: script.description ?? undefined,
            author: script.author ?? undefined,
            version: script.version ?? undefined,
            homepage: script.homepage ?? undefined,
          },
        })
        clearScriptLoadTimer(script.id)
        scriptLoadTimers.set(
          script.id,
          setTimeout(() => {
            if (w === worker && statusByScript.get(script.id) === 'loading') {
              handleWorkerFatal(tr('online.resolveTimeout'))
            }
          }, SCRIPT_LOAD_WATCHDOG_MS),
        )
      } catch (err) {
        clearScriptLoadTimer(script.id)
        statusByScript.set(script.id, 'error')
        toast(tr('online.scriptLoadFailed', { name: script.name, msg: err instanceof Error ? err.message : String(err) }), 'error')
      }
    }
  }

  /** 拉取脚本列表并重建 Worker（导入/启停/删除后调用） */
  async function reload() {
    scripts.value = await api.sourceScriptList().catch(() => [])
    await startWorker()
  }

  /** 全局事件监听与初始偏好只绑定一次（未导入脚本时每次进视图都会重复注册监听） */
  let initialized = false
  async function init() {
    if (initialized) return
    initialized = true
    // 转码事件：无损（FLAC/Ogg）在线流首次播放时 Rust 侧下载+转码需数秒，
    // toast 提示「转码中」避免用户以为卡死（keyed toast 原地更新）
    void listen('online:transcode', (e) => {
      if ((e.payload as { phase?: string } | undefined)?.phase === 'start') {
        toast(tr('online.transcoding'), 'info', 'online-transcode')
      }
    })
    // 下载进度：store 只注册一次（视图每次挂载注册会叠加监听）；keyed toast 原地更新
    void listen<{ downloaded: number; total: number }>('online:download-progress', (e) => {
      const { downloaded, total } = e.payload
      if (total > 0) {
        const pct = Math.min(100, Math.round((downloaded / total) * 100))
        toast(tr('online.downloadProgress', { pct: String(pct) }), 'info', 'online-download')
      }
    })
    await reload()
    await loadDownloadPrefs()
    await loadTagPrefs()
  }

  // ---------- 解析 ----------

  /** 找到支持该平台的脚本（第一个就绪者） */
  function pickScript(platform: string): { scriptId: number; qualitys: string[] } | null {
    for (const [id, sources] of sourcesByScript.entries()) {
      if (statusByScript.get(id) !== 'ready') continue
      const info = sources[platform]
      if (!info?.actions?.includes('musicUrl')) continue
      return { scriptId: id, qualitys: info.qualitys ?? [] }
    }
    return null
  }

  /** 音质选择：「不限」= 交给脚本按其声明的最高档起解（脚本内部会逐级降级到实际可用档）；
   *  指定档位脚本不支持时自动降级到其声明的最高档 */
  function pickQuality(preferred: string, qualitys: string[]): string {
    if (preferred === 'any' || !qualitys.includes(preferred)) {
      for (let i = SUPPORT_QUALITYS.length - 1; i >= 0; i--) {
        if (qualitys.includes(SUPPORT_QUALITYS[i])) return SUPPORT_QUALITYS[i]
      }
      return qualitys[qualitys.length - 1] ?? '128k'
    }
    return preferred
  }

  /** 指定平台「将被选用」的脚本所声明的音质档（与 resolveMusicUrl 的 pickScript
   *  一致）：下载菜单据此禁用未声明档位，避免选中后被 pickQuality 静默降级 */
  function qualitysFor(platform: string): string[] {
    return pickScript(platform)?.qualitys ?? []
  }

  /** 通用脚本请求：发 request 消息并等待回包（musicUrl / lyric 等共用） */
  function requestViaWorker(scriptId: number, platform: string, action: string, info: Record<string, unknown>, timeoutMs = RESOLVE_TIMEOUT): Promise<unknown> {
    return new Promise<unknown>((resolve, reject) => {
      const reqId = ++resolveSeq
      const timer = setTimeout(() => {
        pendingResolves.delete(reqId)
        reject(new Error(tr('online.resolveTimeout')))
      }, timeoutMs)
      pendingResolves.set(reqId, {
        resolve: (v) => resolve(v),
        reject,
        timer,
      })
      // 关键：musicInfo 来自响应式队列（Vue 深度 reactive 的 Proxy），postMessage
      // 的结构化克隆**不能**克隆 Proxy——必须先净化成普通对象（2026-12-25 实录：
      // 不净化时每次解析都抛 "The object can not be cloned."，脚本根本收不到请求）
      let plainInfo: Record<string, unknown>
      try {
        plainInfo = JSON.parse(JSON.stringify(info ?? {}))
      } catch {
        clearTimeout(timer)
        pendingResolves.delete(reqId)
        reject(new Error(tr('online.resolveTimeout')))
        return
      }
      try {
        worker?.postMessage({ type: 'request', reqId, scriptId, source: platform, action, info: plainInfo })
      } catch (err) {
        clearTimeout(timer)
        pendingResolves.delete(reqId)
        reject(new Error(err instanceof Error ? err.message : String(err)))
        return
      }
      if (!worker) {
        clearTimeout(timer)
        pendingResolves.delete(reqId)
        reject(new Error(tr('online.noRuntime')))
      }
    })
  }

  /** 解析播放直链（按平台路由到可用脚本；缓存 8 分钟；同 key 请求复用中的 Promise）。
   *  返回的 key 即曲目身份（脚本|平台|歌id|音质）：既是 URL 缓存键，也作为
   *  macOS 转码 WAV 缓存的身份键传给 onlineProxyRegister（见 trackSrc）。
   *  forceRefresh=true 跳过缓存直读（仍复用进行中的同 key 请求），用于下载等对直链时效敏感的场景。 */
  async function resolveMusicUrl(
    platform: string,
    musicInfo: Record<string, unknown>,
    preferredQuality = 'any',
    forceRefresh = false,
  ): Promise<{ url: string; quality: string; key: string }> {
    const picked = pickScript(platform)
    if (!picked) throw new Error(tr('online.noScriptForPlatform', { platform }))
    const quality = pickQuality(preferredQuality, picked.qualitys)
    const songmid = String((musicInfo as { songmid?: unknown }).songmid ?? '')
    const key = `${picked.scriptId}|${platform}|${songmid}|${quality}`
    const cached = urlCache.get(key)
    if (!forceRefresh && cached && cached.expires > Date.now()) return { url: cached.url, quality, key }
    const existing = pendingByUrl.get(key)
    if (existing) return { url: await existing, quality, key }
    const promise = requestViaWorker(picked.scriptId, platform, 'musicUrl', { type: quality, musicInfo })
      .then((res) => {
        const url = String(res)
        // 顺手清理过期项：缓存条目从不主动删除，长会话下 Map 会无限增长
        for (const [k, v] of urlCache) {
          if (v.expires <= Date.now()) urlCache.delete(k)
        }
        urlCache.set(key, { url, expires: Date.now() + URL_CACHE_TTL })
        return url
      })
      .finally(() => pendingByUrl.delete(key))
    pendingByUrl.set(key, promise)
    return { url: await promise, quality, key }
  }

  /**
   * 歌词：尝试音源脚本的 lyric 动作。洛雪协议只对 local 源声明 lyric，
   * 但聚合脚本普遍实现了全平台 lyric（未声明也会处理请求）；
   * 脚本不支持/超时则返回 null（播放侧静默无歌词）。
   */
  async function resolveLyric(platform: string, musicInfo: Record<string, unknown>): Promise<{ lyric: string; tlyric: string | null; rlyric: string | null; lxlyric: string | null } | null> {
    const picked = pickScript(platform)
    if (!picked) return null
    try {
      const res = (await requestViaWorker(picked.scriptId, platform, 'lyric', { musicInfo }, 15_000)) as {
        lyric?: unknown
        tlyric?: unknown
        rlyric?: unknown
        lxlyric?: unknown
      } | null
      if (!res || typeof res.lyric !== 'string' || !res.lyric.length) return null
      return {
        lyric: res.lyric,
        tlyric: typeof res.tlyric === 'string' ? res.tlyric : null,
        rlyric: typeof res.rlyric === 'string' ? res.rlyric : null,
        lxlyric: typeof res.lxlyric === 'string' ? res.lxlyric : null,
      }
    } catch {
      return null
    }
  }

  /** 在线曲目的完整可播 src（resolve + 登记）。token 交给调用方在切歌后释放 */
  async function trackSrc(
    t: OnlineTrack,
    preferredQuality?: string,
  ): Promise<{ src: string; url: string; quality: string; token: string }> {
    const { url, quality, key } = await resolveMusicUrl(t.platform, t.musicInfo, preferredQuality ?? 'any')
    // cacheKey=曲目身份：macOS 转码 WAV 缓存按它命中，同一首歌重复播放
    // （token 每次都换新、直链签名也可能变）不再重新下载转码
    const token = await api.onlineProxyRegister(url, [], key)
    return { src: proxyRemoteUrl(token), url, quality, token }
  }

  /** 搜索结果封面 URL → 代理 token（cover://online/{token}），同 URL 复用 */
  async function coverToken(picUrl: string): Promise<string | null> {
    if (!picUrl) return null
    const hit = coverTokens.get(picUrl)
    if (hit) return hit
    try {
      const token = await api.onlineProxyRegister(picUrl, [])
      coverTokens.set(picUrl, token)
      return token
    } catch {
      return null
    }
  }

  function coverSrc(token: string | null | undefined): string | null {
    return token ? onlineCoverUrl(token) : null
  }

  function extFromUrl(url: string): string {
    try {
      const path = new URL(url).pathname
      const m = /\.(\w{2,5})$/.exec(path)
      if (m) {
        const e = m[1].toLowerCase()
        if (['mp3', 'flac', 'm4a', 'aac', 'ogg', 'opus', 'wav', 'ape', 'wma'].includes(e)) return e
      }
    } catch {
      /* ignore */
    }
    return 'mp3'
  }

  /** 切歌后释放旧的代理 token（防注册表无限增长） */
  function releaseToken(token: string | null | undefined) {
    if (token) api.onlineProxyRelease(token).catch(() => {})
  }

  // 脚本启停/导入/删除后的重载由调用方（设置页）触发；这里监听 enabled 集合变化兜底
  watch(enabledScripts, () => {
    if (!worker) void startWorker()
  })

  return {
    scripts,
    enabledScripts,
    hasReadySource,
    platformSupport,
    statusByScript,
    sourcesByScript,
    init,
    reload,
    resolveMusicUrl,
    resolveLyric,
    trackSrc,
    downloadDir,
    downloadUseDefault,
    setDownloadDir,
    setDownloadUseDefault,
    tagWriteYear,
    tagWriteAlbum,
    tagWriteLyric,
    tagWriteExternalLrc,
    setTagPref,
    searchKeyword,
    searchPlatforms,
    searchResults,
    searchErrors,
    searchRunning,
    searchPerformed,
    downloadingKeys,
    searchOnline,
    coverToken,
    coverSrc,
    extFromUrl,
    releaseToken,
    pickQuality,
    qualitysFor,
    SUPPORT_QUALITYS,
  }
})
