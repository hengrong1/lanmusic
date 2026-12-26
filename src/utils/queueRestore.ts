/**
 * 从持久化队列快照恢复本地曲库曲目及指针位置。
 *
 * 快照里可能混有会话级在线曲目（负 ID，重启后不恢复，也不传给后端查库接口）。
 * startIndex 必须按「原当前项在存活项中的位置」重算，不能直接沿用旧数字下标。
 */
export function selectRestoredLocalQueue<T extends { id: number }>(
  snapIds: unknown,
  snapIndex: unknown,
  fetched: T[],
): { tracks: T[]; startIndex: number } {
  if (!Array.isArray(snapIds) || !snapIds.length) return { tracks: [], startIndex: 0 }
  const rawIndex = typeof snapIndex === 'number' && Number.isFinite(snapIndex) ? Math.max(0, Math.floor(snapIndex)) : 0
  const byId = new Map<number, T>()
  for (const t of fetched) {
    if (t && typeof t.id === 'number' && !byId.has(t.id)) byId.set(t.id, t)
  }

  const tracks: T[] = []
  let originalCurrentSurvivedAt = -1
  let firstSurvivingAfterOldIndex = -1

  snapIds.forEach((id, i) => {
    if (typeof id !== 'number' || !Number.isInteger(id) || id <= 0) return
    const t = byId.get(id)
    if (!t) return
    const newIndex = tracks.length
    tracks.push(t)
    if (i === rawIndex) originalCurrentSurvivedAt = newIndex
    else if (i > rawIndex && firstSurvivingAfterOldIndex < 0) firstSurvivingAfterOldIndex = newIndex
  })

  if (!tracks.length) return { tracks: [], startIndex: 0 }
  const startIndex =
    originalCurrentSurvivedAt >= 0
      ? originalCurrentSurvivedAt
      : firstSurvivingAfterOldIndex >= 0
        ? firstSurvivingAfterOldIndex
        : tracks.length - 1
  return { tracks, startIndex }
}
