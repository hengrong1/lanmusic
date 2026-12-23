/**
 * 跨窗口打开桌面歌词设置：桌面歌词浮窗的「设置」按钮经 'app:open-settings' 事件通知
 * 主窗口——前置主窗口并弹出对应的快捷设置弹窗（不跳转设置页）。
 * 同窗口内的快捷入口（搜索框齿轮 / 播放页均衡器钮）直接 openSettingsDialog。
 */
import { listen } from '@tauri-apps/api/event'
import { useNav } from '@/composables/useNav'
import { openSettingsDialog } from '@/composables/useSettingsDialog'
import { showMainWindow } from '@/composables/useTrayMenu'
import type { SettingsSectionId } from '@/types'

/** 在 App.vue 调用一次（仅主窗口） */
export function useSettingsJump() {
  const nav = useNav()
  void listen<SettingsSectionId | undefined>('app:open-settings', (e) => {
    const section = e.payload
    // 播放页/顶栏/歌词浮窗直达的快捷设置走弹窗（audio / search / lyrics），其余分区仍跳设置页
    if (section === 'audio' || section === 'search' || section === 'lyrics') {
      openSettingsDialog(section)
    } else {
      nav.go({ view: 'settings', section })
    }
    showMainWindow()
  })
}
