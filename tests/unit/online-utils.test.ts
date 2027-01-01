import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import vm from 'node:vm'
import crypto from 'node:crypto'
import ts from 'typescript'

import {
  composeExternalLrc,
  parseLrc,
  parseWordLrc,
  foldQrcSubLines,
  fillMissingLyricSubs,
} from '../../src/utils/lrc.ts'
import { createOnlineTrackIdAllocator } from '../../src/utils/onlineTrackId.ts'
import { selectRestoredLocalQueue } from '../../src/utils/queueRestore.ts'
import { fetchPreferredOnlineLyric, fetchOnlineLyricVariants } from '../../src/utils/onlineLyricChain.ts'
import { lyricPreviewLines, lyricTextKind, researchKeyword } from '../../src/utils/lyricPreview.ts'

test('composeExternalLrc round-trips word timing, single-word roma and drifted trans', () => {
  const main =
    '[0:00.000]你[0:00.500]好[0:02.000]\n' +
    '[0:05.000]啊[0:07.000]\n' +
    '[0:10.000]世[0:10.500]界[0:12.000]\n'
  // 罗马音第 2 行故意只有 1 个词段；译文起点漂移 +800ms（在匹配容差内，但不能作为输出时间标签）
  const roma =
    '[0:00.050]ni [0:00.550]hao [0:02.050]\n' +
    '[0:05.050]a [0:07.050]\n' +
    '[0:10.050]shi [0:10.550]jie [0:12.050]\n'
  const trans = '[0:00.800]Hello\n[0:05.800]Ah\n[0:10.800]World\n'
  const out = composeExternalLrc(main, { roma, trans })
  const folded = parseWordLrc(out)
  assert.ok(folded, '应解析为逐字歌词')
  assert.equal(folded!.length, 3, '副行必须折叠回主行，不能多出独立行')
  assert.equal(folded![0].text, '你好')
  assert.equal(folded![0].transliteration, 'ni hao')
  assert.equal(folded![0].translation, 'Hello')
  assert.equal(folded![1].text, '啊')
  // 单音节单段词罗马音与「英文原文→中文译文」在纯 LRC 中不可区分，sidecar 主动省略，保主词与译文准确
  assert.equal(folded![1].transliteration, undefined)
  assert.equal(folded![1].translation, 'Ah')
  assert.equal(folded![2].transliteration, 'shi jie')
  assert.equal(folded![2].translation, 'World')
})

test('foldQrcSubLines still keeps English single-word original + Chinese translation intact', () => {
  const qrc = [
    { startTime: 1000, endTime: 2000, text: 'Hello', words: [{ word: 'Hello', startTime: 1000, endTime: 2000 }] },
    { startTime: 1000, endTime: 2000, text: '你好', words: [{ word: '你好', startTime: 1000, endTime: 2000 }] },
  ]
  const folded = foldQrcSubLines(qrc)
  assert.equal(folded.length, 1)
  assert.equal(folded[0].text, 'Hello')
  assert.equal(folded[0].translation, '你好')
  assert.equal(folded[0].transliteration, undefined)
})

test('composeExternalLrc line-level lyric folds drifted trans and never reuses one trans twice', () => {
  const main = '[00:00.00]第一句\n[00:00.80]第二句\n[00:10.00]第三句\n'
  // 只有两条译文：第二句不应再抢第一句已用过的译文
  const trans = '[00:00.60]T1\n[00:05.50]T2\n'
  const out = composeExternalLrc(main, { trans })
  const { lines } = parseLrc(out)
  assert.equal(lines.length, 3)
  assert.equal(lines[0].translation, 'T1')
  assert.equal(lines[1].translation, undefined)
  assert.equal(lines[2].translation, undefined)
})

test('stable online track IDs never collide across simulated view remounts', () => {
  const firstMount = createOnlineTrackIdAllocator()
  const a1 = firstMount.idFor('kw', '1')
  const b1 = firstMount.idFor('kw', '2')
  assert.notEqual(a1, b1)

  // 生产使用的模块级分配器跨调用保持单调，不会回到 -1
  const allocator = createOnlineTrackIdAllocator(-100)
  assert.equal(allocator.idFor('kw', '1'), -100)
  assert.equal(allocator.idFor('kw', '2'), -101)
  assert.equal(allocator.idFor('kw', '1'), -100, '同一首歌复用原 ID')
  assert.equal(allocator.idFor('tx', '1'), -102, '不同平台同 songmid 不复用 ID')
})

