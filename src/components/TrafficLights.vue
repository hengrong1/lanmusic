<script setup lang="ts">
/// macOS 自绘红绿灯窗口控制（主窗口原生红绿灯已在 Rust 侧隐藏，见 lib.rs）
/// 对齐原生观感：12px 圆点 + 8px 间距，悬停显现 ×/−/+ 符号，窗口失焦置灰
import { onMounted, onUnmounted, ref } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { IS_TAURI } from '@/utils/platform'

// 纯 vite 浏览器调试（非 Tauri）没有窗口 API：仅渲染静态圆点，交互空操作
const appWindow = IS_TAURI ? getCurrentWindow() : null
const focused = ref(true)
const maximized = ref(false)
let unlistenFocus: (() => void) | undefined
let unlistenResize: (() => void) | undefined

onMounted(async () => {
  if (!appWindow) return
  focused.value = await appWindow.isFocused()
  maximized.value = await appWindow.isMaximized()
  unlistenFocus = await appWindow.onFocusChanged(({ payload }) => (focused.value = payload))
  unlistenResize = await appWindow.onResized(async () => {
    maximized.value = await appWindow.isMaximized()
  })
})
onUnmounted(() => {
  unlistenFocus?.()
  unlistenResize?.()
})
</script>

<template>
  <div class="tl-root flex shrink-0 items-center gap-2" :class="{ 'tl-inactive': !focused }">
    <!-- 关闭（红）：悬停显现 × -->
    <button
      type="button"
      class="tl-btn tl-close"
      :aria-label="$t('common.close')"
      v-tooltip="$t('common.close')"
      @click="appWindow?.close()"
    >
      <svg viewBox="0 0 12 12" class="tl-glyph" aria-hidden="true">
        <path d="M4 4l4 4M8 4L4 8" />
      </svg>
    </button>
    <!-- 最小化（黄）：悬停显现 − -->
    <button
      type="button"
      class="tl-btn tl-min"
      :aria-label="$t('common.minimize')"
      v-tooltip="$t('common.minimize')"
      @click="appWindow?.minimize()"
    >
      <svg viewBox="0 0 12 12" class="tl-glyph" aria-hidden="true">
        <path d="M3.5 6h5" />
      </svg>
    </button>
    <!-- 最大化/还原（绿）：悬停显现 + -->
    <button
      type="button"
      class="tl-btn tl-max"
      :aria-label="maximized ? $t('common.restore') : $t('common.maximize')"
      v-tooltip="maximized ? $t('common.restore') : $t('common.maximize')"
      @click="appWindow?.toggleMaximize()"
    >
      <svg viewBox="0 0 12 12" class="tl-glyph" aria-hidden="true">
        <path d="M6 3.25v5.5M3.25 6h5.5" />
      </svg>
    </button>
  </div>
</template>

<style scoped>
/* 12px 圆点 + 8px 间距（gap-2）对齐 macOS 原生红绿灯；
   伪元素把 12px 圆点扩成 20×20 点击热区（相邻圆点中心距正好 20，不重叠） */
.tl-btn {
  position: relative;
  display: flex;
  height: 12px;
  width: 12px;
  cursor: default;
  align-items: center;
  justify-content: center;
  border-radius: 9999px;
  box-shadow: inset 0 0 0 0.5px rgba(0, 0, 0, 0.15);
  transition:
    filter 0.15s,
    background-color 0.2s;
}
.tl-btn::before {
  content: '';
  position: absolute;
  inset: -4px;
}
.tl-close {
  background: #ff5f57;
}
.tl-min {
  background: #febc2e;
}
.tl-max {
  background: #28c840;
}
.tl-btn:hover {
  filter: brightness(0.9);
}
.tl-glyph {
  height: 12px;
  width: 12px;
  fill: none;
  stroke: rgba(0, 0, 0, 0.55);
  stroke-width: 1.5;
  stroke-linecap: round;
  stroke-linejoin: round;
  opacity: 0;
  pointer-events: none;
  transition: opacity 0.12s;
}
.tl-btn:hover .tl-glyph {
  opacity: 1;
}
/* 窗口失焦：圆点置灰（对齐原生），不显示悬停符号 */
.tl-inactive .tl-btn {
  background: #d1d1d3;
  box-shadow: none;
}
:global(.dark) .tl-inactive .tl-btn {
  background: #4c4c4e;
}
.tl-inactive .tl-btn:hover {
  filter: none;
}
.tl-inactive .tl-btn:hover .tl-glyph {
  opacity: 0;
}
</style>
