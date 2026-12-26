/**
 * 音源脚本 Worker 沙箱（洛雪自定义源脚本协议兼容）。
 *
 * 职责：
 * - 为每个脚本构造独立的 `lx` API 实例（EVENT_NAMES / on / send / request / utils），
 *   脚本在独立 Function 作用域内执行，互相隔离（const 声明不冲突、handler 各自归属）
 * - 宿主网络请求（musicUrl / lyric / pic）路由到脚本注册的 request 处理器，
 *   并按洛雪 preload.js 的口径做返回值硬校验（http(s)、长度上限等）
 * - 脚本的 HTTP 请求经主线程转发给 Rust（online_proxy_http），规避跨域
 *
 * 安全边界：
 * - Worker 内无 DOM / localStorage / Tauri IPC；fetch/XHR/WebSocket/importScripts/
 *   CacheStorage 等原生网络 API 在启动时以不可配置自有属性覆盖为 undefined，
 *   脚本的常规 HTTP 只能经 lx.request 走宿主转发
 * - 已知缺口：动态 import() 走模块加载通道、eval 走脚本编译通道，均不经过被
 *   移除的 fetch——恶意脚本理论上可借此加载远程 JS 再执行（新代码仍受上述
 *   已删 API 约束、无直接触网能力，但可复用 lx.request 桥发任意请求）。彻底
 *   封死需给 Worker 注入 CSP，而 module worker 的同源脚本响应在 Tauri 下无法
 *   按资产粒度加响应头，当前按桌面应用可接受的风险档位处理（脚本来历由用户
 *   把关，导入时展示元数据）
 * - 脚本间共享 worker 全局（Function 作用域隔离声明），恶意脚本仍可能干扰其他
 *   脚本的全局状态——与洛雪「一个脚本一个窗口」相比弱一档
 *
 * 消息协议（主线程 ⇄ worker）：
 *   → { type: 'load', scriptId, script, meta }
 *   → { type: 'request', reqId, scriptId, source, action, info }
 *   → { type: 'http-result', httpId, error?, resp? }
 *   ← { type: 'inited', scriptId, sources, openDevTools? }
 *   ← { type: 'load-error', scriptId, message }
 *   ← { type: 'request-result', reqId, ok, result? | error? }
 *   ← { type: 'http', httpId, url, options }
 *   ← { type: 'update-alert', scriptId, log, updateUrl? }
 */

// ---------------------------------------------------------------- 沙箱加固：移除脚本可直接触网的原生 API
// 注意：fetch / importScripts / indexedDB 等继承自原型链（部分并非实例自有属性），
// `delete self[key]` 会静默无效。必须在 globalThis 上定义不可配置的自有值属性覆盖原型，
// 脚本内直接调用 fetch()/importScripts() 才会抛错而不是绕过宿主网络桥直连。
for (const key of ['fetch', 'XMLHttpRequest', 'WebSocket', 'importScripts', 'Worker', 'SharedWorker', 'EventSource', 'Notification', 'indexedDB', 'caches']) {
  try {
    Object.defineProperty(globalThis, key, { value: undefined, writable: false, configurable: false })
  } catch {
    try {
      // 兜底：属性可写但 defineProperty 受限时至少改成 undefined
      // @ts-expect-error 动态覆盖 worker 全局
      self[key] = undefined
    } catch {
      /* ignore */
    }
  }
}

// ---------------------------------------------------------------- base64 / hex 工具（Buffer 底座）

const B64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
const B64_LOOKUP = new Map<string, number>()
for (let i = 0; i < B64_ALPHABET.length; i++) B64_LOOKUP.set(B64_ALPHABET[i], i)

function bytesToBase64(bytes: Uint8Array): string {
  let out = ''
  const len = bytes.length
  for (let i = 0; i < len; i += 3) {
    const b0 = bytes[i]
    const b1 = i + 1 < len ? bytes[i + 1] : 0
    const b2 = i + 2 < len ? bytes[i + 2] : 0
    out += B64_ALPHABET[b0 >> 2]
    out += B64_ALPHABET[((b0 & 3) << 4) | (b1 >> 4)]
    out += i + 1 < len ? B64_ALPHABET[((b1 & 15) << 2) | (b2 >> 6)] : '='
    out += i + 2 < len ? B64_ALPHABET[b2 & 63] : '='
  }
  return out
}

function base64ToBytes(str: string): Uint8Array {
  const clean = str.replace(/[^A-Za-z0-9+/]/g, '')
  const bytes: number[] = []
  let i = 0
  while (i < clean.length) {
    const c0 = B64_LOOKUP.get(clean[i]) ?? 0
    const has1 = i + 1 < clean.length
    const has2 = i + 2 < clean.length
    const has3 = i + 3 < clean.length
    const c1 = has1 ? B64_LOOKUP.get(clean[i + 1]) ?? 0 : 0
    const c2 = has2 ? B64_LOOKUP.get(clean[i + 2]) ?? 0 : 0
    const c3 = has3 ? B64_LOOKUP.get(clean[i + 3]) ?? 0 : 0
    bytes.push((c0 << 2) | (c1 >> 4))
    if (has2) bytes.push(((c1 & 15) << 4) | (c2 >> 2))
    if (has3) bytes.push(((c2 & 3) << 6) | c3)
    i += 4
  }
  return new Uint8Array(bytes)
}

const HEX_ALPHABET = '0123456789abcdef'
function bytesToHex(bytes: Uint8Array): string {
  let out = ''
  for (let i = 0; i < bytes.length; i++) {
    out += HEX_ALPHABET[bytes[i] >> 4] + HEX_ALPHABET[bytes[i] & 15]
  }
  return out
}
function hexToBytes(str: string): Uint8Array {
  const clean = str.length % 2 ? `0${str}` : str
  const out = new Uint8Array(clean.length / 2)
  for (let i = 0; i < out.length; i++) out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16)
  return out
}

const textEncoder = new TextEncoder()
const textDecoder = new TextDecoder('utf-8')

// ---------------------------------------------------------------- Buffer 兼容层（Node Buffer 子集，覆盖洛雪脚本常用面）

interface LMBuffer extends Uint8Array<ArrayBuffer> {
  toString(encoding?: string, start?: number, end?: number): string
  slice(start?: number, end?: number): LMBuffer
  indexOf(value: string | number | Uint8Array, byteOffset?: number): number
  equals(other: Uint8Array): boolean
  copy(target: Uint8Array, targetStart?: number, sourceStart?: number, sourceEnd?: number): number
  readUInt8(offset?: number): number
  readUInt16BE(offset?: number): number
  readUInt16LE(offset?: number): number
  readUInt32BE(offset?: number): number
  readUInt32LE(offset?: number): number
  writeUInt32BE(value: number, offset?: number): number
  writeUInt32LE(value: number, offset?: number): number
  toJSON(): { type: 'Buffer'; data: number[] }
}

function bufferToString(bytes: Uint8Array, encoding: string): string {
  switch (String(encoding).toLowerCase()) {
    case 'utf8':
    case 'utf-8':
      return textDecoder.decode(bytes)
    case 'base64':
    case 'b64':
      return bytesToBase64(bytes)
    case 'hex':
      return bytesToHex(bytes)
    case 'latin1':
    case 'binary':
    case 'ascii': {
      let out = ''
      for (let i = 0; i < bytes.length; i++) out += String.fromCharCode(bytes[i])
      return out
    }
    case 'ucs2':
    case 'ucs-2':
    case 'utf16le':
    case 'utf-16le': {
      let out = ''
      for (let i = 0; i + 1 < bytes.length; i += 2) {
        out += String.fromCharCode(bytes[i] | (bytes[i + 1] << 8))
      }
      return out
    }
    default:
      return textDecoder.decode(bytes)
  }
}

