<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import gsap from 'gsap'
import { AltArrowDownIcon as ChevronDown } from '@solar-icons/vue/linear/alt-arrow-down'
import { TuningIcon as Tuning } from '@solar-icons/vue/linear/tuning'
import { FullScreenSquareIcon as Fullscreen } from '@solar-icons/vue/linear/full-screen-square'
import { QuitFullScreenSquareIcon as ExitFullscreen } from '@solar-icons/vue/linear/quit-full-screen-square'
import { DocumentTextIcon as LyricsIcon } from '@solar-icons/vue/linear/document-text'
import { GalleryIcon as CoverIcon } from '@solar-icons/vue/linear/gallery'
import { RefreshIcon as Spinner } from '@solar-icons/vue/linear/refresh'
import { usePlayerStore } from '@/stores/player'
import { useAmbient } from '@/composables/useAmbient'
import { useNowPlayingStyle } from '@/composables/useNowPlayingStyle'
import { reduceMotion } from '@/composables/useMotionPrefs'
import { openSettingsDialog } from '@/composables/useSettingsDialog'
import { useFullscreen } from '@/composables/useFullscreen'
import { toast } from '@/composables/useToast'
import { errorText } from '@/i18n/error'
import { IS_MAC } from '@/utils/platform'
import { useI18n } from 'vue-i18n'
import WindowControls from '@/components/WindowControls.vue'
import TrafficLights from '@/components/TrafficLights.vue'
import NpSideLayout from '@/components/NpSideLayout.vue'
import NpStackedLayout from '@/components/NpStackedLayout.vue'

const emit = defineEmits<{ close: [] }>()
const props = defineProps<{ focusHidden?: boolean }>()
const { t: tr } = useI18n()
const player = usePlayerStore()

const headerEl = ref<HTMLElement | null>(null)
/** 专注模式：顶部控制栏上滑隐藏 / 鼠标移动时滑回 */
watch(
  () => props.focusHidden,
  (hidden, prev) => {
    if (prev === undefined) return // 初始渲染不做动画
    if (!headerEl.value) return
    gsap.to(headerEl.value, {
      yPercent: hidden ? -100 : 0,
      duration: reduceMotion.value ? 0 : 0.45,
      ease: 'power3.out',
      overwrite: 'auto',
    })
  },
)

// ---- 环境色：跟随专辑封面主色（提取结果全局共享，播放条/封面组件读取；页面背景由 App 渲染）----
const { setAlbum } = useAmbient()
watch(() => player.current?.albumId, (id) => void setAlbum(id), { immediate: true })

const collapseTip = computed(() => `${tr('player.collapseNowPlaying')} (Esc)`)

/** 均衡器快捷钮：直接弹出均衡器弹窗（不离开播放页、不跳转设置页） */
function goEqSettings() {
  openSettingsDialog('audio')
}

/** 重新搜索歌词：在线曲目重走歌词搜索链（kg 内置 KRC 优先），本地曲目重读歌词文件；
 *  结果用 keyed toast 原地反馈（找到 / 未找到）。歌词加载态由 player.lyricsLoading 驱动 */
async function researchLyrics() {
  if (!player.current || player.lyricsLoading) return
  const ok = await player.refreshLyrics()
  if (!player.current) return
  toast(
    ok ? tr('nowPlaying.lyricsRefreshed') : tr('nowPlaying.lyricsNotFound'),
    ok ? 'info' : 'error',
    'np-lyrics-refresh',
  )
}

/** 重新搜索封面：在线曲目重拉封面（换 token 破缓存），本地清专辑封面缓存重提取；
 *  本地成功后同步重提环境色（封面主色可能已变） */
const coverRefreshing = ref(false)
async function researchCover() {
  if (!player.current || coverRefreshing.value) return
  coverRefreshing.value = true
  try {
    const ok = await player.refreshCover()
    if (player.current) {
      const albumId = player.current.albumId
      if (ok && albumId != null) void setAlbum(albumId, true)
      toast(
        ok ? tr('nowPlaying.coverRefreshed') : tr('nowPlaying.coverNotFound'),
        ok ? 'info' : 'error',
        'np-cover-refresh',
      )
    }
  } catch (e) {
    toast(errorText(e), 'error', 'np-cover-refresh')
  } finally {
    coverRefreshing.value = false
  }
}

/** 全屏切换（类似浏览器 F11）：图标随全屏状态在「进入/退出」间切换 */
const { isFullscreen, toggleFullscreen, exitFullscreen } = useFullscreen()
// 全屏属于播放页：收起播放页（组件卸载）时一并退出，避免全屏状态残留到其它页面
onUnmounted(() => {
  if (isFullscreen.value) void exitFullscreen()
})

// ---- 布局切换：装扮面板选中的预设映射到 stage 组件 ----
const npStyle = useNowPlayingStyle()
const stage = computed(() => (npStyle.value === 'stacked' ? NpStackedLayout : NpSideLayout))
</script>

<template>
  <!-- 控制按钮在常驻播放条上；顶栏为自定义标题栏（拖拽 + 窗口控制按钮），页面背景（环境渐变）由 App 渲染，这里保持透明 -->
  <div class="pointer-events-auto flex h-full w-full flex-col">
    <header
      ref="headerEl"
      data-tauri-drag-region
      class="np-fade flex h-14 shrink-0 items-center justify-between pl-4"
      :class="IS_MAC ? 'pr-3' : 'pr-0'"
    >
      <!-- 左：macOS 自绘红绿灯 + 收起播放页；右：均衡器快捷钮 + 全屏钮 + Windows/Linux 窗口控制（其余空白仍为拖拽区） -->
      <div class="flex h-full items-center gap-1">
        <TrafficLights v-if="IS_MAC" />
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white"
          v-tooltip="collapseTip"
          @click="emit('close')"
        >
          <ChevronDown class="h-5 w-5" />
        </button>
      </div>
      <div class="flex h-full items-center gap-1">
        <!-- 重新搜索歌词 / 封面：手动重试当前曲目的在线歌词与封面 -->
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-white/70"
          :disabled="!player.current || player.lyricsLoading"
          v-tooltip="$t('nowPlaying.researchLyrics')"
          @click="researchLyrics"
        >
          <Spinner v-if="player.lyricsLoading" class="h-5 w-5 animate-spin" />
          <LyricsIcon v-else class="h-5 w-5" />
        </button>
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-white/70"
          :disabled="!player.current || coverRefreshing"
          v-tooltip="$t('nowPlaying.researchCover')"
          @click="researchCover"
        >
          <Spinner v-if="coverRefreshing" class="h-5 w-5 animate-spin" />
          <CoverIcon v-else class="h-5 w-5" />
        </button>
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white"
          v-tooltip="$t('settings.gotoAudio')"
          @click="goEqSettings"
        >
          <Tuning class="h-5 w-5" />
        </button>
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white"
          v-tooltip="isFullscreen ? $t('nowPlaying.exitFullscreen') : $t('nowPlaying.fullscreen')"
          @click="toggleFullscreen"
        >
          <ExitFullscreen v-if="isFullscreen" class="h-5 w-5" />
          <Fullscreen v-else class="h-5 w-5" />
        </button>
        <WindowControls v-if="!IS_MAC" ambient />
      </div>
    </header>

    <!-- 中部舞台：布局由装扮面板的预设决定（即时切换）；布局内点击艺人/专辑跳转后关闭播放页。
         focusHidden 继续下传：布局内歌词列的校准浮条也要随专注模式右滑隐藏 -->
    <component :is="stage" :key="npStyle" :focus-hidden="props.focusHidden" @navigate="emit('close')" />
  </div>
</template>
