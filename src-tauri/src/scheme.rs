//! `music://` 与 `cover://` 自定义协议。
//!
//! 前端 <audio> 的 src 指向 music://track/{id}（Windows 上为 http://music.localhost/track/{id}）。
//! 支持两类来源的统一路由：
//! - local  → 直接读本地文件流
//! - webdav → reqwest 代理转发（附带 Basic 认证，规避 WebView 跨域/凭证暴露）
//!
//! WebDAV 下载复用 network::webdav 的 HTTP 客户端。
//! macOS 上 WebView 解不了的格式（Ogg 系）先经 transcode 转码为 WAV 再供流。

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::OnceLock;

use tauri::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
};
use tauri::http::{Request, Response, StatusCode};
use tauri::{AppHandle, Emitter, Manager, Runtime, UriSchemeContext, UriSchemeResponder};

use crate::network;

/// 单次响应的最大体积：即使客户端请求未封顶的 Range（bytes=start-），
/// 也只返回该大小的数据，媒体引擎会自动发起后续 Range 请求。
const CHUNK: u64 = 2 * 1024 * 1024;

/// 跨域响应必须显式暴露的头。前端的 fetch（应用源 tauri.localhost → 音频源
/// music.localhost）是跨域请求，只能读到 CORS 安全名单内的头；Content-Range
/// 不在名单里，不 expose 的话 JS 端 headers.get() 恒为 null——响度分析拿不到
/// 文件总大小，就会低估需要拉取的字节数（实测只解码出 14s 的前奏）。
const CORS_EXPOSE_HEADERS: &str = "Content-Range, Content-Length, Accept-Ranges";

pub fn music_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let resp = music_handle(app, req);
        let _ = responder.respond(resp);
    });
}

pub fn cover_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let resp = cover_handle(app, req);
        let _ = responder.respond(resp);
    });
}

/// 自定义背景协议：bg://file/{name}（Windows 上为 http://bg.localhost/file/{name}）。
/// 文件由 set_background_image 复制到数据目录 {app_data_dir}/backgrounds/，文件名带时间戳，
/// 因此可以放心 immutable 长缓存（换图 = 换文件名）。
pub fn bg_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let resp = bg_handle(app, req);
        let _ = responder.respond(resp);
    });
}

fn bg_handle<R: Runtime>(app: AppHandle<R>, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    // 兼容两种 URL 形态（与 parse_id 同源思路）：
    // - Windows: http://bg.localhost/file/bg-1.png → path = "/file/bg-1.png"
    // - macOS/Linux: bg://file/bg-1.png → host = "file"，path = "/bg-1.png"
    let name = if req.uri().host() == Some("file") {
        req.uri().path().trim_start_matches('/').to_string()
    } else {
        req.uri()
            .path()
            .trim_start_matches('/')
            .strip_prefix("file/")
            .unwrap_or("")
            .to_string()
    };
    // 白名单字符：只放行 bg-<毫秒>.<ext> 形态，杜绝路径穿越
    let valid = !name.is_empty()
        && name.starts_with("bg-")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !valid {
        return not_found();
    }
    let full = app
        .path()
        .app_data_dir()
        .unwrap_or_default()
        .join("backgrounds")
        .join(&name);
    match std::fs::read(&full) {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, sniff_image_mime(&bytes))
            .header(CACHE_CONTROL, "public, max-age=31536000, immutable")
            .header("Access-Control-Allow-Origin", "*")
            .body(bytes)
            .unwrap_or_else(|_| server_error()),
        Err(_) => not_found(),
    }
}