function bufferFromString(str: string, encoding: string): Uint8Array {
  switch (String(encoding).toLowerCase()) {
    case 'base64':
    case 'b64':
      return base64ToBytes(str)
    case 'hex':
      return hexToBytes(str)
    case 'latin1':
    case 'binary':
    case 'ascii': {
      const out = new Uint8Array(str.length)
      for (let i = 0; i < str.length; i++) out[i] = str.charCodeAt(i) & 255
      return out
    }
    case 'ucs2':
    case 'ucs-2':
    case 'utf16le':
    case 'utf-16le': {
      const out = new Uint8Array(str.length * 2)
      for (let i = 0; i < str.length; i++) {
        const c = str.charCodeAt(i)
        out[i * 2] = c & 255
        out[i * 2 + 1] = c >> 8
      }
      return out
    }
    // utf8 / utf-8 / 未知编码一律 utf8（与 Node 对常见用法的默认一致）
    default:
      return textEncoder.encode(str)
  }
}

function wrapBuffer(bytes: Uint8Array): LMBuffer {
  const buf = bytes as LMBuffer

  buf.toString = function (encoding = 'utf8', start = 0, end?: number) {
    const sub = buf.subarray(start, end ?? buf.length)
    return bufferToString(sub, encoding)
  }
  buf.slice = function (start = 0, end = buf.length) {
    const s = start < 0 ? buf.length + start : start
    const e = end < 0 ? buf.length + end : end
    return wrapBuffer(buf.subarray(s, e))
  }
  buf.indexOf = function (value, byteOffset = 0) {
    const needle =
      typeof value === 'string'
        ? textEncoder.encode(value)
        : typeof value === 'number'
          ? new Uint8Array([value])
          : value
    if (needle.length === 0 || needle.length > buf.length) return -1
    outer: for (let i = byteOffset; i <= buf.length - needle.length; i++) {
      for (let j = 0; j < needle.length; j++) {
        if (buf[i + j] !== needle[j]) continue outer
      }
      return i
    }
    return -1
  }
  buf.equals = function (other) {
    if (other.length !== buf.length) return false
    for (let i = 0; i < buf.length; i++) if (buf[i] !== other[i]) return false
    return true
  }
  buf.copy = function (target, targetStart = 0, sourceStart = 0, sourceEnd = buf.length) {
    const sub = buf.subarray(sourceStart, sourceEnd)
    target.set(sub, targetStart)
    return sub.length
  }
  buf.readUInt8 = (offset = 0) => buf[offset]
  buf.readUInt16BE = (offset = 0) => (buf[offset] << 8) | buf[offset + 1]
  buf.readUInt16LE = (offset = 0) => buf[offset] | (buf[offset + 1] << 8)
  buf.readUInt32BE = (offset = 0) =>
    ((buf[offset] << 24) | (buf[offset + 1] << 16) | (buf[offset + 2] << 8) | buf[offset + 3]) >>> 0
  buf.readUInt32LE = (offset = 0) =>
    (buf[offset] | (buf[offset + 1] << 8) | (buf[offset + 2] << 16) | (buf[offset + 3] << 24)) >>> 0
  buf.writeUInt32BE = function (value, offset = 0) {
    const v = value >>> 0
    buf[offset] = v >>> 24
    buf[offset + 1] = (v >>> 16) & 255
    buf[offset + 2] = (v >>> 8) & 255
    buf[offset + 3] = v & 255
    return offset + 4
  }
  buf.writeUInt32LE = function (value, offset = 0) {
    const v = value >>> 0
    buf[offset] = v & 255
    buf[offset + 1] = (v >>> 8) & 255
    buf[offset + 2] = (v >>> 16) & 255
    buf[offset + 3] = v >>> 24
    return offset + 4
  }
  buf.toJSON = () => ({ type: 'Buffer' as const, data: Array.from(buf) })
  return buf
}

const BUFFER_METHODS = wrapBuffer(new Uint8Array(0))

/** Node Buffer 子集（静态方法 + new 构造兼容）。工具面以洛雪 utils.buffer 为主：
 * from(...) 与 bufToString(buf, format)；额外补齐脚本常用的 toString/slice/concat。 */
const BufferShim = (function () {
  const Ctor = function (this: Record<string, unknown>, arg?: unknown) {
    const bytes =
      typeof arg === 'string'
        ? textEncoder.encode(arg)
        : arg instanceof Uint8Array
          ? new Uint8Array(arg)
          : new Uint8Array(0)
    const wrapped = wrapBuffer(bytes)
    Object.assign(this as object, wrapped as unknown as object)
  } as unknown as {
    from(...args: unknown[]): LMBuffer
    alloc(size: number, fill?: number | string | Uint8Array): LMBuffer
    allocUnsafe(size: number): LMBuffer
    concat(list: Uint8Array[], totalLength?: number): LMBuffer
    isBuffer(v: unknown): boolean
    byteLength(str: string, encoding?: string): number
  }

  Ctor.from = function (...args: unknown[]): LMBuffer {
    const [first, encoding] = args
    if (typeof first === 'string') return wrapBuffer(bufferFromString(first, String(encoding ?? 'utf8')))
    if (first instanceof ArrayBuffer) return wrapBuffer(new Uint8Array(first))
    if (ArrayBuffer.isView(first)) {
      const view = first as Uint8Array
      return wrapBuffer(new Uint8Array(view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength)))
    }
    if (Array.isArray(first)) return wrapBuffer(new Uint8Array(first as number[]))
    if (first && typeof (first as { length?: number }).length === 'number') {
      return wrapBuffer(Uint8Array.from(first as ArrayLike<number> as number[]))
    }
    return wrapBuffer(new Uint8Array(0))
  }
  Ctor.alloc = function (size: number, fill?: number | string | Uint8Array) {
    const out = new Uint8Array(Math.max(0, Math.floor(size)))
    if (fill !== undefined) {
      const f =
        typeof fill === 'string'
          ? bufferFromString(fill, 'utf8')
          : typeof fill === 'number'
            ? new Uint8Array([fill & 255])
            : fill
      if (f.length > 0) for (let i = 0; i < out.length; i++) out[i] = f[i % f.length]
    }
    return wrapBuffer(out)
  }
  Ctor.allocUnsafe = function (size: number) {
    return wrapBuffer(new Uint8Array(Math.max(0, Math.floor(size))))
  }
  Ctor.concat = function (list: Uint8Array[], totalLength?: number) {
    const total = totalLength ?? list.reduce((n, b) => n + b.length, 0)
    const out = new Uint8Array(total)
    let offset = 0
    for (const item of list) {
      if (offset >= total) break
      out.set(item.subarray(0, total - offset), offset)
      offset += item.length
    }
    return wrapBuffer(out)
  }
  Ctor.isBuffer = (v: unknown) => !!v && (v as LMBuffer).toString === BUFFER_METHODS.toString
  Ctor.byteLength = (str: string, encoding?: string) => bufferFromString(str, String(encoding ?? 'utf8')).length
  return Ctor
})()

// ---------------------------------------------------------------- MD5

const MD5_SHIFTS = [
  7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
  5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
  4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
  6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
]
const MD5_K = new Uint32Array(64)
for (let i = 0; i < 64; i++) MD5_K[i] = Math.floor(Math.abs(Math.sin(i + 1)) * 4294967296)

