/**
 * 快捷设置弹窗（不跳转设置页）：播放页均衡器、搜索框右侧齿轮、桌面歌词浮窗设置按钮。
 * 单例状态，由 App 里的 SettingsDialogHost 统一渲染；设置页里的同名分区复用同一批面板组件。
 */
import { ref } from 'vue'

/** 与设置页分区同口径：audio = 均衡器，search = 搜索设置，lyrics = 桌面歌词设置 */
export type SettingsDialogKind = 'audio' | 'search' | 'lyrics'

const dialog = ref<SettingsDialogKind | null>(null)

/** 当前打开的快捷设置弹窗（null = 关闭）；专注模式据此暂停 */
export function useSettingsDialog() {
  return dialog
}

export function openSettingsDialog(kind: SettingsDialogKind) {
  dialog.value = kind
}

export function closeSettingsDialog() {
  dialog.value = null
}
