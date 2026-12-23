<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { BaseButtonGroup, BaseCheckbox, BaseSelect, BaseSwitch } from '@/components/ui'
import type { ButtonGroupItem } from '@/components/ui'
import {
  useSearchSettings,
  updateSearchSettings,
  type SearchSettings,
} from '@/composables/useSearchSettings'

const { t } = useI18n()
const searchSettings = useSearchSettings()

const searchFieldOptions = computed(() => [
  { value: 'title', label: t('settings.fieldTitle') },
  { value: 'artist', label: t('settings.fieldArtist') },
  { value: 'album', label: t('settings.fieldAlbum') },
  { value: 'lyrics', label: t('settings.fieldLyrics') },
  { value: 'filename', label: t('settings.fieldFilename') },
])
const searchSortItems = computed<ButtonGroupItem[]>(() => [
  { value: 'relevance', label: t('settings.sortRelevance') },
  { value: 'added', label: t('settings.sortAdded') },
  { value: 'plays', label: t('settings.sortPlays') },
])
function onSearchSortChange(val: string) {
  updateSearchSettings({ sort: val as SearchSettings['sort'] })
}
/** 勾选/取消某个搜索字段；至少保留一项，其余变更即时保存 */
function toggleSearchField(v: string, checked: boolean) {
  const fields = searchSettings.value.fields
  if (checked && !fields.includes(v)) {
    updateSearchSettings({ fields: [...fields, v] })
  } else if (!checked && fields.includes(v)) {
    if (fields.length === 1) return
    updateSearchSettings({ fields: fields.filter((x) => x !== v) })
  }
}
function togglePinyin(val: boolean) {
  updateSearchSettings({ pinyin: val })
}
function onDebounceChange(val: string | number) {
  updateSearchSettings({ debounceMs: Number(val) })
}

const debounceSelectOptions = [
  { value: 150, label: '150ms' },
  { value: 300, label: '300ms' },
  { value: 500, label: '500ms' },
  { value: 800, label: '800ms' },
]
</script>

<template>
  <div class="space-y-4 rounded-2xl hover-accent-border border border-zinc-200 bg-white p-4 text-sm dark:border-zinc-800 dark:bg-zinc-900">
    <!-- 搜索范围 -->
    <div>
      <p class="mb-2 text-xs font-medium text-zinc-400">{{ t('settings.searchScope') }}</p>
      <div class="flex flex-wrap gap-x-5 gap-y-2">
        <BaseCheckbox
          v-for="opt in searchFieldOptions"
          :key="opt.value"
          :model-value="searchSettings.fields.includes(opt.value)"
          :label="opt.label"
          size="sm"
          :disabled="searchSettings.fields.length === 1 && searchSettings.fields.includes(opt.value)"
          @update:model-value="(v) => toggleSearchField(opt.value, v)"
        />
      </div>
      <p class="mt-1.5 text-xs leading-relaxed text-zinc-400">{{ t('settings.searchScopeHint') }}</p>
    </div>

    <!-- 拼音搜索 -->
    <div class="border-t border-zinc-100 pt-4 dark:border-zinc-800">
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.pinyinSearch') }}</span>
        <BaseSwitch
          :model-value="searchSettings.pinyin"
          size="sm"
          v-tooltip="t('settings.pinyinTip')"
          @update:model-value="togglePinyin"
        />
      </div>
      <p class="mt-1.5 text-xs leading-relaxed text-zinc-400">{{ t('settings.pinyinDesc') }}</p>
    </div>

    <!-- 排序偏好 -->
    <div class="border-t border-zinc-100 pt-4 dark:border-zinc-800">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.sortPreference') }}</span>
        <BaseButtonGroup
          :model-value="searchSettings.sort"
          :items="searchSortItems"
          size="sm"
          @update:model-value="onSearchSortChange"
        />
      </div>
    </div>

    <!-- 输入防抖 -->
    <div class="border-t border-zinc-100 pt-4 dark:border-zinc-800">
      <div class="flex items-center justify-between gap-3">
        <span class="text-zinc-700 dark:text-zinc-200">{{ t('settings.inputDebounce') }}</span>
        <div class="w-28">
          <BaseSelect
            :model-value="searchSettings.debounceMs"
            :options="debounceSelectOptions"
            size="sm"
            @update:model-value="onDebounceChange"
          />
        </div>
      </div>
      <p class="mt-1.5 text-xs leading-relaxed text-zinc-400">{{ t('settings.inputDebounceDesc') }}</p>
    </div>
  </div>
</template>