/** MD5：输入字节 → 16 字节摘要 */
function md5Bytes(input: Uint8Array): Uint8Array {
  const rotl = (x: number, c: number) => ((x << c) | (x >>> (32 - c))) >>> 0
  const origLen = input.length
  const bitLenLo = (origLen * 8) >>> 0
  const bitLenHi = Math.floor((origLen * 8) / 4294967296) >>> 0
  const paddedLen = (((origLen + 8) >> 6) + 1) << 6
  const data = new Uint8Array(paddedLen)
  data.set(input)
  data[origLen] = 0x80
  const dv = new DataView(data.buffer)
  dv.setUint32(paddedLen - 8, bitLenLo, true)
  dv.setUint32(paddedLen - 4, bitLenHi, true)

  let a0 = 0x67452301
  let b0 = 0xefcdab89
  let c0 = 0x98badcfe
  let d0 = 0x10325476

  for (let chunk = 0; chunk < paddedLen; chunk += 64) {
    const M = new Uint32Array(16)
    for (let i = 0; i < 16; i++) M[i] = dv.getUint32(chunk + i * 4, true)
    let A = a0
    let B = b0
    let C = c0
    let D = d0
    for (let i = 0; i < 64; i++) {
      let F: number
      let g: number
      if (i < 16) {
        F = (B & C) | (~B & D)
        g = i
      } else if (i < 32) {
        F = (D & B) | (~D & C)
        g = (5 * i + 1) % 16
      } else if (i < 48) {
        F = B ^ C ^ D
        g = (3 * i + 5) % 16
      } else {
        F = C ^ (B | ~D)
        g = (7 * i) % 16
      }
      F = (F + A + MD5_K[i] + M[g]) >>> 0
      const nA = D
      const nD = C
      const nC = B
      const nB = (B + rotl(F, MD5_SHIFTS[i])) >>> 0
      A = nA
      B = nB
      C = nC
      D = nD
    }
    a0 = (a0 + A) >>> 0
    b0 = (b0 + B) >>> 0
    c0 = (c0 + C) >>> 0
    d0 = (d0 + D) >>> 0
  }

  const out = new Uint8Array(16)
  const odv = new DataView(out.buffer)
  odv.setUint32(0, a0, true)
  odv.setUint32(4, b0, true)
  odv.setUint32(8, c0, true)
  odv.setUint32(12, d0, true)
  return out
}

/** 洛雪 utils.crypto.md5：返回 hex 小写（与 node digest('hex') 一致） */
function md5Hex(str: string | Uint8Array): string {
  const bytes = typeof str === 'string' ? textEncoder.encode(str) : str
  return bytesToHex(md5Bytes(bytes))
}

// ---------------------------------------------------------------- AES（ECB/CBC，PKCS7，128/192/256）

const AES_SBOX = new Uint8Array([
  0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
  0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
  0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
  0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
  0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
  0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
  0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
  0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
  0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
  0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
  0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
  0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
  0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
  0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
  0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
  0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
])
const AES_INV_SBOX = new Uint8Array(256)
for (let i = 0; i < 256; i++) AES_INV_SBOX[AES_SBOX[i]] = i
const AES_RCON = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36, 0x6c, 0xd8, 0xab, 0x4d]

/** 密钥扩展：返回 Nb*Nr+4 个 4 字节字（平铺为 Uint32Array） */
function aesKeyExpansion(key: Uint8Array): Uint32Array {
  const nk = key.length / 4
  const nr = nk + 6
  const total = 4 * (nr + 1)
  const w = new Uint32Array(total)
  const dv = new DataView(key.buffer, key.byteOffset, key.byteLength)
  for (let i = 0; i < nk; i++) w[i] = dv.getUint32(i * 4)
  for (let i = nk; i < total; i++) {
    let temp = w[i - 1]
    if (i % nk === 0) {
      // RotWord + SubWord + Rcon
      temp =
        ((AES_SBOX[(temp >>> 16) & 255] << 24) |
          (AES_SBOX[(temp >>> 8) & 255] << 16) |
          (AES_SBOX[temp & 255] << 8) |
          AES_SBOX[(temp >>> 24) & 255]) >>>
        0
      temp = (temp ^ ((AES_RCON[i / nk - 1] << 24) >>> 0)) >>> 0
    } else if (nk > 6 && i % nk === 4) {
      temp =
        ((AES_SBOX[(temp >>> 24) & 255] << 24) |
          (AES_SBOX[(temp >>> 16) & 255] << 16) |
          (AES_SBOX[(temp >>> 8) & 255] << 8) |
          AES_SBOX[temp & 255]) >>>
        0
    }
    w[i] = (w[i - nk] ^ temp) >>> 0
  }
  return w
}

function xtime(x: number): number {
  return ((x << 1) ^ ((x & 0x80) ? 0x1b : 0)) & 0xff
}

function aesEncryptBlock(block: Uint8Array, w: Uint32Array, nr: number, out: Uint8Array, outOff: number): void {
  const s = new Uint8Array(16)
  s.set(block)
  // AddRoundKey(0)
  for (let c = 0; c < 4; c++) {
    const k = w[c]
    s[c * 4] ^= (k >>> 24) & 255
    s[c * 4 + 1] ^= (k >>> 16) & 255
    s[c * 4 + 2] ^= (k >>> 8) & 255
    s[c * 4 + 3] ^= k & 255
  }
  for (let round = 1; round <= nr; round++) {
    // SubBytes
    for (let i = 0; i < 16; i++) s[i] = AES_SBOX[s[i]]
    // ShiftRows（列主序：state[r][c] = s[c*4+r]）
    let t: number
    t = s[1]; s[1] = s[5]; s[5] = s[9]; s[9] = s[13]; s[13] = t
    t = s[2]; s[2] = s[10]; s[10] = t
    t = s[6]; s[6] = s[14]; s[14] = t
    t = s[15]; s[15] = s[11]; s[11] = s[7]; s[7] = s[3]; s[3] = t
    // MixColumns（最后一轮跳过）
    if (round !== nr) {
      for (let c = 0; c < 4; c++) {
        const i = c * 4
        const a0 = s[i]
        const a1 = s[i + 1]
        const a2 = s[i + 2]
        const a3 = s[i + 3]
        // 标准 MixColumns：b0=2a0⊕3a1⊕a2⊕a3，b1=a0⊕2a1⊕3a2⊕a3，b2=a0⊕a1⊕2a2⊕3a3，
        // b3=3a0⊕a1⊕a2⊕2a3。GF(2^8) 里 3·x = xtime(x) ⊕ x——⚠️ 此前写成 (x<<1) ⊕ xtime(x)，
        // x<0x80 时两项相同异或为 0（系数丢失），x≥0x80 时泄漏高位，密文完全错误
        s[i] = (xtime(a0) ^ xtime(a1) ^ a1 ^ a2 ^ a3) & 0xff
        s[i + 1] = (a0 ^ xtime(a1) ^ xtime(a2) ^ a2 ^ a3) & 0xff
        s[i + 2] = (a0 ^ a1 ^ xtime(a2) ^ xtime(a3) ^ a3) & 0xff
        s[i + 3] = (xtime(a0) ^ a0 ^ a1 ^ a2 ^ xtime(a3)) & 0xff
      }
    }
    // AddRoundKey
    for (let c = 0; c < 4; c++) {
      const k = w[round * 4 + c]
      s[c * 4] ^= (k >>> 24) & 255
      s[c * 4 + 1] ^= (k >>> 16) & 255
      s[c * 4 + 2] ^= (k >>> 8) & 255
      s[c * 4 + 3] ^= k & 255
    }
  }
  out.set(s, outOff)
}