fn music_handle<R: Runtime>(app: AppHandle<R>, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    // 在线音源代理：music://remote/{token}（Windows: http://music.localhost/remote/{token}）。
    // token 由 online_proxy_register 命令登记（脚本解析出的播放地址 + 附加请求头），
    // 代理转发 Range 并按 CHUNK 封顶，与 WebDAV 路径行为一致。
    if let Some(token) = parse_remote_token(&req, "remote") {
        let Some(target) = crate::online::proxy_target(&token) else {
            return not_found();
        };
        let range = req
            .headers()
            .get(RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        // macOS：WKWebView 解不了裸 FLAC/Ogg 流（实测 fLaC + audio/x-flac → code=4），
        // 首块嗅探命中后转码为 WAV 供流（与本地/WebDAV 的 Ogg 策略一致）；
        // Windows/Linux 媒体栈原生支持，直接代理转发。
        #[cfg(target_os = "macos")]
        {
            return serve_remote_macos(&app, &target, &token, range.as_deref());
        }
        #[cfg(not(target_os = "macos"))]
        {
            return proxy_response_with_headers(&target.url, range.as_deref(), &target.headers);
        }
    }
    let Some(id) = parse_id(&req, "track") else {
        return not_found();
    };
    if id <= 0 {
        return not_found();
    }
    let range = req
        .headers()
        .get(RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    route_track(&app, id, range.as_deref())
}

/// 解析 track id 并按来源类型路由（协议与共享服务端共用）
pub(crate) fn route_track<R: Runtime>(
    app: &AppHandle<R>,
    id: i64,
    range: Option<&str>,
) -> Response<Vec<u8>> {
    let state = app.state::<crate::state::AppState>();
    let Ok(conn) = state.db.lock() else {
        return server_error();
    };
    let row = conn.query_row(
        "SELECT t.path, t.format, t.file_size, s.kind, s.base_path, s.base_url, s.config, s.id
         FROM tracks t JOIN sources s ON s.id = t.source_id
         WHERE t.id = ?1",
        [id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        },
    );
    let (rel, format, size, kind, base_path, base_url, config, source_id) = match row {
        Ok(v) => v,
        Err(_) => {
            // 关键日志：播不了的排查起点。DB 查不到该 id = 行已被删（扫描移除/手动移除）
            // 而前端还持有旧 id（队列快照），或 DB 本身损坏。
            log::warn!("music:// 曲目 {id} 未在库中，返回 404");
            return not_found();
        }
    };
    drop(conn);

    match kind.as_str() {
        "local" => {
            let Some(base) = base_path else {
                return not_found();
            };
            let full = PathBuf::from(base).join(&rel);
            // macOS：WKWebView 解不了 Ogg(Vorbis/Opus)，先转码为 WAV 再按文件供流（见 transcode.rs）
            #[cfg(target_os = "macos")]
            {
                if crate::transcode::needs_transcode(format.as_deref()) {
                    let fingerprint = std::fs::metadata(&full)
                        .map(|m| {
                            let mtime = m
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            format!("{}-{mtime}", m.len())
                        })
                        .unwrap_or_else(|_| "na".to_string());
                    return match std::fs::read(&full) {
                        Ok(bytes) => {
                            crate::transcode::serve_transcoded(app, id, &fingerprint, &bytes, range)
                        }
                        Err(_) => not_found(),
                    };
                }
            }
            let Ok(file) = std::fs::File::open(&full) else {
                // 关键日志：库里有行但文件打不开（被移动/删除/盘未挂载/权限变化），
                // 是本地曲目「播不了」的最常见根因；顺带记录真实拼接路径便于比对。
                log::warn!("music:// 本地文件打不开 track {id}: {}", full.display());
                return not_found();
            };
            // 优先用打开文件的真实长度：扫描后文件变大时，DB 里的 file_size 会让
            // Content-Length 超过实际可读字节（响应体被截短、头部与内容矛盾）
            let size = file
                .metadata()
                .map(|m| m.len())
                .ok()
                .filter(|n| *n > 0)
                .unwrap_or(size.max(0) as u64);
            serve_file_response(file, mime_of(format.as_deref()), size, range)
        }
        "webdav" => {
            let Some(base) = base_url else {
                return not_found();
            };
            let Ok(mut bu) = url::Url::parse(&base) else {
                return not_found();
            };
            if !bu.path().ends_with('/') {
                bu.set_path(&format!("{}/", bu.path()));
            }
            let Some(url) = bu.join(&rel).ok().map(|u| u.to_string()) else {
                return not_found();
            };
            let webdav_auth = network::webdav::Auth::from_source(config.as_deref(), source_id);
            let auth = match &webdav_auth {
                Some(a) => ProxyAuth::Basic(a.username.clone(), a.password.clone()),
                None => ProxyAuth::None,
            };
            // macOS：WKWebView 解不了 Ogg(Vorbis/Opus)，整文件下载后转码为 WAV 供流（见 transcode.rs）
            #[cfg(target_os = "macos")]
            {
                if crate::transcode::needs_transcode(format.as_deref()) {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    std::hash::Hasher::write(&mut hasher, url.as_bytes());
                    let fingerprint =
                        format!("{:016x}-{}", std::hash::Hasher::finish(&hasher), size);
                    return match network::webdav::download(
                        &bu.join(&rel).unwrap_or_else(|_| bu.clone()),
                        webdav_auth.as_ref(),
                        None,
                    ) {
                        Ok(bytes) => {
                            crate::transcode::serve_transcoded(app, id, &fingerprint, &bytes, range)
                        }
                        Err(_) => bad_gateway(),
                    };
                }
            }
            proxy_response(&url, range, auth)
        }
        _ => not_found(),
    }
}

/// 带本地文件流响应（支持 Range，2MB 分块封顶）
pub(crate) fn serve_file_response(
    mut file: std::fs::File,
    mime: &'static str,
    size: u64,
    range_header: Option<&str>,
) -> Response<Vec<u8>> {
    match range_header.and_then(|s| parse_range(s, size)) {
        Some((start, end)) => {
            if file.seek(SeekFrom::Start(start)).is_err() {
                return server_error();
            }
            let len = (end - start + 1) as usize;
            // 批量读：Read::bytes() 是逐字节 read（每字节一次系统调用），2MB 分块在
            // SMB/NAS 上要好几秒；read_to_end 走大缓冲，同一块是毫秒级。
            // 响度分析要连续拉十几个分块，这个差异直接决定分析能否在超时内跑完。
            let mut data = Vec::with_capacity(len);
            match file.take(len as u64).read_to_end(&mut data) {
                Ok(_) => Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(CONTENT_TYPE, mime)
                    .header(ACCEPT_RANGES, "bytes")
                    .header(CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, size))
                    .header(CONTENT_LENGTH, data.len())
                    .header(CACHE_CONTROL, "no-store")
                    .header("Access-Control-Allow-Origin", "*")
                    .header("Access-Control-Expose-Headers", CORS_EXPOSE_HEADERS)
                    .body(data)
                    .unwrap_or_else(|_| server_error()),
                Err(_) => server_error(),
            }
        }
        // 无 Range 头：小文件整文件返回；大文件仅返回前 CHUNK（与带 Range 路径一致），
        // 并返回 206 + Content-Range，告知客户端后续自行续传（避免大文件一次性进内存 OOM）
        None => {
            let capped = size.min(CHUNK);
            let mut data = Vec::with_capacity(capped as usize);
            match file.take(capped).read_to_end(&mut data) {
                Ok(_) => {
                    let full = (size > 0 && data.len() as u64 == size) || size == 0;
                    let mut b = Response::builder();
                    if full {
                        b = b.status(StatusCode::OK);
                    } else {
                        let start = 0u64;
                        let end = (data.len() as u64).saturating_sub(1);
                        b = b
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, size));
                    }
                    b.header(CONTENT_TYPE, mime)
                        .header(ACCEPT_RANGES, "bytes")
                        .header(CONTENT_LENGTH, data.len())
                        .header(CACHE_CONTROL, "no-store")
                        .header("Access-Control-Allow-Origin", "*")
                        .header("Access-Control-Expose-Headers", CORS_EXPOSE_HEADERS)
                        .body(data)
                        .unwrap_or_else(|_| server_error())
                }
                Err(_) => server_error(),
            }
        }
    }
}

