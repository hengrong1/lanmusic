import { computed, ref } from 'vue'
import type { NavRoute } from '@/types'

/** 每次启动都从默认视图（全部歌曲）开始，不记忆上次停留的界面 */
const current = ref<NavRoute>({ view: 'tracks' })
const history = ref<NavRoute[]>([])

/** ---- 视图滚动位置记忆（见 useRouteScroll.ts）----
 * 重新进入同一路由（返回上一页 / 侧栏或快捷入口切回）时恢复离开时的位置：
 * 按「路由 key + 容器后缀」存取（同一路由下可能有多个滚动容器，如文件夹视图
 * 的子目录列表 + 歌曲表）。首次进入的路由没有记录，自然从顶部开始。 */
const scrollPositions = new Map<string, number>()

/** 路由的稳定字符串 key（只含语义字段，与属性插入顺序无关） */
export function routeKeyOf(r: NavRoute): string {
  return [
    r.view,
    r.albumId ?? '',
    r.artistId ?? '',
    r.playlistId ?? '',
    r.search ?? '',
    r.recent ? 1 : 0,
    r.favorites ? 1 : 0,
    r.folderPath ?? '',
    r.folderSourceId ?? '',
    r.section ?? '',
  ].join('\u0001')
}

export function currentRouteKey(): string {
  return routeKeyOf(current.value)
}

export function rememberRouteScroll(key: string, top: number) {
  scrollPositions.set(key, Math.max(0, top))
}

/** containerKey 形如 `${routeKey}::${suffix}`；有离开时记录的位置就恢复 */
export function consumeRouteScrollRestore(containerKey: string): number | null {
  return scrollPositions.get(containerKey) ?? null
}

export function useNav() {
  /** 路由是否实质相同：仅比较关键参数（view + 各 id + 标记），忽略显示用的 title/name */
  function sameRoute(a: NavRoute, b: NavRoute): boolean {
    return (
      a.view === b.view &&
      a.albumId === b.albumId &&
      a.artistId === b.artistId &&
      a.playlistId === b.playlistId &&
      a.search === b.search &&
      a.recent === b.recent &&
      a.favorites === b.favorites &&
      a.folderPath === b.folderPath &&
      a.folderSourceId === b.folderSourceId &&
      a.section === b.section
    )
  }

  function go(route: NavRoute) {
    // 设置页内跳转（侧栏/顶栏/托盘入口，或搜索框/播放页/桌面歌词三个快捷钮换分区）
    // 一律原地替换、不压栈：返回键一次离开设置回到先前的页面。否则 sameRoute 因
    // section 不同而放行压栈，连点几个快捷钮会在返回栈里堆
    // settings/search → settings/audio → settings/lyrics，返回连环弹设置页
    // （2026-10-12 实录：用户连点后「点击返回还是在设置画面」）
    if (route.view === 'settings' && current.value.view === 'settings') {
      current.value = { ...route }
      return
    }
    // 目标与当前路由相同（如艺人页内再次点击同一艺人）：不重复压栈，
    // 否则返回键会连续弹出相同页面，看起来“返回不生效”
    if (!sameRoute(route, current.value)) {
      history.value.push({ ...current.value })
      if (history.value.length > 50) history.value.shift()
    }
    current.value = { ...route }
  }

  /** 用于搜索框输入：若已在搜索页则原地替换，避免堆叠历史 */
  function replaceSearch(q: string) {
    const r: NavRoute = { view: 'tracks', search: q || undefined }
    if (current.value.view === 'tracks' && current.value.search) {
      current.value = r
    } else if (q) {
      go(r)
    }
  }

  function back() {
    const prev = history.value.pop()
    if (!prev) return
    current.value = prev
  }

  return { current, go, replaceSearch, back, canBack: computed(() => history.value.length > 0) }
}