function aesDecryptBlock(block: Uint8Array, w: Uint32Array, nr: number, out: Uint8Array, outOff: number): void {
  const s = new Uint8Array(16)
  s.set(block)
  // AddRoundKey(nr)
  for (let c = 0; c < 4; c++) {
    const k = w[nr * 4 + c]
    s[c * 4] ^= (k >>> 24) & 255
    s[c * 4 + 1] ^= (k >>> 16) & 255
    s[c * 4 + 2] ^= (k >>> 8) & 255
    s[c * 4 + 3] ^= k & 255
  }
  for (let round = nr - 1; round >= 0; round--) {
    // InvShiftRows
    let t: number
    t = s[13]; s[13] = s[9]; s[9] = s[5]; s[5] = s[1]; s[1] = t
    t = s[10]; s[10] = s[2]; s[2] = t
    t = s[14]; s[14] = s[6]; s[6] = t
    t = s[3]; s[3] = s[7]; s[7] = s[11]; s[11] = s[15]; s[15] = t
    // InvSubBytes
    for (let i = 0; i < 16; i++) s[i] = AES_INV_SBOX[s[i]]
    // AddRoundKey(round)
    for (let c = 0; c < 4; c++) {
      const k = w[round * 4 + c]
      s[c * 4] ^= (k >>> 24) & 255
      s[c * 4 + 1] ^= (k >>> 16) & 255
      s[c * 4 + 2] ^= (k >>> 8) & 255
      s[c * 4 + 3] ^= k & 255
    }
    // InvMixColumns（round 0 跳过）
    if (round !== 0) {
      for (let c = 0; c < 4; c++) {
        const i = c * 4
        const a0 = s[i]
        const a1 = s[i + 1]
        const a2 = s[i + 2]
        const a3 = s[i + 3]
        const mul = (x: number, n: number) => {
          let r = 0
          let cur = x
          let add = n
          while (add > 0) {
            if (add & 1) r ^= cur
            cur = xtime(cur)
            add >>= 1
          }
          return r
        }
        s[i] = mul(a0, 14) ^ mul(a1, 11) ^ mul(a2, 13) ^ mul(a3, 9)
        s[i + 1] = mul(a0, 9) ^ mul(a1, 14) ^ mul(a2, 11) ^ mul(a3, 13)
        s[i + 2] = mul(a0, 13) ^ mul(a1, 9) ^ mul(a2, 14) ^ mul(a3, 11)
        s[i + 3] = mul(a0, 11) ^ mul(a1, 13) ^ mul(a2, 9) ^ mul(a3, 14)
      }
    }
  }
  out.set(s, outOff)
}

function asBytes(v: string | Uint8Array): Uint8Array {
  return typeof v === 'string' ? textEncoder.encode(v) : v
}

/** 解析 openssl 模式名（aes-{128,192,256}-{ecb,cbc,cfb,cfb8,ctr,ofb}[...后缀]） */
function parseAesMode(mode: string): { nr: number; bits: number; mode: 'ecb' | 'cbc' | 'cfb' | 'cfb8' | 'ctr' | 'ofb' } | null {
  const m = /^aes-(128|192|256)-(ecb|cbc|cfb8|cfb|ctr|ofb)\b/i.exec(String(mode))
  if (!m) return null
  const bits = Number(m[1])
  const nr = bits / 32 + 6
  return { nr, bits, mode: m[2].toLowerCase() as 'ecb' | 'cbc' | 'cfb' | 'cfb8' | 'ctr' | 'ofb' }
}

function pkcs7Pad(data: Uint8Array): Uint8Array {
  const pad = 16 - (data.length % 16)
  const out = new Uint8Array(data.length + pad)
  out.set(data)
  out.fill(pad, data.length)
  return out
}

function pkcs7Unpad(data: Uint8Array): Uint8Array {
  if (!data.length) return data
  const pad = data[data.length - 1]
  if (pad < 1 || pad > 16 || pad > data.length) throw new Error('解密结果填充非法（密钥或模式可能不匹配）')
  for (let i = data.length - pad; i < data.length; i++) {
    if (data[i] !== pad) throw new Error('解密结果填充非法（密钥或模式可能不匹配）')
  }
  return data.subarray(0, data.length - pad)
}

// ---------------------------------------------------------------- 流模式（CFB/CFB8/CTR/OFB）

/** CFB：寄存器 = ECB(寄存器)，输出 = 数据 ⊕ 寄存器流；寄存器左移段长后回填密文（加解密同式） */
function aesCfb(data: Uint8Array, w: Uint32Array, nr: number, iv: Uint8Array, encrypt: boolean, segment: number): Uint8Array {
  const out = new Uint8Array(data.length)
  const reg = new Uint8Array(iv)
  const ks = new Uint8Array(16)
  const feed = encrypt ? out : data
  for (let pos = 0; pos < data.length; pos += segment) {
    const seg = Math.min(segment, data.length - pos)
    aesEncryptBlock(reg, w, nr, ks, 0)
    for (let i = 0; i < seg; i++) out[pos + i] = data[pos + i] ^ ks[i]
    reg.copyWithin(0, seg)
    for (let i = 0; i < seg; i++) reg[reg.length - seg + i] = feed[pos + i]
  }
  return out
}

/** CTR：计数器整块大端 +1 生成密钥流，输出 = 数据 ⊕ 密钥流（加解密同式） */
function aesCtr(data: Uint8Array, w: Uint32Array, nr: number, counter: Uint8Array): Uint8Array {
  const out = new Uint8Array(data.length)
  const ctr = new Uint8Array(counter)
  const ks = new Uint8Array(16)
  for (let off = 0; off < data.length; off += 16) {
    aesEncryptBlock(ctr, w, nr, ks, 0)
    const n = Math.min(16, data.length - off)
    for (let i = 0; i < n; i++) out[off + i] = data[off + i] ^ ks[i]
    for (let i = 15; i >= 0; i--) {
      ctr[i] = (ctr[i] + 1) & 0xff
      if (ctr[i] !== 0) break
    }
  }
  return out
}

/** OFB：密钥流自身不断 ECB 前移，输出 = 数据 ⊕ 密钥流（加解密同式） */
function aesOfb(data: Uint8Array, w: Uint32Array, nr: number, iv: Uint8Array): Uint8Array {
  const out = new Uint8Array(data.length)
  const ks = new Uint8Array(iv)
  const blk = new Uint8Array(16)
  for (let off = 0; off < data.length; off += 16) {
    aesEncryptBlock(ks, w, nr, blk, 0)
    const n = Math.min(16, data.length - off)
    for (let i = 0; i < n; i++) out[off + i] = data[off + i] ^ blk[i]
    ks.set(blk)
  }
  return out
}

