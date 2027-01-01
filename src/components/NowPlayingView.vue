<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import gsap from 'gsap'
import { AltArrowDownIcon as ChevronDown } from '@solar-icons/vue/linear/alt-arrow-down'
import { TuningIcon as Tuning } from '@solar-icons/vue/linear/tuning'
import { FullScreenSquareIcon as Fullscreen } from '@solar-icons/vue/linear/full-screen-square'
import { QuitFullScreenSquareIcon as ExitFullscreen } from '@solar-icons/vue/linear/quit-full-screen-square'
import { DocumentTextIcon as LyricsIcon } from '@solar-icons/vue/linear/document-text'
import { GalleryIcon as CoverIcon } from '@solar-icons/vue/linear/gallery'
import { usePlayerStore } from '@/stores/player'
import { useAmbient } from '@/composables/useAmbient'
import { useNowPlayingStyle } from '@/composables/useNowPlayingStyle'
import { reduceMotion } from '@/composables/useMotionPrefs'
import { openSettingsDialog } from '@/composables/useSettingsDialog'
import { useFullscreen } from '@/composables/useFullscreen'
import { IS_MAC } from '@/utils/platform'
import { useI18n } from 'vue-i18n'
import WindowControls from '@/components/WindowControls.vue'
import TrafficLights from '@/components/TrafficLights.vue'
import NpSideLayout from '@/components/NpSideLayout.vue'
import NpStackedLayout from '@/components/NpStackedLayout.vue'
import NpResearchDialog from '@/components/NpResearchDialog.vue'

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

/** 重搜歌词/封面：打开搜索结果弹窗，预览并确认后再替换当前歌词/封面（不直接覆盖） */
const researchOpen = ref(false)
const researchMode = ref<'lyrics' | 'cover'>('lyrics')
function researchLyrics() {
  if (!player.current) return
  researchMode.value = 'lyrics'
  researchOpen.value = true
}
function researchCover() {
  if (!player.current) return
  researchMode.value = 'cover'
  researchOpen.value = true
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
        <!-- 重新搜索歌词 / 封面：打开搜索结果弹窗，预览确认后再替换当前歌词/封面 -->
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-white/70"
          :disabled="!player.current"
          v-tooltip="$t('nowPlaying.researchLyrics')"
          @click="researchLyrics"
        >
          <LyricsIcon class="h-5 w-5" />
        </button>
        <button
          class="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white/70 transition hover:bg-white/10 hover:text-white disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-white/70"
          :disabled="!player.current"
          v-tooltip="$t('nowPlaying.researchCover')"
          @click="researchCover"
        >
          <CoverIcon class="h-5 w-5" />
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

    <!-- 重搜歌词 / 封面：搜索结果 + 预览 + 确认替换 -->
    <NpResearchDialog :open="researchOpen" :mode="researchMode" @close="researchOpen = false" />
  </div>
</template>
