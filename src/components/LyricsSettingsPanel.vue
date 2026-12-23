<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  BaseButtonGroup,
  BaseCheckbox,
  BaseColorPicker,
  BaseSelect,
  BaseSlider,
  BaseSwitch,
} from '@/components/ui'
import type { ButtonGroupItem, SelectOption } from '@/components/ui'
import { useDesktopLyrics } from '@/composables/useDesktopLyrics'
import { useLyricPriority } from '@/composables/useLyricPriority'
import { hexToRgba } from '@/utils/color'

const { t } = useI18n()
const { enabled: dlEnabled, toggle: dlToggle, config: dlConfig } = useDesktopLyrics()
const { lyricPriority, lyricPriorityOptions, onLyricPriorityChange } = useLyricPriority()

const DL_PLAY_PRESETS = ['#a78bfa', '#ffffff', '#22d3ee', '#4ade80', '#f472b6', '#fbbf24']
const DL_PENDING_PRESETS = ['#22d3ee', '#f472b6', '#38bdf8', '#fbbf24', '#a78bfa', '#71717a', '#a1a1aa']

/** 桌面歌词配色方案：每项一对明显不同的色值（播放行 / 未播放行），下拉点选即同时应用 */
const DL_COLOR_SCHEMES: Record<string, { color: string; pendingColor: string }> = {
  violet: { color: '#a78bfa', pendingColor: '#22d3ee' },
  green: { color: '#4ade80', pendingColor: '#f472b6' },
  pink: { color: '#f472b6', pendingColor: '#38bdf8' },
  blue: { color: '#38bdf8', pendingColor: '#fbbf24' },
  gray: { color: '#ffffff', pendingColor: '#71717a' },
  yellow: { color: '#fbbf24', pendingColor: '#a78bfa' },
}
/** 当前配色命中的方案名；两色与所有方案都不匹配时为 custom（手动微调后自动回落） */
const dlPreset = computed(() => {
  const hit = Object.entries(DL_COLOR_SCHEMES).find(
    ([, s]) =>
      s.color.toLowerCase() === dlConfig.value.color.toLowerCase() &&
      s.pendingColor.toLowerCase() === dlConfig.value.pendingColor.toLowerCase(),
  )
  return hit?.[0] ?? 'custom'
})
const dlPresetOptions = computed<SelectOption[]>(() => [
  { value: 'custom', label: t('settings.dlPresetCustom') },
  { value: 'violet', label: t('settings.dlPresetViolet') },
  { value: 'green', label: t('settings.dlPresetGreen') },
  { value: 'pink', label: t('settings.dlPresetPink') },
  { value: 'blue', label: t('settings.dlPresetBlue') },
  { value: 'gray', label: t('settings.dlPresetGray') },
  { value: 'yellow', label: t('settings.dlPresetYellow') },
])
function onDlPresetChange(val: string | number) {
  const scheme = DL_COLOR_SCHEMES[val as string]
  if (!scheme) return
  dlConfig.value.color = scheme.color
  dlConfig.value.pendingColor = scheme.pendingColor
}

// ---- 桌面歌词：行数 / 对齐（分段控件，值为字符串，写入时转回）----
const dlLineItems = computed<ButtonGroupItem[]>(() => [
  { value: '1', label: t('settings.dlLinesSingle') },
  { value: '2', label: t('settings.dlLinesDouble') },
])
const dlAlignItems = computed<ButtonGroupItem[]>(() => [
  { value: 'left', label: t('settings.dlAlignLeft') },
  { value: 'center', label: t('settings.dlAlignCenter') },
  { value: 'right', label: t('settings.dlAlignRight') },
  { value: 'split', label: t('settings.dlAlignSplit') },
])
function onDlLinesChange(val: string) {
  dlConfig.value.lines = Number(val) === 1 ? 1 : 2
  if (dlConfig.value.lines === 1 && dlConfig.value.align === 'split') dlConfig.value.align = 'center'
}
function onDlAlignChange(val: string) {
  dlConfig.value.align = val as typeof dlConfig.value.align
}
const filteredDlAlignItems = computed(() => dlAlignItems.value.filter((o) => o.value !== 'split' || dlConfig.value.lines === 2))