test('selectRestoredLocalQueue recomputes index after dropping online tracks', () => {
  const fetched = [{ id: 10 }, { id: 11 }]
  // 原队列 [online(-1), local10, online(-2), local11]，原当前项是 local10（raw index=1）：
  // 旧实现 min(1, len-1)=1 会错选 local11；新实现必须选回 local10（新 index=0）。
  const r1 = selectRestoredLocalQueue([-1, 10, -2, 11], 1, fetched)
  assert.deepEqual(r1.tracks.map((t) => t.id), [10, 11])
  assert.equal(r1.startIndex, 0)

  // 原当前项本身是在线歌（被丢弃）时，优先选它后面的第一条存活本地歌
  const r2 = selectRestoredLocalQueue([-1, -2, 10, 11], 1, fetched)
  assert.deepEqual(r2.tracks.map((t) => t.id), [10, 11])
  assert.equal(r2.startIndex, 0)

  // 原当前在线歌在最末尾（后面无本地歌）→ 回退到最后一条存活本地歌
  const r3 = selectRestoredLocalQueue([10, -1], 1, fetched)
  assert.deepEqual(r3.tracks.map((t) => t.id), [10])
  assert.equal(r3.startIndex, 0)

  // 全部是在线歌 / 快照损坏 → 空队列
  assert.deepEqual(selectRestoredLocalQueue([-1, -2], 0, fetched), { tracks: [], startIndex: 0 })
  assert.deepEqual(selectRestoredLocalQueue('bad', 'x', fetched), { tracks: [], startIndex: 0 })
})

test('fetchPreferredOnlineLyric prefers builtin word lyric and caches builtin calls', async () => {
  let builtinCalls = 0
  let scriptCalls = 0
  const fetchers = {
    builtin: async () => {
      builtinCalls++
      return { lyric: '[00:00]内置逐字', trans: '内置译', roma: null }
    },
    script: async () => {
      scriptCalls++
      return { lyric: '[00:00]脚本行级' }
    },
  }
  const r = await fetchPreferredOnlineLyric('kg', fetchers)
  assert.equal(r.lyric, '[00:00]内置逐字')
  assert.equal(scriptCalls, 0, 'kg 内置逐字命中时不再请求脚本 lyric')

  // 内置失败回退到脚本，且脚本缺翻译时复用同一次 builtin 结果补齐（builtin 只调 1 次）
  builtinCalls = 0
  scriptCalls = 0
  const r2 = await fetchPreferredOnlineLyric('kg', {
    builtin: async () => {
      builtinCalls++
      return { lyric: null, trans: '平台译文', roma: 'roma' }
    },
    script: async () => {
      scriptCalls++
      return { lyric: '脚本行级歌词', tlyric: null, rlyric: null }
    },
  })
  assert.equal(r2.lyric, '脚本行级歌词')
  assert.equal(r2.trans, '平台译文')
  assert.equal(r2.roma, 'roma')
  assert.equal(builtinCalls, 1)
  assert.equal(scriptCalls, 1)

  // shouldStop（切歌）立即中止后续请求
  let stoppedScriptCalls = 0
  const r3 = await fetchPreferredOnlineLyric(
    'kw',
    {
      builtin: async () => ({ lyric: 'x', trans: null, roma: null }),
      script: async () => {
        stoppedScriptCalls++
        return { lyric: 'y' }
      },
    },
    () => true,
  )
  assert.equal(r3.lyric, null)
  assert.equal(stoppedScriptCalls, 0)
  assert.deepEqual(fillMissingLyricSubs({ lyric: 'a', trans: '', roma: null }, { trans: 'T', roma: 'R' }), {
    lyric: 'a', trans: 'T', roma: 'R',
  })
})

test('fetchOnlineLyricVariants returns word and line candidates in platform preference order', async () => {
  const fetchers = {
    builtin: async () => ({
      lyric: '[0:00.000]你[0:00.500]好[0:02.000]\n',
      trans: '平台译文',
      roma: null,
    }),
    script: async () => ({ lyric: '[00:00.00]你好\n', tlyric: null, rlyric: null }),
  }
  const kg = await fetchOnlineLyricVariants('kg', fetchers)
  assert.deepEqual(kg.map((v) => v.source), ['builtin', 'script'])
  assert.equal(kg[0].bundle.trans, '平台译文')

  const kw = await fetchOnlineLyricVariants('kw', fetchers)
  assert.deepEqual(kw.map((v) => v.source), ['script', 'builtin'])
  assert.equal(kw[0].bundle.trans, '平台译文', '脚本缺翻译时用平台接口结果补齐')

  const same = await fetchOnlineLyricVariants('kg', {
    builtin: async () => ({ lyric: '[00:00]一样', trans: null, roma: null }),
    script: async () => ({ lyric: '[00:00]一样' }),
  })
  assert.equal(same.length, 1, '两路内容完全相同时去重')

  // 内置先返回时立即通知，不被慢脚本阻塞
  let releaseScript!: (v: { lyric: string }) => void
  const scriptPromise = new Promise<{ lyric: string }>((resolve) => {
    releaseScript = resolve
  })
  const updates: string[][] = []
  const pending = fetchOnlineLyricVariants(
    'kg',
    {
      builtin: async () => ({ lyric: '[0:00.000]你[0:00.500]好[0:02.000]\n', trans: null, roma: null }),
      script: () => scriptPromise,
    },
    () => false,
    (variants) => updates.push(variants.map((v) => v.source)),
  )
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.deepEqual(updates, [['builtin']])
  releaseScript({ lyric: '[00:00]你好' })
  const final = await pending
  assert.deepEqual(updates, [['builtin'], ['builtin', 'script']])
  assert.deepEqual(final.map((v) => v.source), ['builtin', 'script'])
})