// ---------------------------------------------------------------- 远程代理

pub(crate) enum ProxyAuth {
    None,
    Basic(String, String),
}

/// 兜底路径：原样字节流 + Range（transcode 失败时降级使用，协议行为与 serve_file_response 一致）。
/// 唯一调用方是 macOS 的 transcode 模块，加同样 cfg 避免 Windows 构建报 dead_code。
#[cfg(target_os = "macos")]
pub(crate) fn serve_raw(data: &[u8], range_header: Option<&str>) -> Response<Vec<u8>> {
    let size = data.len() as u64;
    let mime = "application/octet-stream";
    match range_header.and_then(|s| parse_range(s, size)) {
        Some((start, end)) => {
            let s = start as usize;
            let e = (end + 1) as usize;
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(CONTENT_TYPE, mime)
                .header(ACCEPT_RANGES, "bytes")
                .header(CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, size))
                .header(CONTENT_LENGTH, e - s)
                .header(CACHE_CONTROL, "no-store")
                .header("Access-Control-Allow-Origin", "*")
                .header("Access-Control-Expose-Headers", CORS_EXPOSE_HEADERS)
                .body(data[s..e].to_vec())
                .unwrap_or_else(|_| server_error())
        }
        None => Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, mime)
            .header(ACCEPT_RANGES, "bytes")
            .header(CONTENT_LENGTH, size)
            .header(CACHE_CONTROL, "no-store")
            .header("Access-Control-Allow-Origin", "*")
            .header("Access-Control-Expose-Headers", CORS_EXPOSE_HEADERS)
            .body(data.to_vec())
            .unwrap_or_else(|_| server_error()),
    }
}

/// 经 Rust 代理远程音频流：转发 Range 并按 CHUNK 封顶，附带认证头。
fn client() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("构建 HTTP 客户端失败")
    })
}

fn cap_open_range(r: &str) -> String {
    // 所有范围形态统一封顶到 CHUNK，避免远端按原始 Range 返回 Content-Range
    // 而本地 take(CHUNK) 截断后 Content-Length 与之矛盾：
    // - bytes=N-   → bytes=N-{N+CHUNK-1}
    // - bytes=N-M  → bytes=N-{min(M, N+CHUNK-1)}
    // - bytes=-N   → bytes=-{min(N, CHUNK)}（后缀范围取末尾更少字节，Content-Range 会如实回告）
    // 无法解析/非法的范围原样转发（远端会返回 416，代理降级为 not_found）
    if let Some(rest) = r.strip_prefix("bytes=") {
        if let Some((start, end)) = rest.split_once('-') {
            if start.trim().is_empty() {
                // 后缀范围：限制请求的末尾字节数
                if let Ok(n) = end.trim().parse::<u64>() {
                    let capped = n.min(CHUNK);
                    if capped > 0 {
                        return format!("bytes=-{capped}");
                    }
                }
            } else if let Ok(s) = start.trim().parse::<u64>() {
                let limit = s.saturating_add(CHUNK - 1);
                let capped_end = if end.trim().is_empty() {
                    Some(limit)
                } else {
                    end.trim().parse::<u64>().ok().map(|m| m.min(limit))
                };
                if let Some(e) = capped_end {
                    if e >= s {
                        return format!("bytes={s}-{e}");
                    }
                }
            }
        }
    }
    r.to_string()
}

