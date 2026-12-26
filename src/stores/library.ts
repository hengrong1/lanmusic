import { computed, ref, watch } from 'vue'
import { defineStore } from 'pinia'
import { listen } from '@tauri-apps/api/event'
import type {
  LibraryStats,
  Page,
  Playlist,
  ScanDone,
  ScanProgress,
  Source,
  Track,
  TrackQuery,
} from '@/types'
import { isOnlineTrack } from '@/types'
import { api } from '@/api/commands'
import { toast } from '@/composables/useToast'
import { t as tr } from '@/i18n/translate'
import { usePlayerStore } from '@/stores/player'
import { errorText } from '@/i18n/error'

export const useLibraryStore = defineStore('library', () => {
  const sources = ref<Source[]>([])
  const stats = ref<LibraryStats>({ tracks: 0, albums: 0, artists: 0, favorites: 0 })
  const scanProgress = ref<Record<number, ScanProgress>>({})
  const playlists = ref<Playlist[]>([])

  // 排序条件持久化：刷新后保持上次的排序
  const savedSort = localStorage.getItem('lm.sort')
  const query = ref<Required<Pick<TrackQuery, 'view' | 'sort' | 'page' | 'pageSize'>> & {
    refId?: number
    search?: string
  }>({ view: 'all', sort: savedSort || 'title', page: 0, pageSize: 200 })
  watch(
    () => query.value.sort,
    (s) => {
      // 'recent' 是最近播放页的临时排序，不写入存档
      if (s !== 'recent') localStorage.setItem('lm.sort', s)
    },
  )

  // 当前曲目视图（全部/专辑/艺人/搜索共用）
  const trackPage = ref<Page<Track>>({ total: 0, items: [] })
  const loading = ref(false)

  const hasSource = computed(() => sources.value.length > 0)

  /** 是否有来源正在扫描（scan:done / scan:error 都会移除对应条目） */
  const scanning = computed(() => Object.keys(scanProgress.value).length > 0)

  async function loadSources() {
    sources.value = await api.listSources()
  }
  async function loadStats() {
    stats.value = await api.libraryStats()
  }

  /** 当前列表请求序号：慢回包直接丢弃，防止旧查询结果覆盖新查询 */
  let trackReq = 0
  /** 语义查询标识（不含 page）：用于识别「同一查询」不重复加载，保留已翻页数据 */
  const trackQueryKey = (q: { view: string; refId?: number; search?: string; sort: string }) =>
    JSON.stringify([q.view, q.refId ?? null, q.search ?? '', q.sort])
  /** 最近一次成功加载（首屏/刷新）对应的查询标识；null = 还没加载过 */
  let loadedTrackKey: string | null = null
  /**
   * 曲目列表查询快照（按语义查询 key，最多 6 个）：切换视图（全部歌曲 ↔ 专辑详情等）时
   * 把当前已加载的多页列表存下来；返回同一路由时直接还原，不重查第一页——
   * 否则列表被截短到 200 首，浏览器会把 scrollTop 钳到第一页底部（返回位置不对）。
   * 外部刷新（扫描完成、移除歌曲、排序重载等）会清空缓存，确保数据不过期。
   */
  const trackCache = new Map<string, { items: Track[]; total: number; page: number }>()
  const TRACK_CACHE_MAX = 6
  function cacheCurrentQuery() {
    const key = trackQueryKey(query.value)
    if (!loadedTrackKey || key !== loadedTrackKey) return
    trackCache.delete(key) // LRU：重新插入排到末尾
    trackCache.set(key, { items: trackPage.value.items, total: trackPage.value.total, page: query.value.page })
    while (trackCache.size > TRACK_CACHE_MAX) {
      const oldest = trackCache.keys().next().value
      if (oldest === undefined) break
      trackCache.delete(oldest)
    }
  }
  async function loadTracks(append = false, keepCache = false) {
    // 外部整表刷新（扫描/移除/设置变更）后旧查询快照不再可信，清掉
    if (!append && !keepCache) trackCache.clear()
    const my = ++trackReq
    // 非追加（整表刷新）一律回到第一页：扫描/改来源后会直接调用本方法，
    // 而页码可能还停在上次 loadMore 翻到的页，只加载那一页会让列表缺一大截
    if (!append) query.value.page = 0
    // append 翻页把页号带进请求：期间若 setQuery 重置了 page，旧页回包不再拼接到新查询下
    const reqPage = query.value.page
    const reqKey = trackQueryKey(query.value)
    loading.value = true
    try {
      const page = await api.queryTracks({ ...query.value })
      if (my !== trackReq || reqPage !== query.value.page) return
      if (append) {
        trackPage.value = {
          total: page.total,
          items: [...trackPage.value.items, ...page.items],
        }
      } else {
        trackPage.value = page
        loadedTrackKey = reqKey
      }
    } catch (e) {
      // 查询失败（DB 锁/损坏等）：保留旧列表，明确提示而不是静默吞掉产生 unhandled rejection
      if (my === trackReq) toast(tr('toast.loadTracksFailed', { error: errorText(e) }), 'error')
    } finally {
      if (my === trackReq) loading.value = false
    }
  }

  function setQuery(patch: Partial<TrackQuery>) {
    const next: typeof query.value = {
      ...query.value,
      ...patch,
      // 切到非专辑/艺人视图时清掉上一个视图残留的 refId，避免查询标识/过滤条件串味
      refId:
        patch.view && patch.view !== 'album' && patch.view !== 'artist'
          ? undefined
          : (patch.refId ?? query.value.refId),
      page: patch.page ?? 0,
      search: patch.search ?? (patch.view ? undefined : query.value.search),
    }
    const curKey = trackQueryKey(query.value)
    const nextKey = trackQueryKey(next)
    if (nextKey === curKey) {
      // 同一查询（如返回视图时 onMounted syncQuery 再次调用）：保留已加载的多页数据与滚动位置，
      // 不重置回第一页——否则返回后列表被截短，浏览器会把 scrollTop 钳到第一页底部
      if (loadedTrackKey === nextKey) return
      query.value = next
      void loadTracks(false, true)
      return
    }
    // 切换查询：先把当前已加载页记入快照，随后切回时直接还原
    cacheCurrentQuery()
    const cached = trackCache.get(nextKey)
    if (cached) {
      trackReq++ // 取消在途请求：旧查询回包不得覆盖还原出的快照
      loading.value = false
      query.value = { ...next, page: cached.page }
      trackPage.value = { total: cached.total, items: cached.items }
      loadedTrackKey = nextKey
      return
    }
    query.value = next
    void loadTracks(false, true)
  }

  async function loadMore() {
    if (loading.value) return // 请求在途时忽略追加触发（虚拟列表在底部区域会连续上报 nearEnd）
    if (trackPage.value.items.length >= trackPage.value.total) return
    query.value.page++
    await loadTracks(true)
  }

  /**
   * 「定位正在播放」：依次翻页直到找到指定曲目（排序/过滤后可能只加载了第一页）。
   * 返回其在已加载列表中的索引；翻完所有页仍没有则返回 -1（该曲目不在当前视图的数据集里）。
   * 结束时保持 store 状态自洽（page = 最后加载的页，items = 已加载的全部页），
   * 与 loadMore 的约定一致；后续 loadMore 会继续追加下一页。
   */
  async function indexOfTrack(id: number): Promise<number> {
    // 回到第一页重查，保证从头部顺序翻页（排序后 page 可能停在别处）
    query.value = { ...query.value, page: 0 }
    await loadTracks()
    let idx = trackPage.value.items.findIndex((t) => t.id === id)
    let guard = 0
    while (idx < 0 && trackPage.value.items.length < trackPage.value.total && guard++ < 200) {
      query.value.page++
      await loadTracks(true)
      idx = trackPage.value.items.findIndex((t) => t.id === id)
    }
    return idx
  }

  /**
   * 添加来源成功后先占一个「扫描中」占位：后台扫描要过一会儿才会发出首个进度事件，
   * 这个空窗里列表是空的，不占位会闪现语义错误的空状态（「没有找到匹配的歌曲」）。
   * 占位会被 scan:progress 刷新、scan:done / scan:error 移除。
   */
  function markScanning(src: Source) {
    scanProgress.value = {
      ...scanProgress.value,
      [src.id]: { sourceId: src.id, phase: 'enumerate', done: 0, total: 0, current: '' },
    }
  }

  async function addFolder(path: string) {
    const src = await api.addLocalSource(path)
    markScanning(src)
    await Promise.all([loadSources(), loadStats()])
  }

  async function addWebDav(url: string, username: string, password: string, name?: string) {
    const src = await api.webdavAddSource(url, username, password, name)
    markScanning(src)
    await Promise.all([loadSources(), loadStats()])
  }

  async function removeSource(id: number) {
    await api.removeSource(id)
    await Promise.all([loadSources(), loadStats(), loadTracks()])
    // 移除来源后，检查当前播放的歌曲是否还存在（可能被级联删除）
    const player = usePlayerStore()
    if (player.current && !isOnlineTrack(player.current)) {
      const stillExists = await api.getTrack(player.current.id).catch(() => null)
      if (!stillExists) {
        player.clearQueue()
      }
    }
  }

  async function rescan(id: number, mode: 'auto' | 'full' = 'auto') {
    await api.rescanSource(id, mode)
  }

  async function setFastImport(id: number, enabled: boolean) {
    await api.setSourceFastImport(id, enabled)
    await loadSources()
  }

  async function setScanSubdirs(id: number, enabled: boolean) {
    await api.setSourceScanSubdirs(id, enabled)
    await loadSources()
  }

  // ---------- 歌单 ----------
  async function loadPlaylists() {
    playlists.value = await api.playlistList()
  }
  async function createPlaylist(name: string) {
    const p = await api.playlistCreate(name)
    await loadPlaylists()
    return p
  }
  async function renamePlaylist(id: number, name: string) {
    await api.playlistRename(id, name)
    await loadPlaylists()
  }
  async function setPlaylistDescription(id: number, description: string) {
    await api.playlistSetDescription(id, description)
    await loadPlaylists()
  }
  async function deletePlaylist(id: number) {
    await api.playlistDelete(id)
    await loadPlaylists()
  }
  async function addToPlaylist(playlistId: number, trackIds: number[]) {
    const added = await api.playlistAddTracks(playlistId, trackIds)
    await loadPlaylists()
    toast(added > 0 ? tr('toast.addedToPlaylistCount', { count: added }) : tr('toast.allAlreadyInPlaylist'))
    return added
  }
  async function removeFromPlaylist(playlistId: number, trackId: number) {
    await api.playlistRemoveTrack(playlistId, trackId)
    await loadPlaylists()
  }
  async function removeTracksFromPlaylist(playlistId: number, trackIds: number[]) {
    await api.playlistRemoveTracks(playlistId, trackIds)
    await loadPlaylists()
  }
  async function reorderPlaylist(playlistId: number, trackIds: number[]) {
    await api.playlistReorder(playlistId, trackIds)
    await loadPlaylists()
  }

  /** App 启动时调用：注册事件 + 首次加载 */
  async function init() {
    await listen<ScanProgress>('scan:progress', (e) => {
      scanProgress.value = { ...scanProgress.value, [e.payload.sourceId]: e.payload }
    })

    await listen<ScanDone>('scan:done', async (e) => {
      const { [e.payload.sourceId]: _removed, ...rest } = scanProgress.value
      scanProgress.value = rest
      await Promise.all([loadSources(), loadStats()])
      if (!query.value.search) void loadTracks()
      const parts = [
        tr('toast.scanAdded', { count: e.payload.added }),
        tr('toast.scanUpdated', { count: e.payload.updated }),
      ]
      if (e.payload.removed) parts.push(tr('toast.scanRemoved', { count: e.payload.removed }))
      toast(
        tr('toast.scanDone', {
          time: (e.payload.ms / 1000).toFixed(1),
          detail: parts.join(tr('common.listSep')),
        }),
      )
    })

    await listen<{ sourceId: number; message: string }>('scan:error', (e) => {
      const { [e.payload.sourceId]: _removed, ...rest } = scanProgress.value
      scanProgress.value = rest
      toast(tr('toast.scanFailedDetail', { message: errorText(e.payload.message) }), 'error')
    })

    await Promise.all([loadSources(), loadStats(), loadTracks(), loadPlaylists()])
  }

  return {
    sources,
    stats,
    scanProgress,
    playlists,
    trackPage,
    loading,
    query,
    hasSource,
    scanning,
    loadSources,
    loadStats,
    loadTracks,
    setQuery,
    loadMore,
    indexOfTrack,
    addFolder,
    addWebDav,
    removeSource,
    rescan,
    setFastImport,
    setScanSubdirs,
    loadPlaylists,
    createPlaylist,
    renamePlaylist,
    setPlaylistDescription,
    deletePlaylist,
    addToPlaylist,
    removeFromPlaylist,
    removeTracksFromPlaylist,
    reorderPlaylist,
    init,
  }
})
