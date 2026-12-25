/// 自定义协议 URL 构建。
/// Windows 上 Tauri 自定义协议以 http://{scheme}.localhost 形式访问。
import { ref } from 'vue'
import { IS_WIN } from '@/utils/platform'

export function trackStreamUrl(id: number): string {
  return IS_WIN ? `http://music.localhost/track/${id}` : `music://track/${id}`
}

/// 封面 URL 版本号（albumId → 时间戳）：cover:// 响应带 max-age=3600，重提取封面后
/// 仅换文件不会让 WebView 重新请求——bump 后 URL 追加 ?v= 即强制刷新所有引用处。
/// 用 ref 对象让读取它的 computed（CoverImg/环境色等）自动重新求值。
const coverVersions = ref<Record<number, number>>({})

/** 封面重新提取后调用：让该专辑的封面 URL 换新（陈旧图片缓存立即失效） */
export function bumpCoverVersion(albumId: number) {
  coverVersions.value = { ...coverVersions.value, [albumId]: Date.now() }
}

export function coverUrl(albumId: number | null | undefined): string | null {
  if (albumId == null) return null
  const base = IS_WIN ? `http://cover.localhost/album/${albumId}` : `cover://album/${albumId}`
  // 查询串只用于破缓存：Rust 侧 parse_id 只读 path，忽略 query
  const v = coverVersions.value[albumId]
  return v ? `${base}?v=${v}` : base
}

/// 自定义背景：bg://file/{name}（Rust 侧复制到 appData/backgrounds/ 的文件名）
export function bgUrl(file: string): string {
  return IS_WIN ? `http://bg.localhost/file/${file}` : `bg://file/${file}`
}

/// 在线音源播放流：脚本解析出的播放地址经 Rust 代理（music://remote/{token}，
/// 见 online.rs 注册表；Range/分块行为与 WebDAV 代理一致）
export function proxyRemoteUrl(token: string): string {
  return IS_WIN ? `http://music.localhost/remote/${token}` : `music://remote/${token}`
}

/// 在线搜索结果封面：cover://online/{token}
export function onlineCoverUrl(token: string): string {
  return IS_WIN ? `http://cover.localhost/online/${token}` : `cover://online/${token}`
}
