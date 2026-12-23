/**
 * 视图滚动位置记忆：重新进入同一路由（返回上一页 / 侧栏切回）时恢复离开时的滚动位置。
 *
 * 视图组件随路由 key 卸载重建（App.vue 的 :key="viewKey"），DOM 滚动条会清零。
 * 这里在滚动过程中把 scrollTop 记入模块级 Map（按路由 key + 容器后缀），
 * 重新挂载后等内容撑开再写回 scrollTop；首次进入的路由没有记录，从顶部开始。
 *
 * 几个坑（2026-12-23 实测）：
 * 1. 路由切走后旧视图还要经历 160ms 的 Transition leave 才卸载。期间旧视图的
 *    route watcher 已按新路由重新加载数据，列表被换成新数据（可能更短）→ 浏览器把
 *    scrollTop 钳到 0 并触发 scroll 事件。所以「路由已切走」的旧视图一律不再落账，
 *    保留离开前最后一次真实滚动位置。
 * 2. 分页列表（全部歌曲每页 200 首）恢复目标可能超出当前已加载内容的可滚高度：
 *    恢复期间通过 onNeedMore 请求继续翻页，等内容长高再落位；只要高度还在变化就
 *    不超时，长时间不再变化（数据真变少/到底了）才落到最底。
 * 3. 落位后列表可能才被异步刷新替换（例如切回时先渲染旧查询数据、随后数据被换短）
 *    → 浏览器再次钳低 scrollTop。落位后保留一段守护期（RESTORE_GUARD_MS）：高度变矮
 *    就回到等待/翻页状态重新落位；高度够但位置被用户滚走则主动让位，不再强拉。
 */
import { onBeforeUnmount, watch, type Ref } from 'vue'
import {
  consumeRouteScrollRestore,
  currentRouteKey,
  rememberRouteScroll,
} from '@/composables/useNav'

/** 内容停滞多久后放弃等待（ms）：落到能滚到的最底，至少不回到顶部 */
const RESTORE_STALL_MS = 4000
/** 恢复期间请求追加内容的节流间隔（ms） */
const NEED_MORE_INTERVAL_MS = 80
/** 落位后守护多久（ms）：覆盖返回时随后到达的数据替换 */
const RESTORE_GUARD_MS = 1200

export function useRouteScroll(el: Ref<HTMLElement | null>, suffix = 'main', onNeedMore?: () => void) {
  // 实例挂载时的路由 key：卸载时路由可能已变，必须用挂载时捕获的值落账
  const routeKey = currentRouteKey()
  const key = `${routeKey}::${suffix}`
  const target = consumeRouteScrollRestore(key)

  let bound: HTMLElement | null = null
  let raf = 0
  let restoring = target != null && target > 0
  /** 路由已切走（离开动画中）：旧视图不再覆盖已记下的滚动位置 */
  const leftRoute = () => currentRouteKey() !== routeKey

  function remember(node: HTMLElement) {
    if (leftRoute()) return
    rememberRouteScroll(key, node.scrollTop)
  }
  function onScroll() {
    if (bound) remember(bound)
  }
  function stopRestore() {
    restoring = false
    if (raf) {
      cancelAnimationFrame(raf)
      raf = 0
    }
  }
  /** 鼠标滚轮 / 触摸 / 拖滚动条：用户主动操作时放弃恢复，避免抢滚动 */
  function onUserInteract() {
    stopRestore()
  }

  function startRestore(node: HTMLElement) {
    let lastMax = -1
    let lastProgressAt = performance.now()
    let lastAskAt = 0
    /** 首次落位时间（0 = 尚未落位，或数据替换后高度变矮被钳位、需重新落位） */
    let appliedAt = 0
    const tick = () => {
      if (!restoring || bound !== node) return
      const now = performance.now()
      const max = node.scrollHeight - node.clientHeight
      if (max !== lastMax) {
        lastMax = max
        lastProgressAt = now
      }
      if (max >= target! - 1) {
        if (appliedAt === 0) {
          node.scrollTop = target!
          appliedAt = now
        } else if (Math.abs(node.scrollTop - target!) > 2) {
          // 高度够但位置被别人改了（用户滚动 / 视图内程序滚动）：让位，不再强拉
          stopRestore()
          return
        } else if (now - appliedAt > RESTORE_GUARD_MS) {
          // 守护期结束：列表高度稳定，结束恢复
          stopRestore()
          return
        }
        raf = requestAnimationFrame(tick)
        return
      }
      // 高度不够（内容加载中，或落位后数据被换短把 scrollTop 钳低）：继续等待并请求翻页
      appliedAt = 0
      if (now - lastProgressAt > RESTORE_STALL_MS) {
        // 内容不再增长且仍够不到目标（数据真变少/已到末页）：落到最底
        if (max > 0) node.scrollTop = max
        stopRestore()
        return
      }
      if (onNeedMore && now - lastAskAt > NEED_MORE_INTERVAL_MS) {
        lastAskAt = now
        onNeedMore()
      }
      raf = requestAnimationFrame(tick)
    }
    raf = requestAnimationFrame(tick)
  }

  // watch 而不是 onMounted：容器可能由 v-if 异步出现（文件夹子目录列表 / 统计内容区）
  watch(
    el,
    (node) => {
      if (bound) {
        remember(bound)
        bound.removeEventListener('scroll', onScroll)
        bound.removeEventListener('wheel', onUserInteract)
        bound.removeEventListener('touchstart', onUserInteract)
        bound.removeEventListener('pointerdown', onUserInteract)
      }
      bound = node
      if (!node) return
      node.addEventListener('scroll', onScroll, { passive: true })
      if (restoring) {
        node.addEventListener('wheel', onUserInteract, { passive: true })
        node.addEventListener('touchstart', onUserInteract, { passive: true })
        node.addEventListener('pointerdown', onUserInteract, { passive: true })
        startRestore(node)
      }
    },
    { immediate: true, flush: 'post' },
  )

  onBeforeUnmount(() => {
    stopRestore()
    if (bound) {
      remember(bound)
      bound.removeEventListener('scroll', onScroll)
      bound.removeEventListener('wheel', onUserInteract)
      bound.removeEventListener('touchstart', onUserInteract)
      bound.removeEventListener('pointerdown', onUserInteract)
      bound = null
    }
  })

  // 外部可在「进入列表时定位播放行」等更高优先级滚动发生时取消本容器的位置恢复
  return {
    cancel: stopRestore,
  }
}