/// 从 Content-Range 响应头中提取 total size（如 "bytes 0-2097151/12345678" → Some(12345678)）；
/// 形如 "bytes 0-2097151/*"（未知 total）或非法格式返回 None。
fn extract_content_range_total(cr: &str) -> Option<u64> {
    let slash = cr.rfind('/')?;
    let total_str = cr[slash + 1..].trim();
    if total_str == "*" {
        return None;
    }
    total_str.parse::<u64>().ok()
}

/// 从客户端 Range 请求提取 start 偏移（cap_open_range 已做封顶，不影响 start 值本身）。
/// 后缀范围（bytes=-N）无法确定 start（依赖远端 total），返回 None。
fn extract_range_start(range: Option<&str>) -> Option<u64> {
    let rest = range?.trim().strip_prefix("bytes=")?;
    let (a, _) = rest.split_once('-')?;
    if a.trim().is_empty() {
        return None;
    }
    a.trim().parse::<u64>().ok()
}

pub(crate) fn proxy_response(
    url: &str,
    client_range: Option<&str>,
    auth: ProxyAuth,
) -> Response<Vec<u8>> {
    let mut headers: Vec<(String, String)> = Vec::new();
    if let ProxyAuth::Basic(u, p) = &auth {
        // Basic 认证头（凭证不落日志：只在这里拼进请求，url 本身不含凭证）
        use base64::Engine as _;
        let cred = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
        headers.push(("Authorization".to_string(), format!("Basic {cred}")));
    }
    proxy_response_with_headers(url, client_range, &headers)
}

/// macOS：在线 FLAC/Ogg 流转码供流。缓存键用曲目身份（cache_key，前端传
/// 「脚本|平台|歌id|音质」；缺省退回 URL 哈希）——播放 token 每次都会换新，
/// 绝不能进缓存键，否则同一首歌重复播放永远 miss、每次都重新下载转码。
/// 首次播放：首块嗅探（proxy_send_inner 返回魔数判定）→ 标记 token → 全量下载
/// → transcode 解码为 WAV（按曲目身份缓存）→ 按文件 + Range 供流；
/// 再次播放/后续分块：入口直查缓存命中即供流，不再嗅探与下载。
#[cfg(target_os = "macos")]
fn serve_remote_macos<R: Runtime>(
    app: &AppHandle<R>,
    target: &crate::online::ProxyTarget,
    token: &str,
    range: Option<&str>,
) -> Response<Vec<u8>> {
    let (key, fingerprint) = transcode_cache_key(target);
    // 转码缓存命中：直接按 Range 供流。同一首歌再次播放（新 token、无标记）走这里，
    // 跳过首块嗅探、全量下载与解码，秒开
    if let Some(wav) = crate::transcode::cached_wav_path(app, key, &fingerprint) {
        if let Ok(file) = std::fs::File::open(&wav) {
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            return serve_file_response(file, "audio/wav", size, range);
        }
    }
    if crate::online::proxy_transcode_marked(token) {
        // 标记过但缓存文件丢失（极少数：会话内被清理）：重新全量下载并转码
        return match crate::online::fetch_remote_full(&target.url, &target.headers) {
            Ok(bytes) => crate::transcode::serve_transcoded(app, key, &fingerprint, &bytes, range),
            Err(_) => bad_gateway(),
        };
    }
    let is_first_chunk = extract_range_start(range).map(|s| s == 0).unwrap_or(true);
    let (resp, sniff_transcode) =
        proxy_send_inner(build_proxy_request(&target.url, range, &target.headers), &target.url, range);
    if is_first_chunk && sniff_transcode {
        crate::online::mark_proxy_transcode(token);
        log::info!("music:// 在线流为 FLAC/Ogg（WKWebView 不可解码），全量下载并转码为 WAV: {token}");
        // 转码需要数秒（下载 20MB+ + 解码）：通知前端展示「转码中」反馈
        let _ = app.emit(crate::online::TRANSCODE_EVENT, serde_json::json!({ "phase": "start" }));
        let t0 = std::time::Instant::now();
        return match crate::online::fetch_remote_full(&target.url, &target.headers) {
            Ok(full) => {
                let resp = crate::transcode::serve_transcoded(app, key, &fingerprint, &full, range);
                let _ = app.emit(
                    crate::online::TRANSCODE_EVENT,
                    serde_json::json!({ "phase": "done", "ms": t0.elapsed().as_millis() }),
                );
                resp
            }
            Err(e) => {
                // 转码下载失败：降级返回原始代理响应（大概率仍不可播，但不更糟）
                log::warn!("music:// 在线转码全量下载失败: {e}");
                resp
            }
        };
    }
    resp
}

