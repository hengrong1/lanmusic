import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import { build } from 'vite'
import { chromium } from '@playwright/test'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..')
const requireFromRoot = createRequire(path.join(root, 'package.json'))
const piniaPath = requireFromRoot.resolve('pinia')

/**
 * 用 Vite 把真实 Pinia store 打包成单文件 ESM，通过 Playwright route 在浏览器里加载：
 * 注入可控 FakeAudio 与最小 __TAURI_INTERNALS__，不开任何本地监听端口。
 */
async function buildTestBundle() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lanmusic-player-test-'))
  const entry = path.join(dir, 'entry.ts')
  fs.writeFileSync(entry, `
    import { createPinia, setActivePinia } from ${JSON.stringify(piniaPath)}
    import { usePlayerStore } from ${JSON.stringify(path.join(root, 'src/stores/player.ts'))}
    import { useOnlineSourcesStore } from ${JSON.stringify(path.join(root, 'src/stores/onlineSources.ts'))}
    window.__createStores = () => {
      setActivePinia(createPinia())
      return { player: usePlayerStore(), online: useOnlineSourcesStore() }
    }
  `)
  const outDir = path.join(dir, 'out')
  try {
    await build({
      configFile: false,
      logLevel: 'silent',
      define: { 'process.env.NODE_ENV': JSON.stringify('production') },
      root,
      resolve: { alias: { '@': path.join(root, 'src') }, dedupe: ['vue', 'pinia'] },
      build: {
        outDir,
        emptyOutDir: true,
        target: 'es2022',
        lib: { entry, formats: ['es'], fileName: () => 'bundle.js' },
      },
    })
    const jsFile = fs.readdirSync(outDir).find((f) => f.endsWith('.js'))
    return { code: fs.readFileSync(path.join(outDir, jsFile), 'utf8'), cleanup: () => fs.rmSync(dir, { recursive: true, force: true }) }
  } catch (e) {
    fs.rmSync(dir, { recursive: true, force: true })
    throw e
  }
}

function pageBootstrap() {
  // 最小 Tauri IPC shim + 可控 Audio：真实浏览器环境跑 Vue/Pinia 状态机
  const callbacks = new Map()
  let cbSeq = 1
  const calls = []
  const backend = {
    tracks: [
      { id: 50, title: 'Local50', artist: 'A', duration: 200, albumId: 1, rgTrackGain: null, rgTrackPeak: null },
      { id: 51, title: 'Local51', artist: 'A', duration: 200, albumId: 1, rgTrackGain: null, rgTrackPeak: null },
    ],
  }
  window.__tauriCalls = calls
  window.__tauriBackend = backend
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: 'main' } },
    transformCallback(cb) {
      const id = cbSeq++
      callbacks.set(id, cb)
      return id
    },
    unregisterCallback(id) {
      callbacks.delete(id)
    },
    async invoke(cmd, args) {
      calls.push({ cmd, args })
      if (cmd === 'get_tracks_by_ids') return backend.tracks.filter((t) => (args?.ids ?? []).includes(t.id))
      if (cmd === 'get_lyrics') return null
      if (cmd.startsWith('plugin:event|')) return 1
      return null
    },
    convertFileSrc: (p) => p,
  }

  class FakeAudio {
    constructor() {
      this._listeners = {}
      this._src = ''
      this.currentSrc = ''
      this.currentTime = 0
      this.duration = 0
      this.paused = true
      this.volume = 1
      this.muted = false
      this.playbackRate = 1
      this.defaultPlaybackRate = 1
      this.readyState = 0
      this.ended = false
      this.error = null
      window.__lastAudio = this
    }
    get src() { return this._src }
    set src(v) { this._src = v; this.currentSrc = v || ''; this.readyState = 0 }
    addEventListener(t, fn) { (this._listeners[t] ||= new Set()).add(fn) }
    removeEventListener(t, fn) { this._listeners[t]?.delete(fn) }
    emit(t) { for (const fn of [...(this._listeners[t] || [])]) fn({ type: t }) }
    removeAttribute(n) { if (n === 'src') { this._src = ''; this.currentSrc = '' } }
    load() {}
    pause() { this.paused = true; this.emit('pause') }
    play() { this.paused = false; return Promise.resolve() }
  }
  window.Audio = FakeAudio
  window.__makeOnlineTrack = (songmid, id) => ({
    kind: 'online', id, platform: 'kw', songmid, title: 'Online' + songmid, artist: 'S', artistId: null,
    album: null, albumId: null, trackNo: null, discNo: null, duration: 180, bitrate: null, sampleRate: null,
    bitDepth: null, format: null, path: '', hasLyrics: false, hasMv: false, fav: false, rgTrackGain: null, rgTrackPeak: null,
    coverToken: null, albumPic: null, musicInfo: { songmid },
  })
}

