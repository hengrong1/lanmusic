<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { CloseIcon as X } from '@solar-icons/vue/linear/close'
import { BaseButton } from '@/components/ui'
import EqualizerPanel from '@/components/EqualizerPanel.vue'
import SearchSettingsPanel from '@/components/SearchSettingsPanel.vue'
import LyricsSettingsPanel from '@/components/LyricsSettingsPanel.vue'
import { useSettingsDialog, closeSettingsDialog } from '@/composables/useSettingsDialog'
import { dialogOverlayClass, dialogPanelTransition, dialogDraggable } from '@/composables/useDialogPrefs'
import { topDialogPanel } from '@/directives/focusTrap'

/**
 * 快捷设置弹窗宿主：播放页均衡器 / 搜索框齿轮 / 桌面歌词浮窗设置按钮共用，
 * 不跳转设置页，直接把对应设置面板弹出来调。面板组件与设置页复用同一份（单一来源）。
 */
const { t } = useI18n()
const kind = useSettingsDialog()
const panelEl = ref<HTMLElement | null>(null)

const title = computed(() => {
  switch (kind.value) {
    case 'audio':
      return t('effects.eq')
    case 'search':
      return t('settings.gotoSearch')
    case 'lyrics':
      return t('settings.gotoLyrics')
    default:
      return ''
  }
})
/** 宽度随内容：均衡器 10 段并排需要更宽；搜索设置卡片较窄 */
const widthClass = computed(() => (kind.value === 'audio' || kind.value === 'lyrics' ? 'max-w-2xl' : 'max-w-lg'))

function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape' && kind.value && topDialogPanel() === panelEl.value) closeSettingsDialog()
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))
</script>

<template>
  <Teleport to="body">
    <Transition
      enter-active-class="transition duration-150 ease-out"
      enter-from-class="opacity-0"
      enter-to-class="opacity-100"
      leave-active-class="transition duration-100 ease-in"
      leave-from-class="opacity-100"
      leave-to-class="opacity-0"
    >
      <div v-if="kind" :class="[dialogOverlayClass(), 'p-6']" @click.self="closeSettingsDialog()">
        <Transition v-bind="dialogPanelTransition">
          <div
            v-if="kind"
            v-focus-trap
            ref="panelEl"
            data-dialog-panel
            class="app-surface-blur flex max-h-[85vh] w-full flex-col overflow-hidden rounded-2xl border border-white/15 bg-(--app-surface) shadow-2xl"
            :class="widthClass"
          >
            <!-- 标题栏（可拖动） -->
            <div
              v-drag-dialog
              class="flex shrink-0 items-center justify-between border-b border-zinc-200 px-5 py-4 dark:border-zinc-800"
              :class="dialogDraggable() ? 'cursor-move select-none' : ''"
            >
              <h2 class="text-base font-semibold text-zinc-900 dark:text-zinc-50">{{ title }}</h2>
              <BaseButton
                variant="ghost"
                size="xs"
                :icon="X"
                data-no-drag
                v-tooltip="$t('common.close')"
                :aria-label="$t('common.close')"
                @click="closeSettingsDialog()"
              />
            </div>

            <!-- 内容区：独立滚动，避免内容超高撑出窗口 -->
            <div class="min-h-0 flex-1 overflow-y-auto px-5 py-4">
              <EqualizerPanel v-if="kind === 'audio'" :show-heading="false" />
              <SearchSettingsPanel v-else-if="kind === 'search'" />
              <LyricsSettingsPanel v-else />
            </div>
          </div>
        </Transition>
      </div>
    </Transition>
  </Teleport>
</template>