/// 代理目标 → 转码缓存键 (track_id, fingerprint)：
/// 优先曲目身份键（cache_key），缺省退回 URL；各自经 DefaultHasher 哈希。
/// 哈希仅会话内稳定即可——WAV 缓存本来就只存活一个会话（启动时清空）。
#[cfg(target_os = "macos")]
fn transcode_cache_key(target: &crate::online::ProxyTarget) -> (i64, String) {
    let src = target.cache_key.as_deref().unwrap_or(&target.url);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hasher::write(&mut hasher, src.as_bytes());
    let h = std::hash::Hasher::finish(&hasher);
    (h as i64, format!("{h:016x}"))
}

/// 构造代理上游请求（统一 Range 封顶与附带头）
fn build_proxy_request(
    url: &str,
    client_range: Option<&str>,
    extra_headers: &[(String, String)],
) -> reqwest::blocking::RequestBuilder {
    let mut req = client().get(url);
    for (k, v) in extra_headers {
        let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) else {
            continue;
        };
        req = req.header(name, value);
    }
    if let Some(r) = client_range {
        req = req.header(RANGE, cap_open_range(r));
    }
    req
}

/// 经 Rust 代理远程流（在线音源 / WebDAV 共用）：转发 Range 并按 CHUNK 封顶。
/// extra_headers 为下游请求附带头（WebDAV Basic 认证 / 在线源的 Referer、UA 等）。
pub(crate) fn proxy_response_with_headers(
    url: &str,
    client_range: Option<&str>,
    extra_headers: &[(String, String)],
) -> Response<Vec<u8>> {
    proxy_send_inner(build_proxy_request(url, client_range, extra_headers), url, client_range).0
}

