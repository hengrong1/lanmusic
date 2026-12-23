<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { AltArrowUpIcon as ArrowUp } from '@solar-icons/vue/linear/alt-arrow-up'
import { AltArrowDownIcon as ArrowDown } from '@solar-icons/vue/linear/alt-arrow-down'
import { BaseSwitch } from '@/components/ui'
import { EQ_FREQS, EQ_PRESETS } from '@/composables/useAudioGraph'
import { useEqualizer } from '@/composables/useEqualizer'

/** showHeading：设置页分区里由面板自己显示「均衡器」小标题；弹窗里标题在弹窗头上，传 false 避免重复 */
withDefaults(defineProps<{ showHeading?: boolean }>(), { showHeading: true })

const { t } = useI18n()
const { eqOn, preset, gains, onEqToggle, onPreset, onBand, bumpBand } = useEqualizer()

const presetOptions = computed(() => [
  ...Object.keys(EQ_PRESETS).map((k) => ({ value: k, label: t(`effects.preset.${k}`) })),
  { value: 'custom', label: t('effects.preset.custom') },
])

/** 频率轴标签带单位：<1kHz 用 Hz，其余用 kHz（SI 单位符号，无需翻译） */
function fmtFreq(f: number): string {
  return f >= 1000 ? `${f / 1000} kHz` : `${f} Hz`
}

// ---------- 频率响应曲线（垫底装饰层） ----------
// 把各频段滑块的当前增益点连成一条平滑曲线（Catmull-Rom → 三次贝塞尔），
// 垫在滑块下方（行容器 relative+isolate，画布 -z-10）。
// 坐标不靠 CSS 公式猜：滑块盒子位置直接量（列宽/间距随布局变化），
// 增益→y 用拇指中心行程换算——拇指 14px，中心相对轨道两端各内缩一个半径。
const EQ_THUMB_R = 7
const eqRowEl = ref<HTMLDivElement | null>(null)
const eqAnchors = ref<{ x: number; top: number; h: number }[]>([])
const eqCurveSize = ref({ w: 0, h: 0 })

function measureAnchors() {
  const row = eqRowEl.value
  if (!row) return
  const rowRect = row.getBoundingClientRect()
  const w = Math.max(row.scrollWidth, row.clientWidth)
  const h = row.clientHeight
  if (w <= 0 || h <= 0) return
  eqAnchors.value = Array.from(row.querySelectorAll<HTMLInputElement>('input.eq-slider')).map((el) => {
    const r = el.getBoundingClientRect()
    return {
      x: r.left + r.width / 2 - rowRect.left + row.scrollLeft,
      top: r.top - rowRect.top + row.scrollTop,
      h: r.height,
    }
  })
  if (eqCurveSize.value.w !== w || eqCurveSize.value.h !== h) eqCurveSize.value = { w, h }
}

let eqResizeObs: ResizeObserver | null = null
onMounted(() => {
  measureAnchors()
  // 行宽随窗口/侧栏变化时重测；创建时也会回调一次（双保险）
  eqResizeObs = new ResizeObserver(() => measureAnchors())
  if (eqRowEl.value) eqResizeObs.observe(eqRowEl.value)
})
onBeforeUnmount(() => {
  eqResizeObs?.disconnect()
  eqResizeObs = null
})

const curvePath = computed(() => {
  const { w, h } = eqCurveSize.value
  const anchors = eqAnchors.value
  if (!w || !h || anchors.length !== EQ_FREQS.length) return ''
  const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v))
  const nodes = anchors.map((a, i) => {
    const g = clamp(gains.value[i] ?? 0, -12, 12)
    return { x: a.x, y: a.top + EQ_THUMB_R + (1 - (g + 12) / 24) * (a.h - EQ_THUMB_R * 2) }
  })
  // 两端水平延伸到卡片边缘，读起来更像频响曲线
  const pts = [{ x: 0, y: nodes[0]!.y }, ...nodes, { x: w, y: nodes[nodes.length - 1]!.y }]
  const f = (n: number) => n.toFixed(1)
  let d = `M ${f(pts[0]!.x)} ${f(pts[0]!.y)}`
  for (let i = 0; i < pts.length - 1; i++) {
    const p0 = pts[i - 1] ?? pts[i]!
    const p1 = pts[i]!
    const p2 = pts[i + 1]!
    const p3 = pts[i + 2] ?? p2
    // Catmull-Rom 控制点；y 夹在画布内，防大落差时曲线探出被裁
    const c1x = p1.x + (p2.x - p0.x) / 6
    const c1y = clamp(p1.y + (p2.y - p0.y) / 6, 1, h - 1)
    const c2x = p2.x - (p3.x - p1.x) / 6
    const c2y = clamp(p2.y - (p3.y - p1.y) / 6, 1, h - 1)
    d += ` C ${f(c1x)} ${f(c1y)} ${f(c2x)} ${f(c2y)} ${f(p2.x)} ${f(p2.y)}`
  }
  return d
})
</script>