/** 桌面歌词预览：与浮窗完全一致的样式计算（hexToRgba 实现在 utils/color.ts，与歌词浮窗共用） */
const previewBoxStyle = computed(() => ({
  background:
    dlConfig.value.bgOpacity > 0 ? hexToRgba(dlConfig.value.bgColor, dlConfig.value.bgOpacity) : 'transparent',
  boxShadow: dlConfig.value.bgOpacity > 0 ? 'none' : 'inset 0 0 0 1px rgba(0,0,0,0.08)',
}))
const previewShadow = computed(() => {
  if (!dlConfig.value.outline) return 'none'
  return `0 0 2px ${dlConfig.value.outlineColor}, 0 1px 2px ${dlConfig.value.outlineColor}`
})
const previewMainStyle = computed(() => ({
  color: dlConfig.value.color,
  fontSize: `${Math.min(dlConfig.value.fontSize, 28)}px`,
  fontWeight: dlConfig.value.bold ? 700 : 500,
  textShadow: previewShadow.value,
  textAlign: dlConfig.value.align === 'split' ? 'left' : dlConfig.value.align,
}))
const previewPendingStyle = computed(() => ({
  color: dlConfig.value.pendingColor,
  fontSize: `${Math.min(dlConfig.value.fontSize, 28)}px`,
  fontWeight: dlConfig.value.bold ? 700 : 500,
  textShadow: previewShadow.value,
  textAlign: dlConfig.value.align === 'split' ? 'right' : dlConfig.value.align,
}))
/** 预览译文行：与浮窗一致——独立第二行，字号与主行一致、不加粗、降不透明度 */
const previewTransStyle = computed(() => ({
  color: dlConfig.value.color,
  fontSize: `${Math.min(dlConfig.value.fontSize, 28)}px`,
  fontWeight: 500,
  opacity: 0.72,
  textShadow: previewShadow.value,
  textAlign: dlConfig.value.align === 'split' ? 'right' : dlConfig.value.align,
}))
</script>