/** AES 加密（洛雪 utils.crypto.aesEncrypt：Buffer, mode, key, iv → Buffer） */
function aesEncrypt(data: string | Uint8Array, mode: string, key: string | Uint8Array, iv?: string | Uint8Array): Uint8Array {
  const parsed = parseAesMode(mode)
  if (!parsed) throw new Error(`不支持的 AES 模式: ${mode}（支持 aes-128/192/256-cbc/ecb/cfb/cfb8/ctr/ofb）`)
  const keyBytes = asBytes(key)
  // 密钥长度 = 位数 / 8（aes-128/192/256 → 16/24/32 字节）。
  // ⚠️ 此前误写成 nr*4+16（aes-128 算出 56）——所有合法密钥都被拒，
  // 任何用 utils.crypto.aesEncrypt 的脚本必然抛异常（表现为洛雪能跑这里不能）
  if (keyBytes.length !== parsed.bits / 8) {
    throw new Error(`AES 密钥长度应为 ${parsed.bits / 8} 字节，实际 ${keyBytes.length}`)
  }
  const w = aesKeyExpansion(keyBytes)
  const ivBytes = asBytes(iv ?? '')
  if (parsed.mode === 'cfb' || parsed.mode === 'cfb8' || parsed.mode === 'ctr' || parsed.mode === 'ofb') {
    if (ivBytes.length !== 16) throw new Error(`${parsed.mode} 模式 IV 应为 16 字节，实际 ${ivBytes.length}`)
    const dataBytes = asBytes(data)
    const seg = parsed.mode === 'cfb8' ? 1 : 16
    if (parsed.mode === 'cfb' || parsed.mode === 'cfb8') return aesCfb(dataBytes, w, parsed.nr, ivBytes, true, seg)
    if (parsed.mode === 'ctr') return aesCtr(dataBytes, w, parsed.nr, ivBytes)
    return aesOfb(dataBytes, w, parsed.nr, ivBytes)
  }
  const plain = pkcs7Pad(asBytes(data))
  const out = new Uint8Array(plain.length)
  let prev = new Uint8Array(16)
  if (parsed.mode === 'cbc') {
    if (ivBytes.length !== 16) throw new Error(`CBC 模式 IV 应为 16 字节，实际 ${ivBytes.length}`)
    prev = new Uint8Array(ivBytes)
  }
  for (let off = 0; off < plain.length; off += 16) {
    const block = plain.subarray(off, off + 16)
    if (parsed.mode === 'cbc') {
      const xored = new Uint8Array(16)
      for (let i = 0; i < 16; i++) xored[i] = block[i] ^ prev[i]
      aesEncryptBlock(xored, w, parsed.nr, out, off)
      prev.set(out.subarray(off, off + 16))
    } else {
      aesEncryptBlock(block, w, parsed.nr, out, off)
    }
  }
  return out
}

/** AES 解密（洛雪官方 API 无此方法，为第三方脚本兼容补齐） */
function aesDecrypt(data: string | Uint8Array, mode: string, key: string | Uint8Array, iv?: string | Uint8Array): Uint8Array {
  const parsed = parseAesMode(mode)
  if (!parsed) throw new Error(`不支持的 AES 模式: ${mode}（支持 aes-128/192/256-cbc/ecb/cfb/cfb8/ctr/ofb）`)
  const keyBytes = asBytes(key)
  if (keyBytes.length !== parsed.bits / 8) {
    throw new Error(`AES 密钥长度应为 ${parsed.bits / 8} 字节，实际 ${keyBytes.length}`)
  }
  const w = aesKeyExpansion(keyBytes)
  const ivBytes = asBytes(iv ?? '')
  if (parsed.mode === 'cfb' || parsed.mode === 'cfb8' || parsed.mode === 'ctr' || parsed.mode === 'ofb') {
    if (ivBytes.length !== 16) throw new Error(`${parsed.mode} 模式 IV 应为 16 字节，实际 ${ivBytes.length}`)
    const dataBytes = asBytes(data)
    const seg = parsed.mode === 'cfb8' ? 1 : 16
    if (parsed.mode === 'cfb' || parsed.mode === 'cfb8') return aesCfb(dataBytes, w, parsed.nr, ivBytes, false, seg)
    if (parsed.mode === 'ctr') return aesCtr(dataBytes, w, parsed.nr, ivBytes)
    return aesOfb(dataBytes, w, parsed.nr, ivBytes)
  }
  const cipher = asBytes(data)
  if (cipher.length === 0 || cipher.length % 16 !== 0) throw new Error('AES 密文长度必须是 16 的倍数')
  const out = new Uint8Array(cipher.length)
  let prev = new Uint8Array(16)
  if (parsed.mode === 'cbc') {
    if (ivBytes.length !== 16) throw new Error(`CBC 模式 IV 应为 16 字节，实际 ${ivBytes.length}`)
    prev = new Uint8Array(ivBytes)
  }
  for (let off = 0; off < cipher.length; off += 16) {
    const block = new Uint8Array(16)
    aesDecryptBlock(cipher.subarray(off, off + 16), w, parsed.nr, block, 0)
    if (parsed.mode === 'cbc') {
      for (let i = 0; i < 16; i++) block[i] ^= prev[i]
      prev.set(cipher.subarray(off, off + 16))
    }
    out.set(block, off)
  }
  return pkcs7Unpad(out)
}

// ---------------------------------------------------------------- RSA（PKCS#1 v1.5，BigInt）

/** 最小 ASN.1 DER 解析：返回 [tag, contentStart, contentLength] 并推进 offset */
function derRead(bytes: Uint8Array, offset: number): { tag: number; start: number; len: number; next: number } {
  const tag = bytes[offset]
  let pos = offset + 1
  let len = bytes[pos++]
  if (len & 0x80) {
    const n = len & 0x7f
    len = 0
    for (let i = 0; i < n; i++) len = (len << 8) | bytes[pos++]
  }
  return { tag, start: pos, len, next: pos + len }
}

function bytesToBigInt(bytes: Uint8Array): bigint {
  let v = 0n
  for (const b of bytes) v = (v << 8n) | BigInt(b)
  return v
}

function bigIntToBytes(v: bigint, len: number): Uint8Array {
  const out = new Uint8Array(len)
  for (let i = len - 1; i >= 0; i--) {
    out[i] = Number(v & 0xffn)
    v >>= 8n
  }
  return out
}

function modPow(base: bigint, exp: bigint, mod: bigint): bigint {
  let result = 1n
  let b = base % mod
  let e = exp
  while (e > 0n) {
    if (e & 1n) result = (result * b) % mod
    b = (b * b) % mod
    e >>= 1n
  }
  return result
}

/** 解析 RSA 公钥（PEM/裸 base64 DER，兼容 PKCS#1 与 SPKI 两种封装） */
function parseRsaPublicKey(key: string): { n: bigint; e: bigint } {
  let b64 = String(key).trim()
  if (b64.includes('-----')) {
    b64 = b64
      .replace(/-----BEGIN [^-]+-----/, '')
      .replace(/-----END [^-]+-----/, '')
      .replace(/\s+/g, '')
  }
  const der = base64ToBytes(b64)
  const top = derRead(der, 0)
  if (top.tag !== 0x30) throw new Error('RSA 公钥格式非法（顶层不是 SEQUENCE）')
  const first = derRead(der, top.start)
  if (first.tag === 0x30) {
    // SPKI：SEQUENCE { SEQUENCE { OID, ... }, BITSTRING { RSAPublicKey } }
    const bit = derRead(der, first.next)
    if (bit.tag !== 0x03) throw new Error('RSA 公钥格式非法（SPKI 缺少 BITSTRING）')
    const inner = derRead(der, bit.start + 1) // 跳过 BITSTRING 的 unused-bits 字节
    const nField = derRead(der, inner.start)
    const eField = derRead(der, nField.next)
    return {
      n: bytesToBigInt(der.subarray(nField.start, nField.start + nField.len)),
      e: bytesToBigInt(der.subarray(eField.start, eField.start + eField.len)),
    }
  }
  if (first.tag === 0x02) {
    // PKCS#1：SEQUENCE { INTEGER n, INTEGER e }
    const eField = derRead(der, first.next)
    return {
      n: bytesToBigInt(der.subarray(first.start, first.start + first.len)),
      e: bytesToBigInt(der.subarray(eField.start, eField.start + eField.len)),
    }
  }
  throw new Error('RSA 公钥格式非法')
}