test('player store online lifecycle integration (clear/cancel/preload/restore)', async (t) => {
  let bundle
  try {
    bundle = await buildTestBundle()
  } catch (err) {
    throw new Error(`测试 bundle 构建失败: ${err}`)
  }
  let browser
  try {
    browser = await chromium.launch({ headless: true })
  } catch (err) {
    bundle.cleanup()
    t.skip(`Chromium 未安装，跳过播放器浏览器集成测试：${String(err).split('\n')[0]}`)
    return
  }

  async function runScenario(fn) {
    const page = await browser.newPage()
    try {
      await page.route('https://player.test/**', async (route) => {
        if (new URL(route.request().url()).pathname === '/bundle.js') {
          return route.fulfill({ status: 200, contentType: 'application/javascript', body: bundle.code })
        }
        return route.fulfill({ status: 200, contentType: 'text/html', body: '<html><body></body></html>' })
      })
      await page.goto('https://player.test/')
      await page.evaluate(pageBootstrap)
      await page.evaluate(async () => { await import('/bundle.js') })
      return await page.evaluate(fn)
    } finally {
      await page.close()
    }
  }

  try {
    await t.test('clearQueue cancels in-flight online load and late token is released', async () => {
      const r = await runScenario(async () => {
        const { player, online } = window.__createStores()
        let lateResolve
        online.trackSrc = () => new Promise((res) => { lateResolve = res })
        player.playList([window.__makeOnlineTrack('100', -10)], 0)
        const loadingBeforeClear = player.onlineSrcLoading
        player.clearQueue()
        const stateAfterClear = { loading: player.onlineSrcLoading, buffering: player.buffering, queueLen: player.queue.length, src: player.audio.src }
        lateResolve({ src: 'music://remote/late-token', token: 'late-token', url: 'https://cdn/x', quality: '320k' })
        await new Promise((r) => setTimeout(r, 20))
        return {
          loadingBeforeClear,
          stateAfterClear,
          finalSrc: player.audio.src,
          releasedTokens: window.__tauriCalls.filter((c) => c.cmd === 'online_proxy_release').map((c) => c.args.token),
        }
      })
      assert.equal(r.loadingBeforeClear, true)
      assert.deepEqual(r.stateAfterClear, { loading: false, buffering: false, queueLen: 0, src: '' })
      assert.equal(r.finalSrc, '')
      assert.ok(r.releasedTokens.includes('late-token'), '迟到的在线 token 应被释放')
    })

    await t.test('clicking loading button during online resolve cancels instead of restarting', async () => {
      const r = await runScenario(async () => {
        const { player, online } = window.__createStores()
        let calls = 0
        let lateResolve
        online.trackSrc = () => {
          calls++
          return new Promise((res) => { lateResolve = res })
        }
        player.playList([window.__makeOnlineTrack('200', -20)], 0)
        await new Promise((r) => setTimeout(r, 10))
        player.toggle() // 加载中点击 → 取消
        const afterToggle = { loading: player.onlineSrcLoading, src: player.audio.src }
        lateResolve({ src: 'music://remote/t2', token: 't2', url: 'https://cdn/y', quality: '320k' })
        await new Promise((r) => setTimeout(r, 20))
        return { calls, afterToggle, finalSrc: player.audio.src }
      })
      assert.equal(r.calls, 1, '取消不应立刻又重发一次解析')
      assert.deepEqual(r.afterToggle, { loading: false, src: '' })
      assert.equal(r.finalSrc, '')
    })

    await t.test('paused removal of current online item preloads next online item via online chain', async () => {
      const r = await runScenario(async () => {
        const { player, online } = window.__createStores()
        online.trackSrc = async (track) => ({
          src: `music://remote/${track.songmid}`, token: `tok-${track.songmid}`, url: 'https://cdn/z', quality: '320k',
        })
        player.playList([window.__makeOnlineTrack('301', -30), window.__makeOnlineTrack('302', -31)], 0)
        // 让第一首进入“正在播放 → 暂停”状态，避免把测试建立在解析中态上
        await new Promise((r) => setTimeout(r, 10))
        player.audio.emit('playing')
        player.audio.pause()
        await new Promise((r) => setTimeout(r, 10))
        player.removeFromQueue(0)
        await new Promise((r) => setTimeout(r, 20))
        return {
          currentSongmid: player.current?.songmid,
          src: player.audio.src,
          paused: player.audio.paused,
          onlineSrcLoading: player.onlineSrcLoading,
        }
      })
      assert.equal(r.currentSongmid, '302')
      assert.equal(r.src, 'music://remote/302', '预载地址必须来自在线 trackSrc，不能是 music://track/负id')
      assert.equal(r.paused, true)
      assert.equal(r.onlineSrcLoading, false)
    })

    await t.test('restore drops negative IDs from IPC query and recomputes surviving index', async () => {
      const r = await runScenario(async () => {
        localStorage.setItem('lm.queue', JSON.stringify({ ids: [-1, 50, -2, 51], index: 1 }))
        const { player } = window.__createStores()
        await player.restore()
        return {
          index: player.index,
          currentId: player.current?.id,
          src: player.audio.src,
          queriedIds: window.__tauriCalls.find((c) => c.cmd === 'get_tracks_by_ids')?.args.ids,
        }
      })
      assert.deepEqual(r.queriedIds, [50, 51])
      assert.deepEqual({ index: r.index, currentId: r.currentId }, { index: 0, currentId: 50 })
      assert.ok(r.src.endsWith('/track/50'))
    })
  } finally {
    await browser.close()
    bundle.cleanup()
  }
})