/// 发送代理请求并按 CHUNK 封顶构造响应；返回 (响应, 首块是否为 FLAC/Ogg)。
/// 后者供 macOS 在线转码兜底判定（WKWebView 解不了裸 FLAC/Ogg 流）。
fn proxy_send_inner(
    req: reqwest::blocking::RequestBuilder,
    url: &str,
    client_range: Option<&str>,
) -> (Response<Vec<u8>>, bool) {
    let Ok(resp) = req.send() else {
        // 关键日志：远端完全连不上（DNS/超时/连接被掐），WebDAV 曲目播不了时先看这条
        log::warn!("music:// 远端请求失败（网络错误）: {url}");
        return (bad_gateway(), false);
    };
    let status = resp.status();
    // 在线音源排查关键观测：成功路径也要留痕（host + 状态 + 本次分块字节数），
    // 否则「解析成功但播不出」时无法区分是代理没被请求还是远端返回了坏内容
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| "?".to_string());
    log::info!("music:// 代理 {host} HTTP {status} (range={:?})", client_range.is_some());
    if !(status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT) {
        // 429 = OpenList 的 WebDAV 认证失败锁定（按 IP 计次，锁 5 分钟）；
        // 5xx = 上游暂时故障。两者都属于「稍后再试」，回 503 而不是 404，
        // 否则播放器会把限流误判成「文件不存在」。
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            log::warn!("music:// 远端暂时不可用（限流/上游故障）{url}: HTTP {status}");
            return (service_unavailable(), false);
        }
        // 404/403 等：文件确实不在或无权限，播放器按「不可用」处理
        log::warn!("music:// 远端拒绝请求 {url}: HTTP {status}");
        return (not_found(), false);
    }
    let content_range: Option<String> = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // 转发上游 Content-Type：WKWebView 的媒体引擎对无扩展名的自定义协议 URL
    // （music://remote/{token}）完全依赖响应 MIME 选解码器——缺 Content-Type
    // 会直接 media error code=4（SRC_NOT_SUPPORTED）。实测酷我 CDN 返回
    // audio/mpeg，不转发就播不出来（2026-12-25）
    let upstream_content_type: Option<reqwest::header::HeaderValue> =
        resp.headers().get(CONTENT_TYPE).cloned();

    // 最多缓冲 CHUNK 字节，超出部分截断（客户端会继续请求后续 Range）
    let mut resp = resp;
    let mut buf = Vec::new();
    let _ = (&mut resp).take(CHUNK).read_to_end(&mut buf);
    let buf_len = buf.len() as u64;

    // 基于本地实际截断字节数重写 Content-Range，保证头/体完全一致：
    // - 客户端请求的 start（若无 Range 则默认 0）
    // - end = start + buf_len - 1（空 body 时 end=start 也合法）
    // - total 优先从远端 Content-Range 的 /size 取，没有则用 "*"
    let start = extract_range_start(client_range).unwrap_or(0);
    let end = start.saturating_add(buf_len.saturating_sub(1));
    let total = content_range
        .as_deref()
        .and_then(extract_content_range_total);
    let truncated = match total {
        Some(t) => buf_len < t.saturating_sub(start).min(t),
        None => buf_len >= CHUNK, // 未知 total 时：缓冲填满了 CHUNK 则视为截断
    };
    let has_remote_range = content_range.is_some();
    // 响应状态：远端 206 或 本地截断都应返回 206
    let partial = has_remote_range || truncated;
    let range_value = match total {
        Some(t) => format!("bytes {}-{}/{}", start, end, t),
        None => format!("bytes {}-{}/*", start, end),
    };

    // 首块诊断日志：在线音源「解析成功但播不出」的关键一线——记录实际喂给
    // 媒体引擎的内容类型 / 编码 / 魔数（macOS WKWebView 解不了 Ogg/Opus 等容器，
    // 需转码兜底，见 transcode.rs；只记首块，每次播放一条不刷屏）
    let is_first_chunk = extract_range_start(client_range).map(|s| s == 0).unwrap_or(true);
    if is_first_chunk {
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-");
        let ce = resp
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-");
        let head_hex: String = buf.iter().take(16).map(|b| format!("{b:02x}")).collect();
        log::info!(
            "music:// 首块诊断 {host}: ct={ct} ce={ce} total={:?} head={head_hex}",
            content_range.as_deref().unwrap_or("-")
        );
    }

    let mut builder = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(ACCEPT_RANGES, "bytes")
        .header(CONTENT_LENGTH, buf.len())
        .header(CACHE_CONTROL, "no-store")
        .header("Access-Control-Allow-Origin", "*")
        .header("Access-Control-Expose-Headers", CORS_EXPOSE_HEADERS);
    if partial {
        builder = builder.header(CONTENT_RANGE, range_value);
    }
    // Content-Type：优先上游（x- 变体规范化为标准类型，WebKit 对 x-flac 等支持
    // 不一致）；上游缺失时按音频魔数嗅探（buf 已缓冲，直接看首字节）
    let content_type = match upstream_content_type {
        Some(v) => normalize_mime(&v.to_str().unwrap_or("")),
        None => sniff_media_mime(&buf).to_string(),
    };
    builder = builder.header(CONTENT_TYPE, content_type);
    // 首块是否为 FLAC/Ogg（macOS WKWebView 无法解码裸流，调用方据此走转码兜底）
    let needs_transcode = buf.starts_with(b"OggS") || buf.starts_with(b"fLaC");
    let resp = builder.body(buf).unwrap_or_else(|_| server_error());
    (resp, needs_transcode)
}

/// WebKit/Chromium 对 x- 变体 MIME 支持不一致：统一规范化为标准音频类型
fn normalize_mime(ct: &str) -> String {
    let base = ct
        .trim()
        .to_ascii_lowercase()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    match base.as_str() {
        "audio/x-flac" => "audio/flac".into(),
        "audio/x-wav" => "audio/wav".into(),
        "audio/x-ogg" | "application/ogg" => "audio/ogg".into(),
        "audio/x-m4a" | "audio/m4a" | "audio/x-mp4" => "audio/mp4".into(),
        "audio/x-mpeg" | "audio/mp3" => "audio/mpeg".into(),
        _ => base,
    }
}

/// 按魔数嗅探常见音频容器的 MIME（上游未返回 Content-Type 时的兜底）
fn sniff_media_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x49, 0x44, 0x33])
        || (bytes.len() > 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
    {
        "audio/mpeg"
    } else if bytes.starts_with(b"fLaC") {
        "audio/flac"
    } else if bytes.starts_with(b"OggS") {
        "audio/ogg"
    } else if bytes.len() > 11 && &bytes[4..8] == b"ftyp" {
        "audio/mp4"
    } else if bytes.len() > 11 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
        "audio/wav"
    } else {
        "application/octet-stream"
    }
}

