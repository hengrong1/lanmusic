import { parseLrc, parseWordLrc, plainLines } from './lrc.ts'

export type LyricTextKind = 'word' | 'line' | 'plain'

/** 判定歌词文本的时间轴粒度：逐字（词级时间标签）/ 逐行（行级时间戳）/ 纯文本 */
export function lyricTextKind(raw?: string | null): LyricTextKind {
  if (!raw?.trim()) return 'plain'
  if (parseWordLrc(raw)?.length) return 'word'
  const { lines, synced } = parseLrc(raw)
  if (synced && lines.length) return 'line'
  return 'plain'
}

/**
 * 预览歌词文本 → 展示行（仅文本，不带时间轴）。
 * 在线搜索结果的歌词通常为行级 LRC 或逐字（多时间标签）LRC；优先逐字解析，
 * 再行级解析，最后按纯文本兜底（元数据标签/空行会自然被过滤）。
 */
export function lyricPreviewLines(raw?: string | null): string[] {
  if (!raw?.trim()) return []
  const word = parseWordLrc(raw)
  if (word?.length) {
    return word
      .map((l) => l.text.trim())
      .filter((l) => l.length > 0)
  }
  const { lines, synced } = parseLrc(raw)
  if (synced && lines.length) {
    return lines
      .map((l) => l.text.trim())
      .filter((l) => l.length > 0)
  }
  return plainLines(raw)
}

/** 按当前歌曲的标题/艺人拼出重搜歌词/封面的默认关键词 */
export function researchKeyword(title?: string | null, artist?: string | null): string {
  return [title, artist]
    .map((s) => (s ?? '').trim())
    .filter((s) => s.length > 0)
    .join(' ')
}