/** RSA 加密（洛雪 utils.crypto.rsaEncrypt 语义，见 lx-music-desktop userApi/renderer/preload.js）：
 *  明文前补零到模长后**裸加密**（node publicEncrypt({ padding: RSA_NO_PADDING })），
 *  无 PKCS#1 填充——此前误实现为 PKCS#1 v1.5，密文与洛雪完全不同，
 *  依赖它做请求签名/票据的中转服务一律拒绝（race 链失败） */
function rsaEncrypt(data: string | Uint8Array, key: string): Uint8Array {
  const { n, e } = parseRsaPublicKey(key)
  const k = (n.toString(16).length + 1) >> 1 // 模数字节长度（向上取整）
  const msg = asBytes(data)
  if (msg.length > k) throw new Error('RSA 明文过长')
  const m = bytesToBigInt(msg)
  const c = modPow(m, e, n)
  return bigIntToBytes(c, k)
}

// ---------------------------------------------------------------- zlib（CompressionStream / DecompressionStream）

async function streamTransform(bytes: Uint8Array, format: 'deflate' | 'gzip' | 'deflate-raw', compress: boolean): Promise<Uint8Array> {
  const Ctor = compress
    ? (globalThis as { CompressionStream?: new (f: string) => unknown }).CompressionStream
    : (globalThis as { DecompressionStream?: new (f: string) => unknown }).DecompressionStream
  if (!Ctor) throw new Error('当前 WebView 不支持 zlib 流式转换')
  // @ts-expect-error 运行时流式 API 的泛型
  const stream = new Blob([bytes as BlobPart]).stream().pipeThrough(new Ctor(format))
  const buf = await new Response(stream).arrayBuffer()
  return new Uint8Array(buf)
}

// ---------------------------------------------------------------- lx API 构造与消息协议

interface WorkerMeta {
  name?: string
  description?: string
  author?: string
  version?: string
  homepage?: string
  /** 脚本原文（洛雪 currentScriptInfo.rawScript） */
  rawScript?: string
}

interface ScriptInstance {
  scriptId: number
  requestHandler: ((args: { source: string; action: string; info: unknown }) => Promise<unknown>) | null
  inited: boolean
  updateAlertShown: boolean
  meta: WorkerMeta
  /** 本实例的 lx API（请求 handler 执行前重新绑定全局 lx，支持异步 handler 动态引用） */
  api?: unknown
  /** 已校验通过的 inited 载荷：暂不对外发送，等 activeScripts 注册后再发，消除就绪竞态 */
  initData?: { sources: unknown; openDevTools: boolean }
  /** 通知 handleLoad 脚本已调用 send(inited)，替代 50ms 轮询 */
  notifyInited?: () => void
}

const EVENT_NAMES = { request: 'request', inited: 'inited', updateAlert: 'updateAlert' } as const

const activeScripts = new Map<number, ScriptInstance>()

// 脚本 console → 主线程日志转发：混淆脚本的单链错误只打到 console（race/chain 包装
// 会吞掉异常），这些输出是「洛雪能跑这里不能」类问题的唯一现场线索。
// 转发同时保留原行为（脚本可能依赖自己的输出做调试）。
// 上限：此前脚本刷 console 只影响调试器，转发后新增了 postMessage + 落盘两条输出面，
// 防病态脚本 console 死循环把日志撑爆；到限后停止转发（原生输出仍在）。
let forwardedLogs = 0
const MAX_FORWARDED_LOGS = 300
for (const level of ['log', 'info', 'warn', 'error', 'debug'] as const) {
  const native = console[level].bind(console)
  console[level] = (...args: unknown[]) => {
    native(...args)
    if (forwardedLogs >= MAX_FORWARDED_LOGS) return
    forwardedLogs++
    if (forwardedLogs === MAX_FORWARDED_LOGS) {
      post({
        type: 'log',
        level: 'warn',
        msg: `脚本 console 转发已达上限（${MAX_FORWARDED_LOGS} 条），后续输出不再写入日志`,
      })
      return
    }
    try {
      const text = args
        .map((a) => (typeof a === 'string' ? a : JSON.stringify(a) ?? String(a)))
        .join(' ')
        .slice(0, 400)
      post({ type: 'log', level: level === 'debug' ? 'info' : level, msg: text })
    } catch {
      /* 序列化失败不影响原输出 */
    }
  }
}
let httpSeq = 0

function post(msg: Record<string, unknown>): void {
  self.postMessage(msg)
}

/** 洛雪 preload.js 口径的返回值硬校验 */
function verifyRequestResult(action: string, res: unknown): unknown {
  if (action === 'musicUrl' || action === 'pic') {
    if (typeof res !== 'string' || res.length > 2048 || !/^https?:/.test(res)) {
      throw new Error('failed')
    }
    return res
  }
  if (action === 'lyric') {
    if (typeof res !== 'object' || res === null || typeof (res as { lyric?: unknown }).lyric !== 'string') {
      throw new Error('failed')
    }
    const r = res as { lyric: string; tlyric?: unknown; rlyric?: unknown; lxlyric?: unknown }
    const pick = (v: unknown, max: number) => (typeof v === 'string' && v.length < max ? v : null)
    return {
      lyric: r.lyric.length <= 51200 ? r.lyric : null,
      tlyric: pick(r.tlyric, 5120),
      rlyric: pick(r.rlyric, 5120),
      lxlyric: pick(r.lxlyric, 8192),
    }
  }
  return res
}

