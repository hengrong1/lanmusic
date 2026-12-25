<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useAmbient } from '@/composables/useAmbient'
import { ambientBlobOn, reduceMotion } from '@/composables/useMotionPrefs'
import type { AmbientPalette } from '@/utils/color'

/**
 * 播放页环境背景：全窗渐变双层交叉淡入 + 顶部光斑呼吸。
 * 切歌时提取出的新环境色直接换 background 会瞬跳（渐变不能 CSS transition），
 * 这里用 A/B 两层轮换：新色淡入、旧色淡出（0.8s），色相差大的两首歌之间平滑过渡。
 * 元素初次渲染即带最终类（started 分支在 immediate watch 同步设置），首次挂载不触发过渡，
 * 播放页展开的淡入仍由 App.vue 的 npBgEnter 独立驱动。
 */
const { palette } = useAmbient()

/** 两层渐变的环境色参数：null = 该层未放置 */
const layers = ref<[AmbientPalette | null, AmbientPalette | null]>([null, null])
const active = ref<0 | 1>(0)
const started = ref(false)

watch(
  palette,
  (p) => {
    if (!started.value) {
      layers.value[0] = p
      active.value = 0
      started.value = true
      return
    }
    const next: 0 | 1 = active.value === 0 ? 1 : 0
    layers.value[next] = p
    active.value = next
  },
  { immediate: true },
)

function gradStyle(p: AmbientPalette | null) {
  // 环境渐变直接铺到窗口底部：末尾保持 deep 不再压向 #09090b。
  // 原先后 45% 一路降成近黑，专注模式隐藏播放条后底部 92px 露出的就是一段「黑带」，不像播放页背景。
  // 但 deep 本身亮度只有 7%（对深色封面同样近黑）：封面光晕与环境光斑都够不到底部
  // 播放条区域，播放条隐藏（专注模式）后那里露出的仍是纯 deep 黑——底部再叠一层
  // accentSoft 径向补光（锚在窗口外下方、只露上沿，随封面主色走），整窗色调连续。
  const wash = p
    ? `radial-gradient(ellipse 120% 52% at 50% 116%, ${p.accentSoft} 0%, transparent 68%)`
    : 'radial-gradient(ellipse 120% 52% at 50% 116%, rgba(139, 92, 246, 0.45) 0%, transparent 68%)'
  const base = p
    ? `linear-gradient(to bottom, ${p.glow} 0%, ${p.deep} 55%, ${p.deep} 100%)`
    : 'linear-gradient(to bottom, #2e1065 0%, #09090b 55%, #09090b 100%)'
  return { background: `${wash}, ${base}` }
}
const layerStyles = computed(() => layers.value.map(gradStyle))

/** 光斑颜色：跟随环境强调色（低透明度 + 大模糊，颜色随切歌跳变几乎不可感知） */
const accent = computed(() => palette.value?.accent ?? '#a78bfa')
</script>

<template>
  <!-- isolate 铁律：根必须自建层叠上下文，否则内部 z-10/z-20 会逃到外层容器参与排序，
       渐变与光斑浮到播放页内容层（z-auto、DOM 靠后）之上，整个播放页被背景盖成空白 -->
  <div class="absolute inset-0 isolate">
    <div
      v-for="i in [0, 1] as const"
      :key="i"
      class="absolute inset-0 transition-opacity duration-[800ms] ease-in-out"
      :class="active === i ? 'z-10 opacity-100' : 'z-0 opacity-0'"
      :style="layerStyles[i]"
    ></div>
    <!-- 顶部光斑呼吸：低透明度环境色大光斑缓慢漂移，让背景「活」起来。
         transform/opacity 全走合成器，动画本身不吃主线程 -->
    <div
      class="ambient-blob pointer-events-none absolute top-[-45%] left-1/2 z-20 h-[110%] w-[120%] -translate-x-1/2"
      :class="[ambientBlobOn ? '' : 'ambient-blob-off', reduceMotion ? 'ambient-blob-lite' : '']"
      :style="{ background: `radial-gradient(ellipse 55% 55% at 50% 40%, ${accent}, transparent 72%)` }"
    ></div>
  </div>
</template>

<style scoped>
.ambient-blob {
  opacity: 0.14;
  filter: blur(40px);
  animation: ambient-drift 22s ease-in-out infinite alternate;
  will-change: transform, opacity;
}
/* 设置 → 外观 → 动效：关闭背景光斑（整块不显示） */
.ambient-blob-off {
  display: none;
}
/* 设置 → 外观 → 动效：减弱动画 —— 光斑定住不漂移，去掉全窗 40px 模糊
   （radial-gradient 自身到 transparent 已是柔边，静态观感几乎无差） */
.ambient-blob-lite {
  animation: none;
  filter: none;
}
@keyframes ambient-drift {
  0% {
    transform: translateX(-50%) translateX(-3%) scale(1);
    opacity: 0.11;
  }
  50% {
    opacity: 0.18;
  }
  100% {
    transform: translateX(-50%) translateX(3%) scale(1.06);
    opacity: 0.14;
  }
}
</style>
