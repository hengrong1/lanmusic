import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import ts from 'typescript'
import { chromium } from '@playwright/test'

const workerJs = ts.transpileModule(
  fs.readFileSync(new URL('../../src/worker/sourceWorker.ts', import.meta.url), 'utf8'),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } },
).outputText

test('sourceWorker runs in real Chromium: sandbox, lifecycle and request bridge', async (t) => {
  let browser
  try {
    browser = await chromium.launch({ headless: true })
  } catch (err) {
    t.skip(`Chromium 未安装，跳过浏览器 Worker 测试：${String(err).split('\n')[0]}`)
    return
  }

  try {
    const page = await browser.newPage()
    const directHits = { count: 0 }
    // 用 Playwright 网络拦截提供同源页面与 Worker 脚本：全程不开任何本地监听端口
    await page.route('https://worker.test/**', async (route) => {
      const u = new URL(route.request().url())
      if (u.pathname === '/worker.js') {
        return route.fulfill({ status: 200, contentType: 'application/javascript', body: workerJs })
      }
      if (u.pathname === '/direct') {
        directHits.count++
        return route.fulfill({ status: 200, contentType: 'text/plain', body: 'secret' })
      }
      return route.fulfill({ status: 200, contentType: 'text/html', body: '<html><body>worker harness</body></html>' })
    })
    await page.goto('https://worker.test/')

    // 在页面内注入 Worker 驱动器（回调直接在页面上下文处理，减少跨进程往返）
    await page.evaluate(() => {
      window.__runScript = (script, { onHttp, scriptId = 1, timeoutMs = 6000 } = {}) =>
        new Promise((resolve) => {
          const w = new Worker('/worker.js', { type: 'module' })
          const events = []
          let settled = false
          const finish = (value) => {
            if (settled) return
            settled = true
            clearTimeout(timer)
            w.terminate()
            resolve({ ...value, events })
          }
          const timer = setTimeout(() => finish({ timeout: true }), timeoutMs)
          w.onmessage = (e) => {
            const msg = e.data
            events.push(msg)
            if (msg.type === 'inited') {
              // 故意在主线程一收到 ready 就立刻请求：旧实现此处 10/10 报「脚本未就绪」
              w.postMessage({
                type: 'request',
                reqId: 1,
                scriptId,
                source: 'kw',
                action: 'musicUrl',
                info: { type: '128k', musicInfo: { songmid: '1' } },
              })
            } else if (msg.type === 'http') {
              if (onHttp) {
                const resp = onHttp(msg)
                w.postMessage({ type: 'http-result', httpId: msg.httpId, resp })
              }
            } else if (msg.type === 'request-result') {
              finish({ reply: msg })
            } else if (msg.type === 'load-error') {
              finish({ loadError: msg.message })
            }
          }
          w.onerror = (e) => finish({ workerError: e.message })
          w.postMessage({ type: 'load', scriptId, script, meta: { name: 'test-source' } })
        })
    })

    await t.test('native network APIs are shadowed and direct fetch cannot bypass bridge', async () => {
      const r = await page.evaluate(async () => {
        return await window.__runScript(`
          const types = [typeof fetch, typeof importScripts, typeof indexedDB, typeof XMLHttpRequest, typeof WebSocket].join(',');
          lx.on(lx.EVENT_NAMES.request, () => Promise.resolve('https://example.com/' + types));
          lx.send(lx.EVENT_NAMES.inited, { sources: { kw: { type: 'music', actions: ['musicUrl'], qualitys: ['128k'] } } });
        `)
      })
      assert.equal(r.reply?.ok, true)
      assert.equal(r.reply?.result, 'https://example.com/undefined,undefined,undefined,undefined,undefined')

      const before = directHits.count
      const blocked = await page.evaluate(async () => {
        return await window.__runScript(`
          lx.on(lx.EVENT_NAMES.request, async () => { await fetch('https://worker.test/direct'); return 'https://example.com/leak'; });
          lx.send(lx.EVENT_NAMES.inited, { sources: { kw: { type: 'music', actions: ['musicUrl'], qualitys: ['128k'] } } });
        `)
      })
      assert.equal(blocked.reply?.ok, false)
      assert.equal(directHits.count, before, '脚本直接 fetch 必须失败，服务端不应收到直连请求')
    })

    await t.test('async inited ready-immediate-request race and global lx in async handler', async () => {
      for (let i = 0; i < 10; i++) {
        const r = await page.evaluate(async (n) => {
          return await window.__runScript(`
            lx.on(lx.EVENT_NAMES.request, async () => {
              await new Promise(r => setTimeout(r, 5));
              return 'https://example.com/' + lx.version + '/' + ${n};
            });
            (async () => {
              await new Promise(r => setTimeout(r, 25));
              lx.send(lx.EVENT_NAMES.inited, { sources: { kw: { type: 'music', actions: ['musicUrl'], qualitys: ['128k'] } } });
            })();
          `)
        }, i)
        assert.equal(r.reply?.ok, true, `第 ${i + 1} 次异步就绪后立即请求应成功`)
        assert.equal(r.reply?.result, `https://example.com/2.0.0/${i}`)
      }
    })

    await t.test('lx.request goes through host bridge and parses JSON body', async () => {
      const result = await page.evaluate(async () => {
        return await window.__runScript(`
          const { request, on, send, EVENT_NAMES } = lx;
          on(EVENT_NAMES.request, (info) => new Promise((resolve, reject) => {
            const cancel = request('https://bridge.test/api', {
              method: 'POST',
              headers: { 'content-type': 'application/json' },
              json: true,
              body: { mid: info.info.musicInfo.songmid },
            }, (err, resp, body) => {
              if (err) return reject(err);
              resolve('https://cdn.example.com/' + body.songId + '?ct=' + resp.statusCode);
            });
            if (typeof cancel !== 'function') return reject(new Error('request must return cancel fn'));
          }));
          send(EVENT_NAMES.inited, { sources: { kw: { type: 'music', actions: ['musicUrl'], qualitys: ['320k'] } } });
        `, {
          onHttp: (msg) => {
            window.__lastHttp = msg
            return {
              status: 200,
              statusMessage: 'OK',
              headers: [['content-type', 'application/json']],
              bodyB64: btoa(JSON.stringify({ songId: 'resolved-42' })),
              bodyText: JSON.stringify({ songId: 'resolved-42' }),
            }
          },
        })
      })
      assert.equal(result.reply?.ok, true)
      assert.equal(result.reply?.result, 'https://cdn.example.com/resolved-42?ct=200')
      const httpMsg = await page.evaluate(() => window.__lastHttp)
      assert.equal(httpMsg.url, 'https://bridge.test/api')
      assert.equal(httpMsg.options.method, 'POST')
      assert.equal(httpMsg.options.body.text, JSON.stringify({ mid: '1' }))
      assert.equal(httpMsg.options.timeout, 60000, '未指定正超时时默认 60000ms')
    })

    await t.test('script syntax error reports load-error without emitting inited', async () => {
      const r = await page.evaluate(async () => {
        return await window.__runScript('const broken = ;')
      })
      assert.equal(r.reply, undefined)
      assert.equal(typeof r.loadError, 'string')
      assert.ok(!r.events.some((e) => e.type === 'inited'))
    })
  } finally {
    await browser.close()
  }
})
