<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { VinylRecordIcon as Disc3 } from '@solar-icons/vue/linear/vinyl-record'
import { RefreshIcon as LoaderCircle } from '@solar-icons/vue/linear/refresh'
import AlbumGrid from '@/components/AlbumGrid.vue'
import EmptyState from '@/components/EmptyState.vue'
import { useLibraryStore } from '@/stores/library'
import { usePlayerStore } from '@/stores/player'
import { useNav } from '@/composables/useNav'
import { useRouteScroll } from '@/composables/useRouteScroll'
import { useStagger } from '@/composables/useStagger'
import { toast } from '@/composables/useToast'
import { api } from '@/api/commands'
import type { AlbumItem } from '@/types'
import { useI18n } from 'vue-i18n'
import { errorText } from '@/i18n/error'

const { t } = useI18n()
const library = useLibraryStore()
const player = usePlayerStore()
const nav = useNav()

const albums = ref<AlbumItem[]>([])
const total = ref(0)
const loading = ref(false)
/** 专辑总数标签（带参翻译在 setup 内生成） */
const totalLabel = computed(() => t('common.albumsCount', { count: total.value.toLocaleString() }))

const root = ref<HTMLElement | null>(null)
useRouteScroll(root)
useStagger(root, computed(() => albums.value.length > 0 || !loading.value))

async function load() {
  loading.value = true
  try {
    const page = await api.queryAlbums(undefined, 0, 500)
    albums.value = page.items
    total.value = page.total
  } catch (e) {
    toast(errorText(e), 'error')
  } finally {
    loading.value = false
  }
}

onMounted(load)
watch(
  () => library.stats.albums,
  () => void load(),
)

async function playAlbum(album: AlbumItem) {
  try {
    const page = await api.queryTracks({ view: 'album', refId: album.id, sort: 'album', page: 0, pageSize: 2000 })
    if (page.items.length) player.playList(page.items, 0)
  } catch (e) {
    toast(errorText(e), 'error')
  }
}
</script>

<template>
  <div ref="root" class="h-full select-none overflow-y-auto px-6 pt-5 pb-8">
    <div class="mb-4 flex items-end justify-between">
      <div>
        <p data-stagger class="text-xs font-semibold tracking-wider text-violet-500 uppercase">{{ $t('library.myMusic') }}</p>
        <h1 data-stagger class="mt-0.5 text-2xl font-bold text-zinc-900 dark:text-zinc-50">{{ $t('nav.albums') }}</h1>
      </div>
      <span v-if="total" data-stagger class="text-sm text-zinc-500">
        {{ totalLabel }}
        <!-- 单页上限截断：明确告知，避免超大库用户误以为缺了专辑 -->
        <span v-if="albums.length < total" class="text-zinc-400 dark:text-zinc-600">
          {{ t('common.listTruncated', { count: albums.length }) }}
        </span>
      </span>
    </div>

    <div v-if="loading && !albums.length" class="flex h-64 items-center justify-center">
      <LoaderCircle class="h-6 w-6 animate-spin text-violet-500" />
    </div>

    <EmptyState
      v-else-if="!albums.length"
      :icon="Disc3"
      :title="$t('empty.albumsTitle')"
      :description="$t('empty.libraryFolderHint')"
    />

    <div v-else ref="gridEl">
      <AlbumGrid
        :albums="albums"
        @open="(a) => nav.go({ view: 'tracks', albumId: a.id, albumTitle: a.title })"
        @play="playAlbum"
      />
    </div>
  </div>
</template>