fn cover_handle<R: Runtime>(app: AppHandle<R>, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    // 在线音源封面：cover://online/{token}（Windows: http://cover.localhost/online/{token}）。
    // 搜索结果的专辑图 URL 经 online_proxy_register 登记为 token 后走这里取回。
    if let Some(token) = parse_remote_token(&req, "online") {
        let Some(target) = crate::online::proxy_target(&token) else {
            return not_found();
        };
        return match crate::online::fetch_image(&target.url, &target.headers) {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, sniff_image_mime(&bytes))
                .header(CACHE_CONTROL, "public, max-age=3600")
                .header("Access-Control-Allow-Origin", "*")
                .body(bytes)
                .unwrap_or_else(|_| server_error()),
            Err(_) => not_found(),
        };
    }
    let Some(id) = parse_id(&req, "album") else {
        return not_found();
    };
    if id <= 0 {
        return not_found();
    }
    // 惰性提取：缓存未命中时现场读文件提取封面（见 covers.rs）
    match crate::covers::ensure_cover(&app, id) {
        Ok(Some(file)) => match std::fs::read(&file) {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                // 缓存有效期不可过长：专辑重解析/删除后 rowid 会被复用，同名 URL
                // 可能指向新封面，immutable 长缓存会让旧图一直存活
                .header(CONTENT_TYPE, sniff_image_mime(&bytes))
                .header(CACHE_CONTROL, "public, max-age=3600")
                .header("Access-Control-Allow-Origin", "*")
                .body(bytes)
                .unwrap_or_else(|_| server_error()),
            Err(_) => not_found(),
        },
        Ok(None) => not_found(),
        Err(e) => {
            // 提取过程出错（DB 锁不可用等），与「确认无封面」(404) 区分开
            log::warn!("cover:// 专辑 {id} 封面提取失败: {e}");
            server_error()
        }
    }
}

/// 解析请求中的资源 id，兼容两种 URL 形态：
/// - Windows: `http://music.localhost/track/123` → host = "music.localhost"，path = "/track/123"
/// - macOS/Linux: `music://track/123` → host = "track"（URI 语法里 // 后是 authority），path = "/123"
fn parse_id(req: &Request<Vec<u8>>, kind: &str) -> Option<i64> {
    let uri = req.uri();
    let path = uri.path().trim_start_matches('/');
    if uri.host() == Some(kind) {
        path.parse::<i64>().ok()
    } else {
        path.strip_prefix(kind)?
            .strip_prefix('/')?
            .parse::<i64>()
            .ok()
    }
}

/// 解析 token 型路径（在线音源的 remote/{token} 与 cover 的 online/{token}），
/// 同样兼容 macOS 的 host 形态与 Windows 的路径形态。
/// token 白名单：24 位十六进制（见 `online::register_proxy_target` 的生成格式），
/// 杜绝路径穿越与任意字符进入下游。
fn parse_remote_token(req: &Request<Vec<u8>>, kind: &str) -> Option<String> {
    let uri = req.uri();
    let path = uri.path().trim_start_matches('/');
    let token = if uri.host() == Some(kind) {
        path.to_string()
    } else {
        path.strip_prefix(kind)?.strip_prefix('/')?.to_string()
    };
    let valid = token.len() == 24 && token.chars().all(|c| c.is_ascii_hexdigit());
    if valid {
        Some(token)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(url: &str) -> Request<Vec<u8>> {
        Request::builder().uri(url).body(Vec::new()).unwrap()
    }

    #[test]
    fn parses_macos_style_host_form() {
        // music://track/498 → "track" 是 host，不是路径前缀
        assert_eq!(parse_id(&req("music://track/498"), "track"), Some(498));
        assert_eq!(parse_id(&req("cover://album/364"), "album"), Some(364));
    }

    #[test]
    fn parses_windows_style_path_form() {
        assert_eq!(
            parse_id(&req("http://music.localhost/track/498"), "track"),
            Some(498)
        );
        assert_eq!(
            parse_id(&req("http://cover.localhost/album/364"), "album"),
            Some(364)
        );
    }

    #[test]
    fn rejects_mismatched_or_garbage() {
        assert_eq!(parse_id(&req("music://track/abc"), "track"), None);
        assert_eq!(parse_id(&req("music://other/498"), "track"), None);
        assert_eq!(parse_id(&req("music://track/"), "track"), None);
    }

    /// 在线转码缓存键：同一首歌重复播放（换签名直链 + 换 token）必须命中同一键
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_transcode_cache_key_is_song_stable() {
        let key_of = |url: &str, ck: Option<&str>| {
            let token = crate::online::register_proxy_target(
                url.to_string(),
                vec![],
                ck.map(str::to_string),
            )
            .unwrap();
            let target = crate::online::proxy_target(&token).unwrap();
            crate::scheme::transcode_cache_key(&target)
        };
        // 曲目身份相同、URL/token 不同（8 分钟 URL 缓存过期后脚本返回新签名直链）→ 键不变
        let a = key_of("https://cdn.example.com/a.flac?sign=1", Some("s1|kw|123|flac"));
        let b = key_of("https://cdn.example.com/a.flac?sign=2", Some("s1|kw|123|flac"));
        assert_eq!(a, b);
        // 未传 cache_key：退回按 URL——不同 URL 不同键
        let c = key_of("https://cdn.example.com/x.flac", None);
        let d = key_of("https://cdn.example.com/y.flac", None);
        assert_ne!(c, d);
        // 键格式：i64 + 16 位十六进制指纹，同名规则与 cached_wav_path 一致
        let (id, fp) = a;
        assert_eq!(fp.len(), 16);
        assert!(fp.chars().all(|ch| ch.is_ascii_hexdigit()));
        let _ = id;
    }
}

/// 解析 "bytes=a-b" / "bytes=a-" / "bytes=-n"，并按 CHUNK 封装上限
fn parse_range(s: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 {
        return None;
    }
    let rest = s.trim().strip_prefix("bytes=")?;
    let (a, b) = rest.split_once('-')?;
    let (start, end) = if a.is_empty() {
        // 后缀范围：最后 n 字节
        let n: u64 = b.trim().parse().ok()?;
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.trim().parse().ok()?;
        if start >= size {
            return None;
        }
        let end = if b.trim().is_empty() {
            size - 1
        } else {
            b.trim().parse::<u64>().ok()?.min(size - 1)
        };
        (start, end)
    };
    if start > end {
        return None;
    }
    let capped = end.min(start + CHUNK - 1);
    Some((start, capped))
}

pub(crate) fn mime_of(format: Option<&str>) -> &'static str {
    match format.unwrap_or("") {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" | "m4b" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        // 视频格式（MV）
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "webm" => "video/webm",
        "m4v" => "video/x-m4v",
        "ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

/// 按魔数嗅探图片类型（封面缓存文件统一存 .jpg 扩展名，但内容可能是 PNG/WebP 原样字节）
pub(crate) fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

fn not_found() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Vec::new())
        .unwrap()
}

