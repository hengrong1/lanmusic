import { fillMissingLyricSubs, type LyricBundleText } from './lrc.ts'

export interface OnlineLyricFetchers {
  /** 内置平台接口（kg KRC 逐字 / tx QRC 逐字 / kw / wy 公开接口） */
  builtin: () => Promise<LyricBundleText | null>
  /** 音源脚本 lyric 动作 */
  script: () => Promise<{ lyric?: unknown; tlyric?: unknown; rlyric?: unknown } | null>
}

const nonEmpty = (v: unknown): string | null =>
  typeof v === 'string' && v.trim() ? v : null

export interface OnlineLyricVariant {
  source: 'builtin' | 'script'
  bundle: LyricBundleText
}

/**
 * 重搜歌词弹窗专用：同时拉取平台内置接口与音源脚本两路候选，逐字/逐行都保留。
 * - 平台偏好顺序与 fetchPreferredOnlineLyric 一致：kg/tx 内置优先，其余脚本优先；
 * - 任一路返回即通过 onUpdate 通知（慢脚本不阻塞内置结果先展示）；
 * - 任一路失败静默忽略，两路内容完全相同时去重；
 * - 主歌词缺翻译/罗马音时用另一路补齐。
 */
export async function fetchOnlineLyricVariants(
  platform: string,
  fetchers: OnlineLyricFetchers,
  shouldStop: () => boolean = () => false,
  onUpdate?: (variants: OnlineLyricVariant[]) => void,
): Promise<OnlineLyricVariant[]> {
  if (shouldStop()) return []
  let builtin: LyricBundleText | null = null
  let scriptRaw: { lyric?: unknown; tlyric?: unknown; rlyric?: unknown } | null = null

  const build = (): OnlineLyricVariant[] => {
    const builtinLyric = nonEmpty(builtin?.lyric)
    const scriptLyric = nonEmpty(scriptRaw?.lyric)
    const builtinVariant: OnlineLyricVariant | null = builtinLyric
      ? {
          source: 'builtin',
          bundle: {
            lyric: builtinLyric,
            trans: nonEmpty(builtin?.trans),
            roma: nonEmpty(builtin?.roma),
          },
        }
      : null
    const scriptVariant: OnlineLyricVariant | null = scriptLyric
      ? {
          source: 'script',
          bundle: fillMissingLyricSubs(
            {
              lyric: scriptLyric,
              trans: nonEmpty(scriptRaw?.tlyric),
              roma: nonEmpty(scriptRaw?.rlyric),
            },
            builtin ? { trans: nonEmpty(builtin.trans), roma: nonEmpty(builtin.roma) } : null,
          ),
        }
      : null
    const ordered: OnlineLyricVariant[] = []
    if (platform === 'kg' || platform === 'tx') {
      if (builtinVariant) ordered.push(builtinVariant)
      if (scriptVariant) ordered.push(scriptVariant)
    } else {
      if (scriptVariant) ordered.push(scriptVariant)
      if (builtinVariant) ordered.push(builtinVariant)
    }
    if (ordered.length === 2) {
      const [a, c] = ordered
      const same =
        (a.bundle.lyric ?? '').trim() === (c.bundle.lyric ?? '').trim() &&
        (a.bundle.trans ?? '').trim() === (c.bundle.trans ?? '').trim() &&
        (a.bundle.roma ?? '').trim() === (c.bundle.roma ?? '').trim()
      if (same) ordered.length = 1
    }
    return ordered
  }

  const notify = () => {
    if (shouldStop()) return
    onUpdate?.(build())
  }

  await Promise.all([
    Promise.resolve()
      .then(() => fetchers.builtin())
      .catch(() => null)
      .then((r) => {
        builtin = r ?? null
        notify()
      }),
    Promise.resolve()
      .then(() => fetchers.script())
      .catch(() => null)
      .then((r) => {
        scriptRaw = r ?? null
        notify()
      }),
  ])
  if (shouldStop()) return []
  return build()
}

/**
 * 播放与下载共用的在线歌词取词链：
 * - kg / tx：内置 KRC/QRC 逐字歌词优先（脚本普遍只有行级）；
 * - 其余平台：脚本 lyric 优先；
 * - 使用脚本主歌词但缺翻译/罗马音时，用内置平台接口结果补齐；
 * - 单次调用内 builtin 请求最多发一次（即使 kg/tx 第①步失败、第③步回退也复用缓存 Promise）；
 * - shouldStop（如切歌后）为 true 时提前中止后续步骤并返回空结果。
 */
export async function fetchPreferredOnlineLyric(
  platform: string,
  fetchers: OnlineLyricFetchers,
  shouldStop: () => boolean = () => false,
): Promise<LyricBundleText> {
  let builtinPromise: Promise<LyricBundleText | null> | undefined
  const getBuiltin = (): Promise<LyricBundleText | null> => {
    if (!builtinPromise) {
      builtinPromise = Promise.resolve()
        .then(() => fetchers.builtin())
        .catch(() => null)
    }
    return builtinPromise
  }

  const empty = (): LyricBundleText => ({ lyric: null, trans: null, roma: null })

  if (shouldStop()) return empty()
  if (platform === 'kg' || platform === 'tx') {
    const b = await getBuiltin()
    if (shouldStop()) return empty()
    if (b?.lyric) return { lyric: b.lyric, trans: b.trans ?? null, roma: b.roma ?? null }
  }

  const s = await Promise.resolve()
    .then(() => fetchers.script())
    .catch(() => null)
  if (shouldStop()) return empty()
  const scriptLyric = nonEmpty(s?.lyric)
  if (scriptLyric) {
    const scriptT = nonEmpty(s?.tlyric)
    const scriptR = nonEmpty(s?.rlyric)
    const b = scriptT && scriptR ? null : await getBuiltin()
    if (shouldStop()) return empty()
    return fillMissingLyricSubs({ lyric: scriptLyric, trans: scriptT, roma: scriptR }, b)
  }

  const b = await getBuiltin()
  if (shouldStop()) return empty()
  return {
    lyric: b?.lyric ?? null,
    trans: b?.trans ?? null,
    roma: b?.roma ?? null,
  }
}
