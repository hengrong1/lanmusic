<script setup lang="ts">
import { computed, ref } from 'vue'
import { isOnlineTrack } from '@/types'
import { useI18n } from 'vue-i18n'
import { BaseSwitch, BaseButton, BaseSlider } from '@/components/ui'
import EqualizerPanel from '@/components/EqualizerPanel.vue'
import { normEnabled, setNormalizeEnabled, setNormalizeGain } from '@/composables/useAudioGraph'
import { useSleepTimer, SLEEP_PRESETS } from '@/composables/useSleepTimer'
import { useMediaControls } from '@/composables/useMediaControls'
import { useNowPlaying, setNowPlayingEnabled } from '@/composables/useNowPlaying'
import {
  MENUBAR_WIDTH_MAX,
  MENUBAR_WIDTH_MIN,
  setMacMenuBar,
  useMacMenuBar,
} from '@/composables/useMacMenuBar'
import { analyzeTrackLoudness } from '@/composables/useLoudness'
import { usePlayerStore } from '@/stores/player'
import { toast } from '@/composables/useToast'
import { t as tr } from '@/i18n/translate'
import { IS_MAC, IS_WIN } from '@/utils/platform'

const { t } = useI18n()
const player = usePlayerStore()
const sleep = useSleepTimer()
const media = useMediaControls()

// ---------- 音量归一化 ----------
const normOn = ref(normEnabled.value)
const analyzing = ref(false)
function onNormToggle(v: boolean) {
  setNormalizeEnabled(v)
  normOn.value = v
}
async function analyzeCurrent() {
  const cur = player.current
  if (!cur) {
    toast(tr('effects.normalizeNoTrack'), 'info')
    return
  }
  if (isOnlineTrack(cur)) {
    toast(tr('effects.normalizeOnlineUnsupported'), 'info')
    return
  }
  analyzing.value = true
  try {
    // 与切歌自动分析共用去重入口：同一曲目并发请求复用同一任务，不重复解码
    const r = await analyzeTrackLoudness(cur.id, cur.duration)
    // 分析耗时（最长 64MB 拉取 + 解码），期间用户可能已切歌：
    // 增益照常记到分析的那首（cur）上，但共享音频图的归一化增益属于
    // 当前曲目，不能把旧曲增益误写到新曲的播放上
    cur.rgTrackGain = r.gainDb
    cur.rgTrackPeak = r.peak
    if (player.current?.id === cur.id) setNormalizeGain(r.gainDb, r.peak)
    toast(tr('effects.normalizeAnalyzed', { db: r.gainDb.toFixed(1) }), 'info')
  } catch (e) {
    toast(tr('effects.normalizeFailed', { msg: String(e) }), 'error')
  } finally {
    analyzing.value = false
  }
}

// ---------- 睡眠定时器 ----------
const sleepRemaining = computed(() => {
  const s = sleep.remaining.value
  if (s <= 0) return ''
  const m = Math.floor(s / 60)
  const sec = s % 60
  return m > 0 ? `${m}:${String(sec).padStart(2, '0')}` : `${sec}s`
})

// ---------- 系统媒体键 ----------
const mediaOn = ref(media.enabled.value)
function onMediaToggle(v: boolean) {
  void media.setEnabled(v)
  mediaOn.value = v
  // 与「系统正在播放」互斥：两者都会响应硬件媒体键，只留一个持有者
  if (v && npOn.value) {
    npOn.value = false
    void setNowPlayingEnabled(false)
    toast(tr('toast.nowPlayingTookOver'), 'info')
  }
}

// ---------- 系统级「正在播放」（SMTC / Now Playing / MPRIS） ----------
const np = useNowPlaying()
const npOn = ref(np.enabled.value)
function onNpToggle(v: boolean) {
  void setNowPlayingEnabled(v)
  npOn.value = v
  if (v && mediaOn.value) {
    void media.setEnabled(false)
    mediaOn.value = false
    toast(tr('toast.mediaKeysTookOver'), 'info')
  }
}