<template>
  <!-- 均衡器 -->
  <section>
    <div class="mb-2.5 flex items-center justify-between gap-3">
      <h3 v-if="showHeading" class="text-sm font-semibold text-zinc-800 dark:text-zinc-100">{{ t('effects.eq') }}</h3>
      <div class="ml-auto flex shrink-0 items-center gap-1.5 text-xs text-zinc-500">
        {{ t('effects.eqEnable') }}
        <BaseSwitch :model-value="eqOn" size="sm" @update:model-value="onEqToggle" />
      </div>
    </div>
    <div
      class="rounded-2xl shadow-sm hover-accent-border border border-zinc-200 bg-white p-4 text-sm dark:border-zinc-800 dark:bg-zinc-900"
      :class="eqOn ? '' : 'opacity-60'"
    >
      <div class="mb-3 flex flex-wrap gap-1.5">
        <button
          v-for="opt in presetOptions"
          :key="opt.value"
          type="button"
          class="cursor-pointer rounded-lg border px-2.5 py-1 text-xs transition-colors"
          :class="preset === opt.value
            ? 'border-violet-500 bg-violet-50 text-violet-600 dark:bg-violet-500/10 dark:text-violet-400'
            : 'hover-accent-border border-zinc-200 bg-zinc-50 text-zinc-600 hover:text-violet-600 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-300 dark:hover:text-violet-300'"
          :disabled="!eqOn"
          @click="onPreset(opt.value)"
        >
          {{ opt.label }}
        </button>
      </div>
      <div ref="eqRowEl" class="relative isolate flex items-end justify-between gap-1 overflow-x-auto pb-1">
        <!-- 频率响应曲线：连接各频段当前增益点（垫底装饰层，不响应指针） -->
        <svg
          v-if="curvePath"
          class="pointer-events-none absolute left-0 top-0 -z-10 text-violet-500 dark:text-violet-400"
          :width="eqCurveSize.w"
          :height="eqCurveSize.h"
          :viewBox="`0 0 ${eqCurveSize.w} ${eqCurveSize.h}`"
          aria-hidden="true"
        >
          <path :d="curvePath" fill="none" stroke="currentColor" stroke-width="6" stroke-linecap="round" stroke-linejoin="round" opacity="0.12" />
          <path :d="curvePath" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <div v-for="(f, i) in EQ_FREQS" :key="f" class="flex w-12 shrink-0 flex-col items-center gap-1.5">
          <span class="tabular-nums text-[10px] text-zinc-400">{{ gains[i] > 0 ? '+' : '' }}{{ gains[i] }}</span>
          <button
            type="button"
            class="flex h-5 w-5 cursor-pointer items-center justify-center rounded-md border border-zinc-200 bg-zinc-50 text-zinc-500 transition-colors hover-accent-border hover:bg-violet-100 hover:text-violet-700 disabled:cursor-not-allowed disabled:opacity-40 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-400 dark:hover:bg-violet-500/20 dark:hover:text-violet-300"
            :disabled="!eqOn"
            @click="bumpBand(i, 1)"
          >
            <ArrowUp class="h-3.5 w-3.5" />
          </button>
          <input
            type="range"
            min="-12"
            max="12"
            step="0.5"
            :value="gains[i]"
            :disabled="!eqOn"
            class="eq-slider"
            :style="{ '--v': ((gains[i] + 12) / 24) * 100 + '%' }"
            @input="(e) => onBand(i, Number((e.target as HTMLInputElement).value))"
          />
          <button
            type="button"
            class="flex h-5 w-5 cursor-pointer items-center justify-center rounded-md border border-zinc-200 bg-zinc-50 text-zinc-500 transition-colors hover-accent-border hover:bg-violet-100 hover:text-violet-700 disabled:cursor-not-allowed disabled:opacity-40 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-400 dark:hover:bg-violet-500/20 dark:hover:text-violet-300"
            :disabled="!eqOn"
            @click="bumpBand(i, -1)"
          >
            <ArrowDown class="h-3.5 w-3.5" />
          </button>
          <span class="whitespace-nowrap text-[10px] text-zinc-500">{{ fmtFreq(f) }}</span>
        </div>
      </div>
      <p class="mt-2 text-xs text-zinc-400">{{ t('effects.eqDesc') }}</p>
    </div>
  </section>
</template>

<style scoped>
/* 均衡器竖滑杆：WebAudio 风格的细窄滑块，轨道按当前增益值上色（紫） */
.eq-slider {
  -webkit-appearance: none;
  appearance: none;
  writing-mode: vertical-lr;
  direction: rtl;
  width: 6px;
  height: 120px;
  border-radius: 9999px;
  /* 进度（已增益部分）跟随主题强调色；未增益部分为中性 zinc */
  background: linear-gradient(
    to top,
    var(--color-violet-500) 0%,
    var(--color-violet-500) var(--v, 50%),
    var(--color-zinc-300) var(--v, 50%),
    var(--color-zinc-300) 100%
  );
  outline: none;
  cursor: pointer;
}
.eq-slider:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.eq-slider::-webkit-slider-thumb {
  -webkit-appearance: none;
  appearance: none;
  width: 14px;
  height: 14px;
  border-radius: 9999px;
  background: #fff;
  border: 2px solid var(--color-violet-500);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.2);
}
.eq-slider::-moz-range-thumb {
  width: 14px;
  height: 14px;
  border-radius: 9999px;
  background: #fff;
  border: 2px solid var(--color-violet-500);
}
.dark .eq-slider {
  /* 深色下强调色用 violet-400（更亮，匹配暗背景），未增益部分为 zinc-700 */
  background: linear-gradient(
    to top,
    var(--color-violet-400) 0%,
    var(--color-violet-400) var(--v, 50%),
    var(--color-zinc-700) var(--v, 50%),
    var(--color-zinc-700) 100%
  );
}
.dark .eq-slider::-webkit-slider-thumb {
  border-color: var(--color-violet-400);
}
.dark .eq-slider::-moz-range-thumb {
  border-color: var(--color-violet-400);
}
</style>