test('lyricTextKind classifies word, line and plain text', () => {
  assert.equal(lyricTextKind('[0:00.000]你[0:00.500]好[0:02.000]\n'), 'word')
  assert.equal(lyricTextKind('[00:00.00]你好\n'), 'line')
  assert.equal(lyricTextKind('第一行\n第二行'), 'plain')
  assert.equal(lyricTextKind(null), 'plain')
})

test('worker crypto shim matches Node crypto across modes and RSA key formats', () => {
  const src = fs.readFileSync(new URL('../../src/worker/sourceWorker.ts', import.meta.url), 'utf8')
  let js = ts.transpileModule(src, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext },
  }).outputText
  js = js.replace(/export\s*\{\s*\};?/g, '') + '\n;globalThis.__t = { aesEncrypt, aesDecrypt, rsaEncrypt, md5Hex };\n'
  const sandbox = {
    postMessage() {},
    console,
    setTimeout,
    clearTimeout,
    TextEncoder,
    TextDecoder,
    crypto,
    exports: {},
  }
  sandbox.self = sandbox
  vm.runInNewContext(js, sandbox, { filename: 'sourceWorker-vm.js' })
  const t = sandbox.__t

  const key = Buffer.from(Array.from({ length: 32 }, (_, i) => i))
  const iv = Buffer.from('0f0e0d0c0b0a09080706050403020100', 'hex')
  const msg = crypto.randomBytes(53)
  for (const bits of [128, 192, 256]) {
    for (const m of ['cbc', 'ecb', 'cfb', 'cfb8', 'ctr', 'ofb']) {
      const k = key.subarray(0, bits / 8)
      const mode = `aes-${bits}-${m}`
      const c = crypto.createCipheriv(mode, k, m === 'ecb' ? null : iv)
      const expected = Buffer.concat([c.update(msg), c.final()])
      const got = Buffer.from(t.aesEncrypt(msg, mode, k, m === 'ecb' ? undefined : iv))
      assert.ok(got.equals(expected), `${mode} encrypt`)
      const d = crypto.createDecipheriv(mode, k, m === 'ecb' ? null : iv)
      const plain = Buffer.concat([d.update(expected), d.final()])
      const dec = Buffer.from(t.aesDecrypt(expected, mode, k, m === 'ecb' ? undefined : iv))
      assert.ok(dec.equals(plain), `${mode} decrypt`)
    }
  }

  const { publicKey } = crypto.generateKeyPairSync('rsa', { modulusLength: 1024 })
  for (const format of ['spki', 'pkcs1']) {
    const pem = publicKey.export({ type: format, format: 'pem' }).toString()
    const part = crypto.randomBytes(20)
    const got = Buffer.from(t.rsaEncrypt(part, pem))
    const padded = Buffer.concat([Buffer.alloc(128 - part.length), part])
    const expected = crypto.publicEncrypt({ key: pem, padding: crypto.constants.RSA_NO_PADDING }, padded)
    assert.ok(got.equals(expected), `rsaEncrypt ${format}`)
  }
  assert.equal(t.md5Hex('abc'), '900150983cd24fb0d6963f7d28e17f72')
})

test('lyricPreviewLines handles word LRC, line LRC and plain text', () => {
  const word = '[0:00.000]你[0:00.500]好[0:02.000]\n[0:05.000]啊[0:07.000]\n'
  assert.deepEqual(lyricPreviewLines(word), ['你好', '啊'])
  assert.deepEqual(lyricPreviewLines('[00:00.00]第一句\n[00:05.00]第二句\n'), ['第一句', '第二句'])
  assert.deepEqual(lyricPreviewLines('第一行\n\n第二行\n'), ['第一行', '第二行'])
  assert.deepEqual(lyricPreviewLines(null), [])
  assert.deepEqual(lyricPreviewLines('  '), [])
})

test('researchKeyword joins title and artist without extra spaces', () => {
  assert.equal(researchKeyword('晴天', '周杰伦'), '晴天 周杰伦')
  assert.equal(researchKeyword('晴天', null), '晴天')
  assert.equal(researchKeyword(' ', 'A'), 'A')
  assert.equal(researchKeyword(null, null), '')
})
