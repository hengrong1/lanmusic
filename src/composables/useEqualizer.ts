/**
 * 均衡器共享状态：设置页（AudioEffectsPanel）与播放页均衡器弹窗（SettingsDialogHost）
 * 可能同时挂载（如设置页上叠着播放页再开弹窗），模块级 ref 保证两端即时同步。
 */
import { ref } from 'vue'
import {
  eqEnabled,
  getEqState,
  setEqEnabled,
  applyEqPreset,
  setEqBandGain,
  EQ_PRESETS,
} from '@/composables/useAudioGraph'

const initial = getEqState()
const preset = ref(initial.preset)
const gains = ref<number[]>([...initial.gains])

/** 开关均衡器；全局 eqEnabled 是响应式 ref，直接复用 */
function onEqToggle(v: boolean) {
  setEqEnabled(v)
}

function onPreset(key: string) {
  // 「自定义」是手动微调后的状态标记，不是可应用的预设：点击不改增益，仅保持当前状态
  if (key === 'custom') {
    preset.value = 'custom'
    return
  }
  preset.value = key
  applyEqPreset(key)
  gains.value = [...(EQ_PRESETS[key] ?? EQ_PRESETS.flat)]
}

function onBand(i: number, db: number) {
  gains.value[i] = db
  setEqBandGain(i, db)
  // 手动微调后脱离原预设，标记为「自定义」
  preset.value = 'custom'
}

/** ±按钮微调某频段增益（dB），与滑块共用 onBand（自动标为自定义） */
function bumpBand(i: number, delta: number) {
  const next = Math.max(-12, Math.min(12, (gains.value[i] ?? 0) + delta))
  onBand(i, next)
}

export function useEqualizer() {
  return {
    eqOn: eqEnabled,
    preset,
    gains,
    onEqToggle,
    onPreset,
    onBand,
    bumpBand,
  }
}
