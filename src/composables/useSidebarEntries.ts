import { ref, watch } from 'vue'

/** 可控制显隐的侧栏导航入口（全部歌曲 / 我的喜欢 始终显示，不在其中） */
export type SidebarEntryKey = 'albums' | 'artists' | 'recent' | 'folder' | 'online'

const STORAGE_KEY = 'lm.sidebarEntries:v2'
const DEFAULT_VISIBLE: Record<SidebarEntryKey, boolean> = {
  albums: true,
  artists: true,
  recent: true,
  // 文件夹默认隐藏（设置 → 通用 → 侧栏入口可开启）
  folder: false,
  online: true,
}

function loadVisibility(): Record<SidebarEntryKey, boolean> {
  const result = { ...DEFAULT_VISIBLE }
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return result
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return result
    for (const key of Object.keys(DEFAULT_VISIBLE) as SidebarEntryKey[]) {
      const value = (parsed as Record<string, unknown>)[key]
      if (typeof value === 'boolean') result[key] = value
    }
  } catch {
    /* 损坏的存储回退默认全显示 */
  }
  return result
}

/** 侧栏入口显隐（模块级单例：侧栏与设置页共享状态，重启后保留） */
const visibility = ref<Record<SidebarEntryKey, boolean>>(loadVisibility())

watch(
  visibility,
  (v) => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(v))
    } catch {
      /* 存储不可用时仅本次会话生效 */
    }
  },
  { deep: true },
)

export function useSidebarEntries() {
  function setEntryVisible(key: SidebarEntryKey, visible: boolean) {
    visibility.value[key] = visible
  }
  return { visibility, setEntryVisible }
}