<template>
  <div class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-4 text-sm dark:border-zinc-800 dark:bg-zinc-900">
    <!-- 歌词来源优先级：并入桌面歌词卡顶部（同属「歌词」，减少零碎小卡） -->
    <div class="flex items-center justify-between gap-3">
      <div class="min-w-0">
        <p class="text-zinc-700 dark:text-zinc-200">{{ t('settings.lyricPriority') }}</p>
        <p class="mt-0.5 text-xs text-zinc-400">{{ t('settings.lyricPriorityDesc') }}</p>
      </div>
      <div class="w-64 shrink-0">
        <BaseSelect
          :model-value="lyricPriority"
          :options="lyricPriorityOptions"
          size="sm"
          @update:model-value="onLyricPriorityChange"
        />
      </div>
    </div>

    <!-- 预览：与浮窗样式一致，随下方设置实时变化 -->
    <div
      class="mt-4 flex min-h-[76px] flex-col justify-center gap-1 rounded-xl px-5 py-3"
      :style="previewBoxStyle"
    >
      <p class="truncate font-bold" :style="previewMainStyle">{{ t('settings.dlPreviewMain') }}</p>
      <p v-if="dlConfig.showTranslation" class="truncate" :style="previewTransStyle">
        {{ t('settings.dlPreviewTrans') }}
      </p>
      <!-- 显示翻译时浮窗只显示当前句（歌词+翻译），不再预告下一句 -->
      <p v-if="!dlConfig.showTranslation" class="truncate" :style="previewPendingStyle">{{ t('settings.dlPreviewPending') }}</p>
    </div>

    <!-- 显示 -->
    <div class="mt-5 mb-3 flex items-center gap-2">
      <span class="text-xs font-medium text-zinc-400">{{ t('settings.dlDisplay') }}</span>
      <span class="h-px flex-1 bg-zinc-100 dark:bg-zinc-800"></span>
    </div>
    <div class="grid grid-cols-1 gap-x-8 gap-y-4 sm:grid-cols-2">
      <!-- 开关 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlShow') }}</span>
        <BaseSwitch
          :model-value="dlEnabled"
          data-testid="dl-switch"
          size="sm"
          :label="dlEnabled ? t('desktopLyrics.enabled') : t('desktopLyrics.disabled')"
          @update:model-value="() => dlToggle()"
        />
      </div>
      <!-- 显示行数 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlLines') }}</span>
        <BaseButtonGroup
          :model-value="String(dlConfig.lines)"
          :items="dlLineItems"
          size="sm"
          @update:model-value="onDlLinesChange"
        />
      </div>
      <!-- 显示翻译：有翻译的行在歌词下方显示译文副行（一行歌词、一行翻译） -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlTranslation') }}</span>
        <BaseSwitch
          v-model="dlConfig.showTranslation"
          size="sm"
          :label="t('settings.dlTranslation')"
        />
      </div>
      <!-- 对齐方式（选项较多，独占一行） -->
      <div class="flex items-center justify-between gap-3 sm:col-span-2">
        <span class="shrink-0 text-zinc-700 dark:text-zinc-200">{{ t('settings.dlAlign') }}</span>
        <BaseButtonGroup
          :model-value="dlConfig.align"
          :items="filteredDlAlignItems"
          size="sm"
          @update:model-value="onDlAlignChange"
        />
      </div>
    </div>

    <!-- 样式 -->
    <div class="mt-5 mb-3 flex items-center gap-2">
      <span class="text-xs font-medium text-zinc-400">{{ t('settings.dlStyle') }}</span>
      <span class="h-px flex-1 bg-zinc-100 dark:bg-zinc-800"></span>
    </div>
    <div class="grid grid-cols-1 gap-x-8 gap-y-4 sm:grid-cols-2">
      <!-- 预设配色（独占一行）：点选后同时更新播放行 / 未播放行颜色 -->
      <div class="flex items-center justify-between gap-3 sm:col-span-2">
        <span class="shrink-0 text-zinc-700 dark:text-zinc-200">{{ t('settings.dlPreset') }}</span>
        <div class="w-28 shrink-0">
          <BaseSelect :model-value="dlPreset" :options="dlPresetOptions" size="sm" @update:model-value="onDlPresetChange" />
        </div>
      </div>
      <!-- 播放行颜色 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlPlayColor') }}</span>
        <BaseColorPicker
          v-model="dlConfig.color"
          :presets="DL_PLAY_PRESETS"
          v-tooltip="t('settings.dlPlayColor')"
        />
      </div>
      <!-- 未播放行颜色 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlPendingColor') }}</span>
        <BaseColorPicker
          v-model="dlConfig.pendingColor"
          :presets="DL_PENDING_PRESETS"
          v-tooltip="t('settings.dlPendingColor')"
        />
      </div>
      <!-- 描边 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlOutline') }}</span>
        <div class="flex items-center gap-2">
          <BaseColorPicker
            v-model="dlConfig.outlineColor"
            :disabled="!dlConfig.outline"
            v-tooltip="t('settings.dlOutlineColor')"
          />
          <BaseCheckbox v-model="dlConfig.outline" size="sm" />
        </div>
      </div>
      <!-- 字体加粗 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlBold') }}</span>
        <BaseCheckbox v-model="dlConfig.bold" size="sm" />
      </div>
      <!-- 字号（独占一行，滑杆拉满宽度） -->
      <div class="flex items-center gap-3 sm:col-span-2">
        <span class="shrink-0 text-zinc-700 dark:text-zinc-200">{{ t('settings.dlFontSize', { size: dlConfig.fontSize }) }}</span>
        <div class="w-full min-w-0 flex-1">
          <BaseSlider v-model="dlConfig.fontSize" :min="18" :max="56" :step="2" />
        </div>
      </div>
    </div>

    <!-- 背景 -->
    <div class="mt-5 mb-3 flex items-center gap-2">
      <span class="text-xs font-medium text-zinc-400">{{ t('settings.dlBackground') }}</span>
      <span class="h-px flex-1 bg-zinc-100 dark:bg-zinc-800"></span>
    </div>
    <div class="grid grid-cols-1 gap-x-8 gap-y-4 sm:grid-cols-2">
      <!-- 背景颜色 -->
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.dlBgColor') }}</span>
        <BaseColorPicker v-model="dlConfig.bgColor" :title="t('settings.dlBgColor')" />
      </div>
      <!-- 背景不透明度 -->
      <div class="flex items-center gap-3">
        <span class="shrink-0 text-zinc-700 dark:text-zinc-200">
          {{ t('settings.dlBgOpacity', { value: Math.round(dlConfig.bgOpacity * 100) }) }}
        </span>
        <div class="w-full min-w-0 flex-1">
          <BaseSlider v-model="dlConfig.bgOpacity" :min="0" :max="0.85" :step="0.05" />
        </div>
      </div>
    </div>
    <p class="mt-4 text-xs leading-relaxed text-zinc-400">{{ t('settings.dlHint') }}</p>
  </div>
</template>