fn bad_gateway() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .body(Vec::new())
        .unwrap()
}

/// 远端暂时不可用（限流/上游故障）：与 404 区分开，播放器才知道是「稍后再试」
/// 而不是「这个文件不存在」。
fn service_unavailable() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .body(Vec::new())
        .unwrap()
}

fn server_error() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Vec::new())
        .unwrap()
}

// ---------------------------------------------------------------- 视频流协议

/// 视频扩展名列表
const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts",
];

pub fn video_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let resp = video_handle(app, req);
        let _ = responder.respond(resp);
    });
}

fn video_handle<R: Runtime>(app: AppHandle<R>, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Some(id) = parse_id(&req, "mv") else {
        return not_found();
    };
    if id <= 0 {
        return not_found();
    }
    let range = req
        .headers()
        .get(RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    serve_video(&app, id, range.as_deref())
}

/// 查找本地同名视频文件（MV）：`commands::get_mv_url` 与 `video://` 协议共用
pub(crate) fn find_local_mv(base: &str, track_path: &str) -> Option<PathBuf> {
    let stem = std::path::Path::new(track_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let parent = std::path::Path::new(track_path)
        .parent()
        .unwrap_or(std::path::Path::new(""));
    let base_dir = std::path::Path::new(base).join(parent);
    VIDEO_EXTS
        .iter()
        .map(|ext| base_dir.join(format!("{stem}.{ext}")))
        .find(|p| p.exists())
}

/// 查找同名视频文件并返回流响应
fn serve_video<R: Runtime>(
    app: &AppHandle<R>,
    track_id: i64,
    range: Option<&str>,
) -> Response<Vec<u8>> {
    let state = app.state::<crate::state::AppState>();
    let Ok(conn) = state.db.lock() else {
        return server_error();
    };
    let row = conn.query_row(
        "SELECT t.path, s.kind, s.base_path FROM tracks t JOIN sources s ON s.id = t.source_id WHERE t.id = ?1",
        [track_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        },
    );
    let (track_path, kind, base_path) = match row {
        Ok(v) => v,
        Err(_) => return not_found(),
    };
    drop(conn);

    if kind != "local" {
        return not_found();
    }
    let Some(base) = base_path else {
        return not_found();
    };
    let Some(video_path) = find_local_mv(&base, &track_path) else {
        return not_found();
    };

    let Ok(file) = std::fs::File::open(&video_path) else {
        return not_found();
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let ext = video_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let mime = mime_of(ext.as_deref());
    serve_file_response(file, mime, size, range)
}

#[cfg(test)]
mod sniff_tests {
    #[test]
    fn sniffs_common_audio_magic() {
        assert_eq!(super::sniff_media_mime(b"ID3\x04"), "audio/mpeg");
        assert_eq!(super::sniff_media_mime(&[0xFF, 0xFB, 0x90, 0x00]), "audio/mpeg");
        assert_eq!(super::sniff_media_mime(b"fLaC\x00\x00"), "audio/flac");
        assert_eq!(super::sniff_media_mime(b"OggS\x00\x02"), "audio/ogg");
        assert_eq!(super::sniff_media_mime(b"\x00\x00\x00\x18ftypM4A "), "audio/mp4");
        assert_eq!(super::sniff_media_mime(b"RIFFxxxxWAVEfmt "), "audio/wav");
        assert_eq!(super::sniff_media_mime(b"<html>"), "application/octet-stream");
    }
}
