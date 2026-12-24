/**
 * 主窗口全屏（效果对齐浏览器 F11）：播放页顶栏按钮切换，状态模块级单例。
 * - Tauri 环境：走窗口 API（Windows/Linux 无边框铺满屏幕，macOS 进入原生全屏）
 * - 纯 vite 浏览器调试（非 Tauri）：降级为 DOM Fullscreen API
 * 全屏状态由窗口尺寸变化事件同步，系统侧触发的全屏/退出全屏（如 macOS 快捷键）也能反映到图标。
 */
import { ref } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { IS_TAURI } from '@/utils/platform'

/** 主窗口当前是否处于全屏 */
export const isFullscreen = ref(false)

let started = false
let pending = false

async function sync() {
  if (!IS_TAURI) {
    isFullscreen.value = !!document.fullscreenElement
    return
  }
  try {
    isFullscreen.value = await getCurrentWindow().isFullscreen()
  } catch {
    /* 窗口销毁等场景忽略 */
  }
}

function ensureInit() {
  if (started) return
  started = true
  if (IS_TAURI) {
    const appWindow = getCurrentWindow()
    void sync()
    // 全屏切换必然伴随窗口尺寸变化（监听随应用生命周期常驻，不解除）
    void appWindow.onResized(() => void sync())
  } else {
    document.addEventListener('fullscreenchange', () => void sync())
  }
}

/** 进入全屏 */
export async function enterFullscreen() {
  ensureInit()
  let ok = true
  try {
    if (IS_TAURI) await getCurrentWindow().setFullscreen(true)
    else await document.documentElement.requestFullscreen()
  } catch {
    ok = false // 权限缺失或平台不支持时保持原状
  }
  // setFullscreen 在 macOS 是异步动画：先按目标值落位，尺寸变化事件再纠偏
  if (ok) isFullscreen.value = true
  void sync()
}

/** 退出全屏 */
export async function exitFullscreen() {
  ensureInit()
  let ok = true
  try {
    if (IS_TAURI) await getCurrentWindow().setFullscreen(false)
    else if (document.fullscreenElement) await document.exitFullscreen()
  } catch {
    ok = false
  }
  if (ok) isFullscreen.value = false
  void sync()
}

/** 切换全屏（并发点击合并：等待上一次切换完成） */
export async function toggleFullscreen() {
  if (pending) return
  pending = true
  try {
    if (isFullscreen.value) await exitFullscreen()
    else await enterFullscreen()
  } finally {
    pending = false
  }
}

export function useFullscreen() {
  ensureInit()
  return { isFullscreen, enterFullscreen, exitFullscreen, toggleFullscreen }
}