// ---------- macOS：菜单栏歌词 / Touch Bar 歌词（仅在 macOS 渲染本组设置） ----------
const { config: macConfig } = useMacMenuBar()
function onMacIconOnly(v: boolean) {
  setMacMenuBar('iconOnly', v)
}
function onMacWidth(v: number) {
  setMacMenuBar('width', v)
}
function onMacProgress(v: boolean) {
  setMacMenuBar('showProgress', v)
}
function onMacControls(v: boolean) {
  setMacMenuBar('showControls', v)
}
function onMacTouchBar(v: boolean) {
  setMacMenuBar('touchBar', v)
}
</script>

<template>
  <div class="space-y-6 select-none">
    <!-- 均衡器（面板组件与播放页均衡器弹窗共用） -->
    <EqualizerPanel />

    <!-- 音量归一化 -->
    <section>
      <div class="mb-2.5 flex items-center justify-between gap-3">
        <h3 class="text-sm font-semibold text-zinc-800 dark:text-zinc-100">{{ t('effects.normalize') }}</h3>
        <div class="flex shrink-0 items-center gap-1.5 text-xs text-zinc-500">
          {{ t('effects.normalizeEnable') }}
          <BaseSwitch :model-value="normOn" size="sm" @update:model-value="onNormToggle" />
        </div>
      </div>
      <div class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-4 text-sm dark:border-zinc-800 dark:bg-zinc-900">
        <p class="mb-3 text-xs leading-relaxed text-zinc-500">{{ t('effects.normalizeDesc') }}</p>
        <BaseButton size="sm" :loading="analyzing" :disabled="analyzing || !player.current || isOnlineTrack(player.current)" @click="analyzeCurrent">
          {{ t('effects.normalizeAnalyze') }}
        </BaseButton>
      </div>
    </section>

    <!-- 睡眠定时器 -->
    <section>
      <div class="mb-2.5 flex items-center justify-between gap-3">
        <h3 class="text-sm font-semibold text-zinc-800 dark:text-zinc-100">{{ t('effects.sleep') }}</h3>
        <span v-if="sleepRemaining" class="tabular-nums text-xs text-violet-500">
          {{ t('effects.sleepRemaining', { time: sleepRemaining }) }}
        </span>
      </div>
      <div class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-4 text-sm dark:border-zinc-800 dark:bg-zinc-900">
        <div class="flex flex-wrap gap-2">
          <button
            v-for="m in SLEEP_PRESETS"
            :key="m"
            type="button"
            class="cursor-pointer rounded-lg border px-3 py-1.5 text-xs transition-colors"
            :class="
              sleep.mode.value === m
                ? 'border-violet-500 bg-violet-50 text-violet-600 dark:bg-violet-500/10 dark:text-violet-400'
                : 'hover-accent-border border-zinc-200 bg-zinc-50 text-zinc-600 hover:text-violet-600 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-300 dark:hover:text-violet-300'
            "
            @click="sleep.startSleepTimer(m)"
          >
            {{ t('effects.sleepMinutes', { minutes: m }) }}
          </button>
          <button
            type="button"
            class="cursor-pointer rounded-lg border px-3 py-1.5 text-xs transition-colors"
            :class="
              sleep.mode.value === 'endOfTrack'
                ? 'border-violet-500 bg-violet-50 text-violet-600 dark:bg-violet-500/10 dark:text-violet-400'
                : 'hover-accent-border border-zinc-200 bg-zinc-50 text-zinc-600 hover:text-violet-600 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-300 dark:hover:text-violet-300'
            "
            @click="sleep.startSleepTimerEndOfTrack()"
          >
            {{ t('effects.sleepEndOfTrack') }}
          </button>
          <button
            v-if="sleep.mode.value"
            type="button"
            class="hover-accent-border cursor-pointer rounded-lg border border-zinc-200 bg-zinc-50 px-3 py-1.5 text-xs text-zinc-500 transition-colors hover:text-violet-600 dark:border-zinc-700 dark:bg-zinc-800/60 dark:hover:text-violet-300"
            @click="sleep.cancelSleepTimer()"
          >
            {{ t('effects.sleepCancel') }}
          </button>
        </div>
        <p class="mt-3 text-xs text-zinc-400">{{ t('effects.sleepDesc') }}</p>
      </div>
    </section>

    <!-- 系统集成：系统级「正在播放」全平台（Windows SMTC / macOS Now Playing；与全局媒体键热键互斥）；
         Windows 额外提供全局媒体键开关；macOS 另有菜单栏歌词 / Touch Bar 歌词设置。
         均为「开关 + 一句说明」的单行设置，合并一张列表组卡，减少零碎空卡 -->
    <section v-if="IS_WIN || IS_MAC">
      <div
        v-if="IS_WIN"
        class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-1.5 text-sm dark:border-zinc-800 dark:bg-zinc-900"
      >
        <div class="flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60">
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.nowPlaying') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.nowPlayingDesc') }}</p>
          </div>
          <BaseSwitch :model-value="npOn" size="sm" @update:model-value="onNpToggle" />
        </div>
        <div class="mt-0.5 flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60">
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.mediaKeys') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.mediaKeysDesc') }}</p>
          </div>
          <BaseSwitch :model-value="mediaOn" size="sm" @update:model-value="onMediaToggle" />
        </div>
      </div>

      <!-- macOS：系统「正在播放」+ 菜单栏 / Touch Bar 歌词 -->
      <div
        v-else
        class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-1.5 text-sm dark:border-zinc-800 dark:bg-zinc-900"
      >
        <!-- 系统级「正在播放」：与控制中心 / 锁屏 / 外设屏联动；与菜单栏歌词互不冲突 -->
        <div class="flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60">
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.nowPlaying') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.nowPlayingDesc') }}</p>
          </div>
          <BaseSwitch data-testid="mac-now-playing-switch" :model-value="npOn" size="sm" @update:model-value="onNpToggle" />
        </div>
        <!-- 菜单栏仅显示图标 -->
        <div class="flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60">
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.menubarIconOnly') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.menubarIconOnlyDesc') }}</p>
          </div>
          <BaseSwitch :model-value="macConfig.iconOnly" size="sm" @update:model-value="onMacIconOnly" />
        </div>
        <!-- 歌词宽度（135–300px，拖动即时预览） -->
        <div
          v-if="!macConfig.iconOnly"
          class="mt-0.5 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60"
        >
          <div class="flex items-center justify-between gap-3">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.menubarLyricWidth') }}</p>
            <span class="tabular-nums text-xs text-zinc-500 dark:text-zinc-400">{{ macConfig.width }} px</span>
          </div>
          <div class="mt-2.5">
            <BaseSlider
              :model-value="macConfig.width"
              :min="MENUBAR_WIDTH_MIN"
              :max="MENUBAR_WIDTH_MAX"
              :step="1"
              @update:model-value="onMacWidth"
            />
          </div>
        </div>
        <!-- 歌词显示进度 -->
        <div
          v-if="!macConfig.iconOnly"
          class="mt-0.5 flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60"
        >
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.menubarProgress') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.menubarProgressDesc') }}</p>
          </div>
          <BaseSwitch :model-value="macConfig.showProgress" size="sm" @update:model-value="onMacProgress" />
        </div>
        <!-- 悬停显示控制按钮 -->
        <div
          v-if="!macConfig.iconOnly"
          class="mt-0.5 flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60"
        >
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.menubarControls') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.menubarControlsDesc') }}</p>
          </div>
          <BaseSwitch :model-value="macConfig.showControls" size="sm" @update:model-value="onMacControls" />
        </div>
        <!-- Touch Bar 歌词 -->
        <div class="mt-0.5 flex items-center justify-between gap-3 rounded-lg px-3 py-2.5 transition-colors hover:bg-zinc-50 dark:hover:bg-zinc-800/60">
          <div class="min-w-0">
            <p class="text-zinc-700 dark:text-zinc-200">{{ t('effects.touchbarLyrics') }}</p>
            <p class="mt-0.5 text-xs text-zinc-400">{{ t('effects.touchbarLyricsDesc') }}</p>
          </div>
          <BaseSwitch :model-value="macConfig.touchBar" size="sm" @update:model-value="onMacTouchBar" />
        </div>
      </div>
    </section>
  </div>
</template>
