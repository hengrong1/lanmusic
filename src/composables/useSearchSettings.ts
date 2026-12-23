import { ref } from 'vue'

export interface SearchSettings {
  /** 搜索范围：title/artist/album/lyrics/filename */
  fields: string[]
  /** 拼音搜索 */
  pinyin: boolean
  /** 搜索排序偏好：relevance 相关度 / added 时间添加 / plays 播放次数 */
  sort: 'relevance' | 'added' | 'plays'
  /** 输入防抖（ms） */
  debounceMs: number
}

const KEY = 'lm.searchSettings'

export const DEFAULT_SEARCH_SETTINGS: SearchSettings = {
  fields: ['title', 'artist', 'album'],
  pinyin: true,
  sort: 'relevance',
  debounceMs: 300,
}

export function getSearchSettings(): SearchSettings {
  try {
    const raw = localStorage.getItem(KEY)
    if (raw) return { ...DEFAULT_SEARCH_SETTINGS, ...(JSON.parse(raw) as Partial<SearchSettings>) }
  } catch {
    /* 损坏回退默认 */
  }
  return { ...DEFAULT_SEARCH_SETTINGS }
}

export function setSearchSettings(s: SearchSettings) {
  localStorage.setItem(KEY, JSON.stringify(s))
}

/** 模块级响应式状态：设置页与搜索设置弹窗可能同时挂载，共享同一份，改一处两端即时同步 */
const shared = ref<SearchSettings>(getSearchSettings())

export function useSearchSettings() {
  return shared
}

/** 局部合并写入：更新共享状态并落盘（每次变更即时生效，无 toast 打扰） */
export function updateSearchSettings(patch: Partial<SearchSettings>) {
  shared.value = { ...shared.value, ...patch }
  setSearchSettings(shared.value)
}