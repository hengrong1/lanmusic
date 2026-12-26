/**
 * 在线曲目会话内稳定负数 ID 分配器。
 *
 * 必须放在模块级而非视图组件实例里：OnlineMusicView 切走会卸载，但播放队列仍持有
 * 旧负数 ID；若重进页面从 -1 重新分配，新结果会与队列里不同的歌撞 ID，`sameQueueAs`
 * 会把「点新歌」误判成「点正在播放的歌」。
 */
export function createOnlineTrackIdAllocator(start = -1) {
  let seq = start
  const byKey = new Map<string, number>()
  return {
    idFor(platform: string, songmid: string): number {
      const key = `${platform}:${songmid}`
      const hit = byKey.get(key)
      if (hit !== undefined) return hit
      const id = seq
      seq -= 1
      byKey.set(key, id)
      return id
    },
  }
}

/** 会话级单例：同一「平台 + songmid」恒得同一负数 ID，不同曲目永不复用旧负数 ID */
const sessionAllocator = createOnlineTrackIdAllocator()

export function stableOnlineTrackId(platform: string, songmid: string): number {
  return sessionAllocator.idFor(platform, songmid)
}