/** 为脚本构造独立的 lx API 实例 */
function createLxApi(instance: ScriptInstance) {
  const pendingAlert = () => instance.updateAlertShown
  return {
    // 洛雪桌面版 preload.js 报 2.0.0：混淆脚本常按版本分支选新/旧接口，报旧版本会走错策略
    version: '2.0.0',
    env: 'desktop',
    EVENT_NAMES,
    currentScriptInfo: { ...instance.meta },
    on(eventName: string, handler: (args: { source: string; action: string; info: unknown }) => Promise<unknown>) {
      if (eventName !== EVENT_NAMES.request) {
        // 洛雪口径：on/send 均返回 Promise
        return Promise.reject(new Error('The event is not supported: ' + eventName))
      }
      instance.requestHandler = handler
      return Promise.resolve()
    },
    send(eventName: string, datas?: Record<string, unknown>) {
      // 洛雪口径：send 返回 Promise（inited 重复调用 reject）
      return new Promise<void>((resolve, reject) => {
        if (eventName === EVENT_NAMES.inited) {
          if (instance.inited) return reject(new Error('Script is inited'))
          const rawSources = datas?.sources
          if (!datas || typeof rawSources !== 'object' || rawSources === null) {
            return reject(new Error('Missing required parameter init info'))
          }
          // sources 先做一次 JSON 净化：脚本上报对象里若混入函数等不可克隆值，
          // postMessage 会抛 DataCloneError 直接炸掉脚本装载
          let sources: unknown = {}
          try {
            sources = JSON.parse(JSON.stringify(rawSources))
          } catch {
            sources = {}
          }
          // 此处不向主线程发 inited：主线程一收到就会标记 ready 并可能立刻派请求。
          // 先存起来并唤醒 handleLoad，由它完成 activeScripts.set 后再发出。
          instance.initData = { sources, openDevTools: datas.openDevTools === true }
          instance.inited = true
          instance.notifyInited?.()
          resolve()
        } else if (eventName === EVENT_NAMES.updateAlert) {
          if (pendingAlert()) throw new Error('updateAlert 每次运行脚本只能调用一次')
          instance.updateAlertShown = true
          const data = datas as { log?: unknown; updateUrl?: unknown } | undefined
          if (!data || typeof data.log !== 'string') throw new Error('parameter format error.')
          post({
            type: 'update-alert',
            scriptId: instance.scriptId,
            log: data.log.slice(0, 1024),
            updateUrl: typeof data.updateUrl === 'string' ? data.updateUrl.slice(0, 1024) : null,
          })
          resolve()
        } else {
          reject(new Error('The event is not supported: ' + eventName))
        }
      })
    },
    request(url: string, options: Record<string, unknown> | undefined, callback: (err: Error | null, resp?: unknown, body?: unknown) => void) {
      const httpId = ++httpSeq
      const o = options || {}
      const headers = serializeHeaders(o.headers)
      const hasContentType = () => headers.some(([k]) => k.toLowerCase() === 'content-type')
      // needle 语义对齐：
      // - body：string 原样；Buffer → b64；object → json:true 时 JSON（带 content-type），
      //   否则按 form-urlencoded 序列化（needle 对未开 json 的对象 body 即此行为）
      // - form → urlencoded；formData → multipart。
      // 全部在 worker 内**完整序列化**为可结构化克隆的载荷（对象可能含函数/Buffer
      // 等不可克隆值，原样 postMessage 会抛 DataCloneError）。
      let body: { text?: string; b64?: string } | null = null
      const rawBody = o.body
      if (typeof rawBody === 'string') {
        body = { text: rawBody }
      } else if (rawBody instanceof Uint8Array) {
        body = { b64: bytesToBase64(rawBody) }
      } else if (rawBody && typeof rawBody === 'object') {
        if (o.json === true) {
          body = { text: JSON.stringify(rawBody) }
          if (!hasContentType()) headers.push(['content-type', 'application/json'])
        } else {
          body = {
            text: Object.entries(rawBody as Record<string, unknown>)
              .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(formValueText(v))}`)
              .join('&'),
          }
          if (!hasContentType()) headers.push(['content-type', 'application/x-www-form-urlencoded'])
        }
      }
      if (!body && o.form && typeof o.form === 'object') {
        const pairs = Object.entries(o.form as Record<string, unknown>).map(
          ([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(formValueText(v))}`,
        )
        body = { text: pairs.join('&') }
        if (!hasContentType()) headers.push(['content-type', 'application/x-www-form-urlencoded'])
      }
      if (!body && o.formData && typeof o.formData === 'object') {
        const entries = serializeFormEntries(o.formData)
        const boundary = `----LanMusicBoundary${Date.now().toString(16)}${Math.floor(Math.random() * 1e8).toString(16)}`
        const chunks: Uint8Array[] = []
        const pushText = (s: string) => chunks.push(textEncoder.encode(s))
        for (const e of entries) {
          pushText(`--${boundary}\r\nContent-Disposition: form-data; name="${e.key}"`)
          if (typeof e.b64 === 'string') {
            pushText('\r\nContent-Type: application/octet-stream\r\n\r\n')
            chunks.push(base64ToBytes(e.b64))
            pushText('\r\n')
          } else {
            pushText(`\r\n\r\n${e.text ?? ''}\r\n`)
          }
        }
        pushText(`--${boundary}--\r\n`)
        body = { b64: bytesToBase64(concatBytes(chunks)) }
        if (!hasContentType()) headers.push(['content-type', `multipart/form-data; boundary=${boundary}`])
      }
      post({
        type: 'http',
        httpId,
        url: String(url),
        options: {
          method: typeof o.method === 'string' ? o.method : 'GET',
          headers,
          body,
          timeout:
            typeof o.timeout === 'number' && Number.isFinite(o.timeout) && o.timeout > 0
              ? Math.min(o.timeout, 60000)
              : 60000,
        },
      })
      httpCallbacks.set(httpId, callback)
      return () => {
        httpCallbacks.delete(httpId)
        post({ type: 'http-cancel', httpId })
      }
    },
    utils: {
      buffer: {
        from: (...args: unknown[]) => BufferShim.from(...args),
        bufToString: (buf: Uint8Array, format?: string) =>
          bufferToString(buf, format ?? 'utf8'),
      },
      crypto: {
        md5: (str: string | Uint8Array) => md5Hex(str),
        aesEncrypt: (buffer: string | Uint8Array, mode: string, key: string | Uint8Array, iv?: string | Uint8Array) => {
          try {
            return wrapBuffer(aesEncrypt(buffer, mode, key, iv))
          } catch (err) {
            // 加密失败要留痕：脚本 race/chain 的单链错误都会被脚本自己吞掉，
            // 只有这里能看到「哪个模式/密钥长度不支持」这类根因
            post({ type: 'log', level: 'warn', msg: `aesEncrypt 失败 mode=${mode}: ${(err as Error)?.message ?? err}` })
            throw err
          }
        },
        aesDecrypt: (buffer: string | Uint8Array, mode: string, key: string | Uint8Array, iv?: string | Uint8Array) => {
          try {
            return wrapBuffer(aesDecrypt(buffer, mode, key, iv))
          } catch (err) {
            post({ type: 'log', level: 'warn', msg: `aesDecrypt 失败 mode=${mode}: ${(err as Error)?.message ?? err}` })
            throw err
          }
        },
        rsaEncrypt: (buffer: string | Uint8Array, key: string) => {
          try {
            return wrapBuffer(rsaEncrypt(buffer, key))
          } catch (err) {
            post({ type: 'log', level: 'warn', msg: `rsaEncrypt 失败: ${(err as Error)?.message ?? err}` })
            throw err
          }
        },
        randomBytes: (size: number) => {
          const out = new Uint8Array(Math.max(0, Math.floor(size)))
          crypto.getRandomValues(out)
          return wrapBuffer(out)
        },
      },
      zlib: {
        inflate: (buf: Uint8Array) => streamTransform(buf, 'deflate', false).then(wrapBuffer),
        deflate: (buf: Uint8Array) => streamTransform(buf, 'deflate', true).then(wrapBuffer),
        gunzip: (buf: Uint8Array) => streamTransform(buf, 'gzip', false).then(wrapBuffer),
        gzip: (buf: Uint8Array) => streamTransform(buf, 'gzip', true).then(wrapBuffer),
      },
    },
  }
}

/** form/formData 值 → 文本（needle 只支持 string/number/boolean，其余兜底 JSON） */
function formValueText(v: unknown): string {
  if (v === null || v === undefined) return ''
  if (typeof v === 'string') return v
  if (typeof v === 'number' || typeof v === 'boolean') return String(v)
  try {
    return JSON.stringify(v) ?? ''
  } catch {
    return String(v)
  }
}

function concatBytes(list: Uint8Array[]): Uint8Array {
  const total = list.reduce((n, b) => n + b.length, 0)
  const out = new Uint8Array(total)
  let off = 0
  for (const b of list) {
    out.set(b, off)
    off += b.length
  }
  return out
}

type HttpCallback = (err: Error | null, resp?: unknown, body?: unknown) => void
const httpCallbacks = new Map<number, HttpCallback>()

