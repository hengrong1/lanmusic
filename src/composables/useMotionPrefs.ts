import { ref, watch } from 'vue'

/**
 * 动效偏好（设置 → 外观 → 动效）：集中管理「减弱动画」相关开关。
 * - reduceMotion：减弱动画 —— 界面过渡 / 动画压到瞬时，播放页转场不再滑入滑出，
 *   环境光斑停止漂移并去掉 40px 全窗模糊（Intel 核显 Retina 屏下这几项最吃 GPU）
 * - ambientBlob：播放页背景顶部的环境色光斑（可单独关掉，进一步减负）
 * - lyricSmoothScroll：歌词自动跟随当前句时的平滑滚动（关掉后直接跳到当前句）
 * 默认全开；遵循项目通例：只有 '0' 才算关。
 */
const LS_REDUCE = 'lm.reduceMotion'
const LS_BLOB = 'lm.ambientBlob'
const LS_LYRIC_SMOOTH = 'lm.lyricSmooth'

export const reduceMotion = ref(localStorage.getItem(LS_REDUCE) === '1')
export const ambientBlobOn = ref(localStorage.getItem(LS_BLOB) !== '0')
export const lyricSmoothOn = ref(localStorage.getItem(LS_LYRIC_SMOOTH) !== '0')

// html.reduce-motion：全局 CSS 把 CSS 过渡/动画压到瞬时的规则见 style.css
watch(
  reduceMotion,
  (v) => {
    localStorage.setItem(LS_REDUCE, v ? '1' : '0')
    document.documentElement.classList.toggle('reduce-motion', v)
  },
  { immediate: true },
)
watch(ambientBlobOn, (v) => localStorage.setItem(LS_BLOB, v ? '1' : '0'))
watch(lyricSmoothOn, (v) => localStorage.setItem(LS_LYRIC_SMOOTH, v ? '1' : '0'))

export function setReduceMotion(v: boolean) {
  reduceMotion.value = v
}
export function setAmbientBlob(v: boolean) {
  ambientBlobOn.value = v
}
export function setLyricSmoothScroll(v: boolean) {
  lyricSmoothOn.value = v
}