type HeaderValue = string | number | { b64: string }
function serializeHeaders(headers: unknown): [string, string][] {
  const out: [string, string][] = []
  if (!headers || typeof headers !== 'object') return out
  for (const [k, v] of Object.entries(headers as Record<string, HeaderValue>)) {
    if (typeof v === 'string') out.push([k, v])
    else if (typeof v === 'number') out.push([k, String(v)])
    else if (v && typeof v === 'object' && 'b64' in v) {
      out.push([k, bytesToBase64(base64ToBytes(v.b64))])
    }
  }
  return out
}

/** form/formData 值 → 可传输形态 */
function serializeFormEntries(form: unknown): { key: string; text?: string; b64?: string }[] {
  const out: { key: string; text?: string; b64?: string }[] = []
  if (!form || typeof form !== 'object') return out
  for (const [k, v] of Object.entries(form as Record<string, unknown>)) {
    if (typeof v === 'string') out.push({ key: k, text: v })
    else if (typeof v === 'number' || typeof v === 'boolean') out.push({ key: k, text: String(v) })
    else if (v instanceof Uint8Array) out.push({ key: k, b64: bytesToBase64(v) })
    else {
      try {
        out.push({ key: k, text: JSON.stringify(v) })
      } catch {
        /* skip */
      }
    }
  }
  return out
}

// ---------------------------------------------------------------- 主线程 → worker 消息处理

/** 脚本装载串行队列：onmessage 事件会在 await 点交错，必须用 promise 链保证
 * 逐个完成（每个脚本的 lx 实例互相独立，但装载过程共享 globalThis.lx 注入位） */
let loadChain: Promise<void> = Promise.resolve()

async function handleLoad(scriptId: number, script: string, meta: WorkerMeta): Promise<void> {
  let notifyInited!: () => void
  const initDone = new Promise<void>((resolve) => {
    notifyInited = resolve
  })
  const instance: ScriptInstance = {
    scriptId,
    requestHandler: null,
    inited: false,
    updateAlertShown: false,
    meta,
    notifyInited,
  }
  instance.meta = { ...meta, rawScript: script }
  const api = createLxApi(instance)
  instance.api = api
  const g = self as unknown as { lx?: unknown; window?: { lx?: unknown } | undefined }
  const prevLx = g.lx
  const prevWindow = g.window
  g.lx = api
  g.window = { lx: api } // 兼容个别写 window.lx 的脚本
  const failLoad = (message: string) => {
    activeScripts.delete(scriptId)
    if (g.lx === api) {
      g.lx = prevLx
      g.window = prevWindow
    }
    post({ type: 'load-error', scriptId, message })
  }
  try {
    // Function 包装：const/var 声明留在脚本自己的作用域，运行期 globalThis.lx 指向本脚本 API
    const fn = new Function('globalThis', 'self', 'window', 'document', 'navigator', 'location', 'localStorage', script)
    fn(self, self, g.window, undefined, undefined, undefined, undefined)
  } catch (err) {
    if (!instance.inited) {
      failLoad(err instanceof Error ? err.message : String(err))
      return
    }
  }
  // 等待 inited（洛雪无超时上限，这里给 30s 防呆；事件通知而非轮询）
  let timer: ReturnType<typeof setTimeout> | undefined
  const initedOk = await Promise.race([
    initDone.then(() => true),
    new Promise<boolean>((resolve) => {
      timer = setTimeout(() => resolve(false), 30000)
    }),
  ]).finally(() => {
    if (timer !== undefined) clearTimeout(timer)
  })
  if (!initedOk || !instance.inited) {
    failLoad('脚本初始化超时（未发送 inited 事件）')
    return
  }
  // 关键顺序：先注册 handler 实例，再通知主线程 ready。主线程收到 ready 后立刻发来的
  // request 就一定能命中 activeScripts；同时保留全局 lx 绑定供脚本异步回调动态引用。
  activeScripts.set(scriptId, instance)
  g.lx = api
  g.window = { lx: api }
  post({
    type: 'inited',
    scriptId: instance.scriptId,
    sources: instance.initData?.sources ?? {},
    openDevTools: instance.initData?.openDevTools === true,
  })
}

/** 深净化为可结构化克隆的普通对象（脚本返回值/上报值可能带函数、Proxy 等） */
function clonePlain<T>(v: T): T {
  try {
    return JSON.parse(JSON.stringify(v ?? null)) as T
  } catch {
    return null as unknown as T
  }
}

function handleAppRequest(reqId: number, scriptId: number, source: string, action: string, info: unknown): void {
  const instance = activeScripts.get(scriptId)
  const reply = (ok: boolean, payload?: unknown, error?: string) => {
    // 净化后再 post：payload（如 lyric 对象）带不可克隆值时降级为错误回包
    try {
      post({ type: 'request-result', reqId, ok, result: ok ? clonePlain(payload) : undefined, error: ok ? undefined : error })
    } catch {
      post({ type: 'request-result', reqId, ok: false, error: '脚本返回值无法序列化' })
    }
  }
  if (!instance) {
    reply(false, undefined, '脚本未就绪')
    return
  }
  if (!instance.requestHandler) {
    reply(false, undefined, 'Request event is not defined')
    return
  }
  try {
    // 重新绑定本脚本 lx 引用：脚本 handler 内可能在 await 之后通过全局 lx 调 utils/request
    const g = self as unknown as { lx?: unknown; window?: { lx?: unknown } }
    g.lx = instance.api
    if (g.window) g.window.lx = instance.api
    else g.window = { lx: instance.api }
    const ret = instance.requestHandler({ source, action, info })
    Promise.resolve(ret)
      .then((res) => {
        try {
          reply(true, verifyRequestResult(action, res))
        } catch (err) {
          reply(false, undefined, err instanceof Error ? err.message : String(err))
        }
      })
      .catch((err) => reply(false, undefined, err instanceof Error ? err.message : String(err)))
  } catch (err) {
    reply(false, undefined, err instanceof Error ? err.message : String(err))
  }
}

function handleHttpResult(msg: { httpId: number; error?: { message?: string } | null; resp?: { status: number; statusMessage: string; headers: [string, string][]; bodyB64: string; bodyText: string | null } | null }): void {
  const cb = httpCallbacks.get(msg.httpId)
  if (!cb) return
  httpCallbacks.delete(msg.httpId)
  if (msg.error) {
    cb(new Error(msg.error.message || '网络请求失败'))
    return
  }
  const resp = msg.resp
  if (!resp) {
    cb(new Error('空响应'))
    return
  }
  const raw = BufferShim.from(resp.bodyB64, 'base64')
  // needle 语义：body 先按 JSON 解析，失败回退字符串
  let body: unknown = resp.bodyText ?? ''
  if (typeof body === 'string' && body.length) {
    try {
      body = JSON.parse(body)
    } catch {
      /* 保持字符串 */
    }
  }
  const headers: Record<string, string> = {}
  for (const [k, v] of resp.headers) headers[k.toLowerCase()] = v
  cb(null, {
    statusCode: resp.status,
    statusMessage: resp.statusMessage,
    headers,
    bytes: raw.length,
    raw,
    body,
  }, body)
}

self.onmessage = (e: MessageEvent) => {
  const msg = e.data as Record<string, unknown>
  switch (msg.type) {
    case 'load':
      loadChain = loadChain
        .then(() => handleLoad(Number(msg.scriptId), String(msg.script), (msg.meta ?? {}) as WorkerMeta))
        .catch(() => {})
      break
    case 'request':
      handleAppRequest(Number(msg.reqId), Number(msg.scriptId), String(msg.source), String(msg.action), msg.info)
      break
    case 'http-result':
      handleHttpResult(msg as Parameters<typeof handleHttpResult>[0])
      break
    default:
      break
  }
}

export {}
