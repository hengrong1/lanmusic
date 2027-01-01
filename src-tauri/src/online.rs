//! 在线音源（兼容洛雪自定义源脚本协议）。
//!
//! 职责划分（与洛雪官方架构一致）：
//! - **搜索（本模块内置）**：调用酷我/酷狗/QQ/网易云四家平台的公开搜索接口获取
//!   曲目元数据（与未登录状态下官方页面可获取的数据同源），仅用于「找到歌」；
//! - **取播放地址（用户脚本）**：音频直链完全由用户自行导入的洛雪协议音源脚本
//!   返回（脚本在前端 Worker 沙箱运行，见 src/worker/sourceWorker.ts），应用本身
//!   不内置任何平台取链逻辑、不内置任何音源；
//! - **代理（本模块）**：脚本返回的播放/封面 URL 经 `music://remote/{token}` /
//!   `cover://online/{token}` 自定义协议代理转发（脚本网络桥同样经 `online_proxy_http`
//!   由 Rust 侧 reqwest 发出，规避 WebView 跨域与凭证暴露）。
//!
//! 脚本存储于 SQLite `source_scripts` 表（用户自行导入，可启停/删除）。

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use percent_encoding::NON_ALPHANUMERIC;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use rusqlite::Connection;

// ---------------------------------------------------------------- 常量

const UA_DESKTOP: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 脚本网络桥响应体上限（脚本接口响应都是 JSON/文本级，20MB 纯属防失控）
const BRIDGE_BODY_CAP: u64 = 20 * 1024 * 1024;
/// 在线封面图上限
const IMAGE_CAP: u64 = 8 * 1024 * 1024;
/// 在线导入脚本的大小上限（洛雪脚本通常几十 KB）
const SCRIPT_CAP: u64 = 2 * 1024 * 1024;
/// 在线转码全量源文件上限（超过直接拒绝，绝不截断后当成完整曲转码缓存）
#[cfg(target_os = "macos")]
pub const REMOTE_TRANSCODE_MAX_BYTES: u64 = 150 * 1024 * 1024;
/// 单个在线下载文件的磁盘安全上限（防无限流写满磁盘）
const MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// 在线下载进度事件（200ms 节流；total=0 表示总量未知）
pub const DOWNLOAD_PROGRESS_EVENT: &str = "online:download-progress";

/// 无损在线流转码事件（phase=start/done，前端据此展示「转码中」反馈）
#[cfg(target_os = "macos")]
pub const TRANSCODE_EVENT: &str = "online:transcode";

fn encode_query(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

// ---------------------------------------------------------------- 代理注册表

/// 经自定义协议代理的远程目标：脚本返回的播放地址（music://remote/{token}）
/// 与搜索结果的封面地址（cover://online/{token}）都登记在这里。
#[derive(Debug)]
pub struct ProxyTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// 转码缓存身份键（macOS 在线 FLAC/Ogg 转码 WAV 的缓存命中用）：
    /// 曲目身份（脚本|平台|歌 id|音质）。同一首歌重复播放时脚本可能返回不同的
    /// 签名直链、且播放 token 每次都会换新，按 URL/token 做缓存键都会 miss
    /// 导致重新下载转码；按曲目身份则稳定命中。None = 退回按 URL。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub cache_key: Option<String>,
    /// 登记时刻（TTL 惰性清理用，见 `proxy_target`）
    created_at: Instant,
}

static PROXY_TARGETS: OnceLock<Mutex<HashMap<String, Arc<ProxyTarget>>>> = OnceLock::new();
static PROXY_SEQ: AtomicU64 = AtomicU64::new(0);

/// 注册表条目存活上限（惰性清理）。前端切歌会显式 release 播放直链 token，
/// 但搜索封面 token（每次搜索最多登记 4 平台 × 20 条）从不释放，长会话会无限
/// 积累——这里做兜底回收。24h：覆盖「单曲循环挂机整夜」等长播放会话（音乐
/// token 过期命中 404 只是提前结束播放，不损坏数据）；条目均为会话级内存，
/// 重启即清。
const PROXY_TARGET_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn registry() -> &'static Mutex<HashMap<String, Arc<ProxyTarget>>> {
    PROXY_TARGETS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 拦截回环 / 内网 / 链路本地等敏感目标：脚本网络桥只允许访问公网地址，
/// 防止被导入的脚本借 Rust 进程绕过 Worker 沙箱访问本机与内网服务。
fn host_is_blocked(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ipv4_is_blocked(ip),
        Some(url::Host::Ipv6(ip)) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return ipv4_is_blocked(v4);
            }
            let segs = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unicast_link_local()
                || (segs[0] & 0xfe00) == 0xfc00
        }
        Some(url::Host::Domain(host)) => {
            let h = host.trim_end_matches('.').to_ascii_lowercase();
            h == "localhost"
                || h.ends_with(".localhost")
                || h == "local"
                || h.ends_with(".local")
                || h == "internal"
                || h.ends_with(".internal")
        }
        None => true,
    }
}

fn ipv4_is_blocked(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || o[0] == 0
        // 100.64.0.0/10 CGNAT / 运营商内网
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

fn validate_proxy_url(url: &str) -> Result<(), String> {
    if url.len() > 4096 {
        return Err("URL 过长".to_string());
    }
    let parsed = url::Url::parse(url).map_err(|_| "URL 格式非法".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持 http/https 地址".to_string());
    }
    if host_is_blocked(&parsed) {
        return Err("目标地址受限（不允许访问本机 / 内网地址）".to_string());
    }
    Ok(())
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), String> {
    for (k, v) in headers {
        if reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err() {
            return Err(format!("非法请求头名称: {k}"));
        }
        if reqwest::header::HeaderValue::from_str(v).is_err() {
            return Err(format!("非法请求头值: {k}"));
        }
    }
    Ok(())
}

/// 登记一个远程代理目标，返回 24 位十六进制 token（协议路由按此格式校验）。
/// `cache_key`：可选的转码缓存身份键（播放直链传曲目身份，封面等不传）。
pub fn register_proxy_target(
    url: String,
    headers: Vec<(String, String)>,
    cache_key: Option<String>,
) -> Result<String, String> {
    validate_proxy_url(&url)?;
    validate_headers(&headers)?;
    if let Some(k) = &cache_key {
        // 只做长度约束：键会被哈希后进文件名，内容不限
        if k.is_empty() || k.len() > 512 {
            return Err("缓存键长度非法".to_string());
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let token = format!(
        "{:016x}{:08x}",
        nanos,
        PROXY_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    registry()
        .lock()
        .map_err(|_| "代理注册表不可用".to_string())?
        .insert(
            token.clone(),
            Arc::new(ProxyTarget {
                url,
                headers,
                cache_key,
                created_at: Instant::now(),
            }),
        );
    Ok(token)
}

pub fn proxy_target(token: &str) -> Option<Arc<ProxyTarget>> {
    let mut map = registry().lock().ok()?;
    // 借查询时机惰性清理超期条目（无独立后台线程；查询频率足够高，不会积压）
    let swept = sweep_expired(&mut map);
    let hit = map.get(token).cloned();
    drop(map);
    // 过期 token 不会再被路由，转码标记集合（macOS）同步回收
    #[cfg(target_os = "macos")]
    if !swept.is_empty() {
        let set = TRANSCODE_TOKENS.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
        if let Ok(mut set) = set.lock() {
            for k in &swept {
                set.remove(k);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = swept;
    hit
}

/// 清理超过 TTL 的条目，返回被清除的 token 列表
fn sweep_expired(map: &mut HashMap<String, Arc<ProxyTarget>>) -> Vec<String> {
    let now = Instant::now();
    let expired: Vec<String> = map
        .iter()
        .filter(|(_, v)| now.duration_since(v.created_at) >= PROXY_TARGET_TTL)
        .map(|(k, _)| k.clone())
        .collect();
    for k in &expired {
        map.remove(k);
    }
    expired
}

pub fn release_proxy_target(token: &str) {
    if let Ok(mut map) = registry().lock() {
        map.remove(token);
    }
}

// ---------------------------------------------------------------- 在线流转码标记（macOS）

/// 首块嗅探为 FLAC/Ogg 的 token 集合（macOS WKWebView 无法解码，需转码为 WAV）。
/// 标记后该 token 的后续 Range 分块直接从转码缓存 WAV 供流，不再重复下载源文件。
#[cfg(target_os = "macos")]
static TRANSCODE_TOKENS: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

#[cfg(target_os = "macos")]
pub fn mark_proxy_transcode(token: &str) {
    TRANSCODE_TOKENS
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .ok()
        .map(|mut set| set.insert(token.to_string()));
}

#[cfg(target_os = "macos")]
pub fn proxy_transcode_marked(token: &str) -> bool {
    TRANSCODE_TOKENS
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .map(|set| set.contains(token))
        .unwrap_or(false)
}

/// 全量下载远程文件（在线转码用；超过 150MB 明确报错，绝不静默截断后当完整曲转码）
#[cfg(target_os = "macos")]
pub fn fetch_remote_full(url: &str, headers: &[(String, String)]) -> Result<Vec<u8>, String> {
    validate_proxy_url(url)?;
    validate_headers(headers)?;
    let mut r = bridge_client().get(url).timeout(Duration::from_secs(120));
    for (k, v) in headers {
        r = r.header(k.as_str(), v);
    }
    let resp = r
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| online_http_error("在线转码下载", url, &e))?;
    let total = resp.content_length();
    if let Some(len) = total {
        if len > REMOTE_TRANSCODE_MAX_BYTES {
            return Err(format!("音频文件过大（{len} 字节，超过转码 150MB 上限）"));
        }
    }
    let mut bytes = Vec::new();
    resp.take(REMOTE_TRANSCODE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("全量下载中断: {e}"))?;
    if bytes.len() as u64 > REMOTE_TRANSCODE_MAX_BYTES {
        return Err("音频文件超过转码 150MB 上限".to_string());
    }
    if let Some(t) = total {
        if bytes.len() as u64 != t {
            return Err(format!("全量下载不完整（{}/{} 字节）", bytes.len(), t));
        }
    }
    Ok(bytes)
}

// ---------------------------------------------------------------- 音源脚本存储

/// 音源脚本条目（不含脚本原文；原文经 `source_script_get_script` 单独取，避免列表 IPC 携带大文本）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceScriptInfo {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub version: Option<String>,
    pub homepage: Option<String>,
    /// 在线导入时的来源链接（脚本更新时可重新导入）
    pub update_url: Option<String>,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 脚本头部注释元数据（LX 协议：`/** @name xxx ... */`）
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptMeta {
    pub name: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub version: Option<String>,
    pub homepage: Option<String>,
}

/// 解析脚本头部块注释里的 `@name/@description/@author/@version/@homepage`。
/// 仅认脚本开头第一段 `/** ... */` 块注释（与洛雪行为一致）；
/// 兼容 `/*!`（保留注释惯例，实测豆包定制等聚合源均为此写法）。
pub fn parse_script_meta(script: &str) -> ScriptMeta {
    let trimmed = script.trim_start();
    // `/**` 或 `/*!` 开头都算头部注释块
    let header_start = if trimmed.starts_with("/**") || trimmed.starts_with("/*!") {
        3
    } else {
        0
    };
    let body = if header_start > 0 {
        let rest = &trimmed[header_start..];
        match rest.find("*/") {
            Some(i) => &rest[..i],
            None => "",
        }
    } else {
        ""
    };
    // 行首容忍缩进与连续的注释星号；字段值支持 `@tag value` 与 `@tag: value`
    let field = |tag: &str| -> Option<String> {
        for line in body.lines() {
            let line = line.trim_start().trim_start_matches('*').trim_start();
            let Some(rest) = line.strip_prefix(tag) else {
                continue;
            };
            let rest = rest
                .trim_start()
                .strip_prefix(':')
                .unwrap_or(rest)
                .trim_start();
            if rest.is_empty() {
                return None;
            }
            return Some(rest.chars().take(200).collect());
        }
        None
    };
    ScriptMeta {
        name: field("@name").unwrap_or_else(|| "未命名音源".to_string()),
        description: field("@description"),
        author: field("@author"),
        version: field("@version"),
        homepage: field("@homepage"),
    }
}

const SCRIPT_COLUMNS: &str =
    "id, name, description, author, version, homepage, update_url, enabled, created_at, updated_at";

fn row_to_script(r: &rusqlite::Row) -> rusqlite::Result<SourceScriptInfo> {
    Ok(SourceScriptInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        author: r.get(3)?,
        version: r.get(4)?,
        homepage: r.get(5)?,
        update_url: r.get(6)?,
        enabled: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

pub fn list_scripts(conn: &Connection) -> Vec<SourceScriptInfo> {
    let mut stmt = match conn.prepare(&format!(
        "SELECT {SCRIPT_COLUMNS} FROM source_scripts ORDER BY created_at DESC, id DESC"
    )) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt.query_map([], row_to_script);
    match rows {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

/// 导入脚本（文本）。去重/更新规则：
/// - 带 update_url（在线导入/更新）且已存在同来源链接的条目：视为同一脚本的新版本，
///   原地覆盖脚本与元数据（保留 created_at 与原启用状态，不新建重复行）
/// - 否则按原文精确去重：同内容已存在则直接返回已有条目（若此前从文件/文本导入、
///   这次经链接导入，顺手补上 update_url 供后续更新）
/// - 都不命中则新建条目
///
/// 单活约束：新导入与重复导入都会激活该脚本并停用其它脚本；来源更新保持原启用状态
/// （更新一个未启用的脚本不会悄悄切换当前生效源）。
pub fn import_script_text(
    conn: &Connection,
    script: &str,
    update_url: Option<&str>,
) -> Result<SourceScriptInfo, String> {
    let script = script.trim();
    if script.is_empty() {
        return Err("脚本文本为空".to_string());
    }
    if script.len() as u64 > SCRIPT_CAP {
        return Err("脚本过大（超过 2MB）".to_string());
    }
    let meta = parse_script_meta(script);
    let now = now_millis();
    let update_url = update_url.map(str::trim).filter(|u| !u.is_empty());

    // 来源链接更新：同一 update_url = 同一脚本 → 原地覆盖（保留启用状态）
    if let Some(u) = update_url {
        let existing_by_url: Option<i64> = conn
            .query_row(
                "SELECT id FROM source_scripts WHERE update_url = ?1 ORDER BY id ASC LIMIT 1",
                [u],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = existing_by_url {
            conn.execute(
                "UPDATE source_scripts
                 SET name = ?1, description = ?2, author = ?3, version = ?4, homepage = ?5,
                     script = ?6, updated_at = ?7
                 WHERE id = ?8",
                rusqlite::params![
                    meta.name,
                    meta.description,
                    meta.author,
                    meta.version,
                    meta.homepage,
                    script,
                    now,
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
            return get_script_info(conn, id)
                .ok_or_else(|| "导入失败：读取已有条目出错".to_string());
        }
    }

    // 原文去重：同内容已存在则直接返回（不更新元数据，脚本没变）
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM source_scripts WHERE script = ?1",
            [script],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = existing {
        // 之前从文件/文本导入过、这次经链接导入：补上 update_url，后续可走来源更新
        if let Some(u) = update_url {
            let _ = conn.execute(
                "UPDATE source_scripts SET update_url = ?1
                 WHERE id = ?2 AND (update_url IS NULL OR update_url = '')",
                rusqlite::params![u, id],
            );
        }
        // 重复导入视为「我要用这个源」：激活它（单活：停用其余）
        set_script_enabled(conn, id, true)?;
        return get_script_info(conn, id).ok_or_else(|| "导入失败：读取已有条目出错".to_string());
    }

    // 新条目：单活约束——停用其余脚本并插入启用态，事务内完成避免中途失败留下多启用项
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE source_scripts SET enabled = 0, updated_at = ?1 WHERE enabled != 0",
        [now],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO source_scripts (name, description, author, version, homepage, update_url, script, enabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
        rusqlite::params![
            meta.name,
            meta.description,
            meta.author,
            meta.version,
            meta.homepage,
            update_url,
            script,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    let id = tx.last_insert_rowid();
    tx.commit().map_err(|e| e.to_string())?;
    get_script_info(conn, id).ok_or_else(|| "导入失败：读取新条目出错".to_string())
}

/// 从在线导入：拉取 URL 文本后落库（网络请求由调用方在 spawn_blocking 中执行）
pub fn fetch_script_from_url(url: &str) -> Result<String, String> {
    validate_proxy_url(url)?;
    let resp = bridge_client()
        .get(url)
        .header("User-Agent", UA_DESKTOP)
        .timeout(Duration::from_secs(30))
        .send()
        .map_err(|e| online_http_error("下载脚本", url, &e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!(
            "下载脚本失败：{}",
            crate::error::http_status_text(status.as_u16())
        ));
    }
    let mut bytes = Vec::new();
    resp.take(SCRIPT_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取脚本失败: {e}"))?;
    if bytes.len() as u64 > SCRIPT_CAP {
        return Err("脚本过大（超过 2MB）".to_string());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 从本地文件导入：读文件文本（前端无 fs 插件，文件读取在 Rust 侧完成）
pub fn fetch_script_from_file(path: &str) -> Result<String, String> {
    let p = PathBuf::from(path);
    if !p.is_file() {
        return Err(format!("文件不存在: {path}"));
    }
    let bytes = std::fs::read(&p).map_err(|e| format!("读取文件失败: {e}"))?;
    if bytes.len() as u64 > SCRIPT_CAP {
        return Err("脚本过大（超过 2MB）".to_string());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn get_script_info(conn: &Connection, id: i64) -> Option<SourceScriptInfo> {
    conn.query_row(
        &format!("SELECT {SCRIPT_COLUMNS} FROM source_scripts WHERE id = ?1"),
        [id],
        row_to_script,
    )
    .ok()
}

/// 取脚本原文（前端 Worker 初始化时用）
pub fn get_script_text(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT script FROM source_scripts WHERE id = ?1",
        [id],
        |r| r.get(0),
    )
    .ok()
}

pub fn remove_script(conn: &Connection, id: i64) -> bool {
    conn.execute("DELETE FROM source_scripts WHERE id = ?1", [id])
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// 启用/停用脚本。单活约束：启用某脚本时在事务内停用其余全部脚本
/// （UI 为单选勾选，业务上永远至多一个脚本生效）；停用只影响该脚本（允许全部停用）。
pub fn set_script_enabled(conn: &Connection, id: i64, enabled: bool) -> Result<(), String> {
    let now = now_millis();
    if !enabled {
        let n = conn
            .execute(
                "UPDATE source_scripts SET enabled = 0, updated_at = ?2 WHERE id = ?1",
                rusqlite::params![id, now],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("脚本不存在: {id}"));
        }
        return Ok(());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    // 先确认目标存在再停用其余（不存在时事务随 drop 回滚，不会误伤当前启用项）
    let n = tx
        .execute(
            "UPDATE source_scripts SET enabled = 1, updated_at = ?2 WHERE id = ?1",
            rusqlite::params![id, now],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("脚本不存在: {id}"));
    }
    tx.execute(
        "UPDATE source_scripts SET enabled = 0, updated_at = ?1 WHERE id != ?2 AND enabled != 0",
        rusqlite::params![now, id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- 平台搜索

/// 一条在线搜索结果。music_info 为已构造好的洛雪 musicInfo 对象（含各平台
/// 兼容别名字段，前端原样透传给音源脚本），songmid 为平台内主键（kw=rid /
/// kg=hash / tx=songmid / wy=歌曲 id，均与洛雪字段口径一致）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineSearchResult {
    pub platform: String,
    pub songmid: String,
    pub name: String,
    pub singer: String,
    pub album: Option<String>,
    pub album_pic: Option<String>,
    pub duration_ms: Option<i64>,
    /// 发行年份（搜索接口直接给出时提取；kw/tx 无此字段为 None）
    pub year: Option<String>,
    pub music_info: serde_json::Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineSearchError {
    pub platform: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineSearchOutcome {
    pub results: Vec<OnlineSearchResult>,
    pub errors: Vec<OnlineSearchError>,
}

/// 并发搜索多个平台（每个平台独立线程，失败互不影响）。
/// 平台代码：kw 酷我 / kg 酷狗 / tx QQ / wy 网易 / mg 咪咕（暂不可用，公开
/// 搜索接口有风控；脚本仍可解析 mg 的播放地址，只是搜索不出 mg 结果）。
pub fn search_all(keyword: &str, platforms: &[String], limit: usize) -> OnlineSearchOutcome {
    const KNOWN_PLATFORMS: &[&str] = &["kw", "kg", "tx", "wy", "mg"];
    const MAX_SEARCH_PLATFORMS: usize = 5;
    let limit = limit.clamp(1, 30);
    let keyword = keyword.trim();
    // 收敛线程规模：去重、过滤非法平台、限制并发平台数（防 IPC 传入超长数组 spawn 海量线程）
    let mut valid: Vec<String> = Vec::new();
    let mut invalid: Vec<OnlineSearchError> = Vec::new();
    for raw in platforms {
        let p = raw.trim().to_ascii_lowercase();
        if !KNOWN_PLATFORMS.contains(&p.as_str()) {
            invalid.push(OnlineSearchError {
                platform: p,
                message: "不支持的平台".to_string(),
            });
            continue;
        }
        if !valid.contains(&p) && valid.len() < MAX_SEARCH_PLATFORMS {
            valid.push(p);
        }
    }
    let mut handles = Vec::new();
    for p in valid {
        let keyword = keyword.to_string();
        handles.push(std::thread::spawn(move || {
            let res = run_search(&p, &keyword, limit);
            (p, res)
        }));
    }
    let mut results = Vec::new();
    let mut errors = invalid;
    for h in handles {
        match h.join() {
            Ok((_, Ok(list))) => results.extend(list),
            Ok((p, Err(e))) => errors.push(OnlineSearchError {
                platform: p,
                message: e,
            }),
            Err(_) => errors.push(OnlineSearchError {
                platform: "?".to_string(),
                message: "搜索线程崩溃".to_string(),
            }),
        }
    }
    OnlineSearchOutcome { results, errors }
}

fn run_search(
    platform: &str,
    keyword: &str,
    limit: usize,
) -> Result<Vec<OnlineSearchResult>, String> {
    if keyword.is_empty() {
        return Err("关键词为空".to_string());
    }
    let client = search_client();
    match platform {
        "kw" => search_kw(client, keyword, limit),
        "kg" => search_kg(client, keyword, limit),
        "tx" => search_tx(client, keyword, limit),
        "wy" => search_wy(client, keyword, limit),
        "mg" => Err("咪咕搜索暂不可用（公开接口风控）".to_string()),
        _ => Err(format!("不支持的平台: {platform}")),
    }
}

/// 搜索请求失败：日志保留完整原因（URL 脱敏），返回给界面只给简短原因
fn search_http_error(label: &str, url: &str, e: &reqwest::Error) -> String {
    log::warn!(
        "[搜索] {label}请求失败 {}: {}",
        redact_url_for_log(url),
        crate::error::reqwest_error_for_log(e)
    );
    if e.is_decode() {
        "搜索响应格式异常".to_string()
    } else {
        crate::error::http_error_text(e)
    }
}

/// 其他在线网络请求失败：日志保留完整原因（URL 脱敏），返回简短原因
fn online_http_error(label: &str, url: &str, e: &reqwest::Error) -> String {
    log::warn!(
        "[在线] {label}失败 {}: {}",
        redact_url_for_log(url),
        crate::error::reqwest_error_for_log(e)
    );
    crate::error::http_error_text(e)
}

fn search_client() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()
            .expect("构建搜索 HTTP 客户端失败")
    })
}

/// 酷我老的 `r.s` 接口返回的是**单引号伪 JSON**（`{'KEY':'val'}`），不是合法 JSON。
/// 这里做一次受控转换：引号感知的字符级状态机，把字符串内的双引号转义、
/// 单引号界定符换成双引号；字符串值内的撇号（如歌名 "Don't"）酷温侧以 HTML
/// 实体（&#39;）出现，不受影响。
fn relax_single_quotes(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut in_str = false;
    for c in s.chars() {
        match c {
            '\'' => {
                in_str = !in_str;
                out.push('"');
            }
            '"' if in_str => out.push_str("\\\""),
            '\\' if in_str => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out
}

/// 酷我字段值里的 HTML 实体（AARTIST 里常见 &nbsp; 等）
fn unescape_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn get_str(v: &serde_json::Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn search_kw(
    client: &reqwest::blocking::Client,
    keyword: &str,
    limit: usize,
) -> Result<Vec<OnlineSearchResult>, String> {
    let url = format!(
        "https://search.kuwo.cn/r.s?all={}&ft=music&itemset=web_2016&nodeid=1&pn=0&rn={}&rformat=json&encoding=utf8&vipver=MUSIC_8.7.2.0_W9",
        encode_query(keyword),
        limit
    );
    let text = client
        .get(&url)
        .header("User-Agent", UA_DESKTOP)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
        .map_err(|e| search_http_error("酷我搜索", &url, &e))?;
    let v: serde_json::Value = serde_json::from_str(&relax_single_quotes(&text))
        .map_err(|e| {
            log::warn!("[搜索] 酷我搜索响应解析失败: {e}");
            "搜索响应格式异常".to_string()
        })?;
    let list = v
        .get("abslist")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "搜索响应格式异常".to_string())?;
    let mut out = Vec::new();
    for item in list {
        let Some(rid) = get_str(item, "MUSICRID")
            .and_then(|r| r.strip_prefix("MUSIC_").map(|s| s.to_string()))
            .or_else(|| get_str(item, "MUSICRID"))
        else {
            continue;
        };
        let name = unescape_entities(&get_str(item, "NAME").unwrap_or_default());
        if name.is_empty() {
            continue;
        }
        let singer = get_str(item, "ARTIST")
            .map(|s| unescape_entities(&s))
            .unwrap_or_default();
        let album = get_str(item, "ALBUM")
            .map(|s| unescape_entities(&s))
            .filter(|s| !s.is_empty());
        let album_id = get_str(item, "ALBUMID");
        let duration_ms = get_str(item, "DURATION")
            .and_then(|s| s.parse::<i64>().ok())
            .map(|s| s * 1000);
        // 封面：web_albumpic_short 为相对路径（如 "120/s3s94/93/xxx.jpg"，首段是图床
        // 尺寸档）。默认 120px 档在播放页 HiDPI 大图上发糊——实测同一路径换 1000 档
        // 仍是同一张图（清晰度更高），只在首段确为 "120" 时改写，未知形态原样拼接
        let album_pic = get_str(item, "web_albumpic_short")
            .filter(|s| !s.is_empty())
            .map(|s| match s.strip_prefix("120/") {
                Some(rest) => format!("https://img4.kuwo.cn/star/albumcover/1000/{rest}"),
                None => format!("https://img4.kuwo.cn/star/albumcover/{s}"),
            });
        let music_info = serde_json::json!({
            "songmid": rid,
            "id": rid,
            "rid": rid,
            "name": name,
            "songname": name,
            "singer": singer,
            "albumId": album_id,
            "albumName": album,
            "interval": duration_ms,
            "source": "kw",
        });
        out.push(OnlineSearchResult {
            platform: "kw".to_string(),
            songmid: rid,
            name,
            singer,
            album,
            album_pic,
            duration_ms,
            year: None,
            music_info,
        });
    }
    Ok(out)
}

fn search_kg(
    client: &reqwest::blocking::Client,
    keyword: &str,
    limit: usize,
) -> Result<Vec<OnlineSearchResult>, String> {
    let url = format!(
        "https://songsearch.kugou.com/song_search_v2?keyword={}&page=1&pagesize={limit}",
        encode_query(keyword)
    );
    let v: serde_json::Value = client
        .get(&url)
        .header("User-Agent", UA_DESKTOP)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(|e| search_http_error("酷狗搜索", &url, &e))?;
    let list = v
        .pointer("/data/lists")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "搜索响应格式异常".to_string())?;
    let mut out = Vec::new();
    for item in list {
        // 洛雪口径：kg 的 songmid = hash（小写）
        let hash = get_str(item, "FileHash").filter(|s| !s.is_empty());
        let Some(hash) = hash else { continue };
        let hash_lc = hash.to_ascii_lowercase();
        let name = get_str(item, "SongName").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let singer = get_str(item, "SingerName").unwrap_or_default();
        let album = get_str(item, "AlbumName").filter(|s| !s.is_empty());
        let album_id = get_str(item, "AlbumID");
        let duration_ms = match item.get("Duration") {
            Some(serde_json::Value::Number(n)) => n.as_i64().map(|s| s * 1000),
            Some(serde_json::Value::String(s)) => s.parse::<i64>().ok().map(|s| s * 1000),
            _ => None,
        };
        // Image 带 {size} 占位符（如 stdmusic/{size}/...）：取 1000px 档（实测 480/800/
        // 1000 同图，1000 在播放页 HiDPI 大图上不发糊）
        let album_pic = get_str(item, "Image")
            .filter(|s| !s.is_empty())
            .map(|s| s.replace("{size}", "1000"));
        // 发行年份：PublishDate 形如 "2018-08-17"
        let year = get_str(item, "PublishDate").and_then(|s| s.get(..4).map(|s| s.to_string()));
        let music_info = serde_json::json!({
            "songmid": hash_lc,
            "hash": hash_lc,
            "name": name,
            "songname": name,
            "singer": singer,
            "albumId": album_id,
            "albumName": album,
            "interval": duration_ms,
            "source": "kg",
        });
        out.push(OnlineSearchResult {
            platform: "kg".to_string(),
            songmid: hash_lc,
            name,
            singer,
            album,
            album_pic,
            duration_ms,
            year,
            music_info,
        });
    }
    Ok(out)
}

fn search_tx(
    client: &reqwest::blocking::Client,
    keyword: &str,
    limit: usize,
) -> Result<Vec<OnlineSearchResult>, String> {
    let url = format!(
        "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?ct=24&qqmusic_ver=5&remoteplace=txt.yqq.top&t=0&aggr=1&cr=1&catZhida=0&lossless=0&flag_qc=0&p=1&n={limit}&w={}&format=json&utf8=1",
        encode_query(keyword)
    );
    let v: serde_json::Value = client
        .get(&url)
        .header("User-Agent", UA_DESKTOP)
        .header("Referer", "https://y.qq.com/")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(|e| search_http_error("QQ 音乐搜索", &url, &e))?;
    let list = v
        .pointer("/data/song/list")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "搜索响应格式异常".to_string())?;
    let mut out = Vec::new();
    for item in list {
        let Some(songmid) = get_str(item, "songmid").filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = get_str(item, "songname").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let singers: Vec<String> = item
            .get("singer")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        s.get("name")
                            .and_then(|n| n.as_str())
                            .map(|n| n.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let singer = singers.join("/");
        let album = get_str(item, "albumname").filter(|s| !s.is_empty());
        let album_mid = get_str(item, "albummid");
        let interval = item.get("interval").and_then(|x| x.as_i64());
        let duration_ms = interval.map(|s| s * 1000);
        let album_pic = album_mid
            .as_deref()
            .filter(|s| !s.is_empty())
            // 800x800 档：实测 T002R800x800 可用，500x500 在播放页 HiDPI 大图上偏糊
            .map(|mid| format!("https://y.gtimg.cn/music/photo_new/T002R800x800M000{mid}.jpg"));
        let music_info = serde_json::json!({
            "songmid": songmid,
            "media_mid": get_str(item, "media_mid"),
            "name": name,
            "songname": name,
            "singer": singer,
            "singers": singers,
            "albumId": album_mid,
            "albumMid": album_mid,
            "albumName": album,
            "interval": duration_ms,
            "source": "tx",
        });
        out.push(OnlineSearchResult {
            platform: "tx".to_string(),
            songmid,
            name,
            singer,
            album,
            album_pic,
            duration_ms,
            year: None,
            music_info,
        });
    }
    Ok(out)
}

fn search_wy(
    client: &reqwest::blocking::Client,
    keyword: &str,
    limit: usize,
) -> Result<Vec<OnlineSearchResult>, String> {
    let url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&limit={limit}&offset=0",
        encode_query(keyword)
    );
    let v: serde_json::Value = client
        .get(&url)
        .header("User-Agent", UA_DESKTOP)
        .header("Referer", "https://music.163.com/")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(|e| search_http_error("网易云音乐搜索", &url, &e))?;
    let list = v
        .pointer("/result/songs")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "搜索响应格式异常".to_string())?;
    let mut out = Vec::new();
    for item in list {
        let Some(id) = item.get("id").and_then(|x| x.as_i64()) else {
            continue;
        };
        let songmid = id.to_string();
        let name = get_str(item, "name").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let artists: Vec<String> = item
            .get("artists")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        s.get("name")
                            .and_then(|n| n.as_str())
                            .map(|n| n.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let singer = artists.join("/");
        let album = item
            .get("album")
            .map(|a| get_str(a, "name").filter(|s| !s.is_empty()))
            .unwrap_or(None);
        let album_id = item
            .get("album")
            .and_then(|a| a.get("id"))
            .and_then(|x| x.as_i64())
            .map(|x| x.to_string());
        let duration_ms = item.get("duration").and_then(|x| x.as_i64());
        // 发行年份：album.publishTime 为 Unix 毫秒时间戳
        let year = item
            .get("album")
            .and_then(|a| a.get("publishTime"))
            .and_then(|x| x.as_i64())
            .and_then(year_from_unix_ms);
        // 该接口不返回 picUrl（封面 id 需要加密路径才能拼出图床地址），v1 置空
        let music_info = serde_json::json!({
            "songmid": songmid,
            "id": id,
            "name": name,
            "songname": name,
            "singer": singer,
            "artists": artists,
            "albumId": album_id,
            "albumName": album,
            "interval": duration_ms,
            "source": "wy",
        });
        out.push(OnlineSearchResult {
            platform: "wy".to_string(),
            songmid,
            name,
            singer,
            album,
            album_pic: None,
            duration_ms,
            year,
            music_info,
        });
    }
    Ok(out)
}

/// Unix 毫秒时间戳 → 公历年份（civil_from_days 算法，无 chrono 依赖）
fn year_from_unix_ms(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let z = ms / 1000 / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    Some((yoe + era * 400).to_string())
}

// ---------------------------------------------------------------- 脚本网络桥

/// 音源脚本发出的 HTTP 请求（前端 Worker 经 IPC 转发；body 以 base64/文本二选一）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyHttpRequest {
    pub url: String,
    #[serde(default = "default_method")]
    pub method: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_text: Option<String>,
    #[serde(default)]
    pub body_b64: Option<String>,
    /// 毫秒（洛雪协议上限 60s）
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

fn default_method() -> String {
    "GET".to_string()
}

/// 网络桥响应（对齐洛雪 request 回调的 resp 形状：statusCode/headers/body/raw）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyHttpResponse {
    pub status: u16,
    pub status_message: String,
    /// 小写头名（reqwest 头名本身小写）
    pub headers: Vec<(String, String)>,
    /// 原始字节（base64）——脚本的 resp.raw
    pub body_b64: String,
    /// UTF-8 lossy 文本——脚本的 resp.body（是否 JSON 由前端再尝试解析，与 needle 行为一致）
    pub body_text: Option<String>,
}

/// 脚本网络桥 / 在线导入 / 下载共用客户端：跟随 5 跳重定向
pub fn bridge_client() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("重定向次数过多");
                }
                if host_is_blocked(attempt.url()) {
                    return attempt.error("重定向目标受限（不允许访问本机 / 内网地址）");
                }
                attempt.follow()
            }))
            // 对齐洛雪 needle：HTTP/1.1 only。reqwest 默认按 ALPN 协商 h2，部分平台网关
            // （酷狗/网易云等）对 h2 与 1.1 的响应行为不同，会造成「洛雪能跑这里不能」
            .http1_only()
            .build()
            .expect("构建网络桥 HTTP 客户端失败")
    })
}

pub fn bridge_http(req: ProxyHttpRequest) -> Result<ProxyHttpResponse, String> {
    validate_proxy_url(&req.url)?;
    let method = reqwest::Method::from_bytes(req.method.to_ascii_uppercase().as_bytes())
        .map_err(|e| format!("非法 HTTP 方法 {}: {e}", req.method))?;
    validate_headers(&req.headers)?;
    let mut r = bridge_client().request(method, &req.url);
    let mut has_ua = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("user-agent") && !v.trim().is_empty() {
            has_ua = true;
        }
        r = r.header(k.as_str(), v);
    }
    // 未设置 UA 时给一个浏览器 UA：不少平台接口会拒绝无 UA 请求
    if !has_ua {
        r = r.header("User-Agent", UA_DESKTOP);
    }
    if let Some(b64) = &req.body_b64 {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("请求体解码失败: {e}"))?;
        r = r.body(bytes);
    } else if let Some(text) = &req.body_text {
        r = r.body(text.clone());
    }
    let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(20_000).clamp(1, 60_000));
    r = r.timeout(timeout);
    let resp = r.send().map_err(|e| {
        log::warn!(
            "[音源桥] {} {} 请求失败: {}",
            req.method,
            redact_url_for_log(&req.url),
            crate::error::reqwest_error_for_log(&e)
        );
        format!("请求失败：{}", crate::error::http_error_text(&e))
    })?;
    let status = resp.status();
    let status_message = status.canonical_reason().unwrap_or("").to_string();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let total = resp.content_length();
    if let Some(t) = total {
        if t > BRIDGE_BODY_CAP {
            return Err(format!("脚本接口响应过大（{t} 字节）"));
        }
    }
    let mut bytes = Vec::new();
    resp.take(BRIDGE_BODY_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取响应失败: {e}"))?;
    if bytes.len() as u64 > BRIDGE_BODY_CAP {
        return Err("脚本接口响应超过 20MB 上限".to_string());
    }
    // 日志脱敏：URL 去掉 userinfo/query 值，响应只记魔数十六进制而非正文（防 token/key 明文落日志）
    let head_hex: String = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
    log::info!(
        "[音源桥] {} {} -> {} ({}B) magic={}",
        req.method,
        redact_url_for_log(&req.url),
        status,
        bytes.len(),
        head_hex
    );
    let body_text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(ProxyHttpResponse {
        status: status.as_u16(),
        status_message,
        headers,
        body_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
        body_text: Some(body_text),
    })
}

/// 日志用 URL 脱敏：剥离 userinfo、fragment 与 query 值，只保留非敏感的 query 键名
pub(crate) fn redact_url_for_log(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw) else {
        return "<invalid-url>".to_string();
    };
    let keys: Vec<String> = u
        .query_pairs()
        .map(|(k, _)| k.into_owned().chars().take(40).collect())
        .take(20)
        .collect();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_query(None);
    u.set_fragment(None);
    let base = u.to_string();
    if keys.is_empty() {
        base
    } else {
        format!("{base} [query keys: {}]", keys.join(", "))
    }
}

// ---------------------------------------------------------------- 封面取回 / 在线下载

/// 取回远程图片字节（cover://online/{token} 路由用；失败返回 Err → 404）
pub fn fetch_image(url: &str, headers: &[(String, String)]) -> Result<Vec<u8>, String> {
    validate_proxy_url(url)?;
    let mut r = bridge_client().get(url).timeout(Duration::from_secs(20));
    let mut has_ua = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("user-agent") && !v.trim().is_empty() {
            has_ua = true;
        }
        r = r.header(k.as_str(), v);
    }
    // 部分图床（如酷狗 singerimg）对无 UA 请求直接返回 403：与网络桥一致补浏览器 UA
    if !has_ua {
        r = r.header("User-Agent", UA_DESKTOP);
    }
    let resp = r
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| online_http_error("封面请求", url, &e))?;
    if let Some(t) = resp.content_length() {
        if t > IMAGE_CAP {
            return Err(format!("封面过大（{t} 字节，超过 8MB 上限）"));
        }
    }
    let mut bytes = Vec::new();
    resp.take(IMAGE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("封面读取失败: {e}"))?;
    if bytes.len() as u64 > IMAGE_CAP {
        return Err("封面超过 8MB 上限".to_string());
    }
    Ok(bytes)
}

/// 清理文件名：剥掉路径分隔符与不可见控制字符，防目录穿越（下载目标由前端
/// 通过系统对话框选择目录后传入，文件名按「歌手 - 歌名」拼接，仍需兜底消毒）
fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim().to_string();
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        // Windows 保留设备名（CON/PRN/AUX/NUL/COM1-9/LPT1-9，含带扩展名变体如
        // CON.mp3）作为文件名会让 File::create 直接失败；加前缀规避。各平台
        // 统一行为，避免同名歌曲跨平台落盘名不一致。
        let base = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
        const RESERVED: &[&str] = &[
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        let guarded = if RESERVED.contains(&base.as_str()) {
            format!("_{trimmed}")
        } else {
            trimmed
        };
        truncate_file_name(&guarded, 200)
    }
}

const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "ogg", "opus", "wav", "ape", "wma",
];

/// 按 UTF-8 字节上限截断文件名并保留音频扩展名（避免 180 个汉字 = 540 字节超 NAME_MAX）
fn truncate_file_name(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| AUDIO_EXTS.contains(&e.as_str()));
    let ext_suffix = ext.map(|e| format!(".{e}")).unwrap_or_default();
    let stem = name
        .strip_suffix(&ext_suffix)
        .filter(|_| !ext_suffix.is_empty())
        .unwrap_or(name);
    let budget = max_bytes.saturating_sub(ext_suffix.len());
    let mut stem_out = String::new();
    for ch in stem.chars() {
        if stem_out.len() + ch.len_utf8() > budget {
            break;
        }
        stem_out.push(ch);
    }
    let stem_out = stem_out.trim_end_matches('.').trim_end();
    if stem_out.is_empty() {
        format!("download{ext_suffix}")
    } else {
        format!("{stem_out}{ext_suffix}")
    }
}

/// 按魔数嗅探音频真实扩展名（用于纠正 URL 无扩展名或后缀与实际容器不符的情况）
fn sniff_audio_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"fLaC") {
        return Some("flac");
    }
    if bytes.starts_with(b"OggS") {
        let head = &bytes[..bytes.len().min(4096)];
        return Some(if head.windows(8).any(|w| w == b"OpusHead") {
            "opus"
        } else {
            "ogg"
        });
    }
    if bytes.len() > 11 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }
    if bytes.len() > 11 && &bytes[4..8] == b"ftyp" {
        return Some("m4a");
    }
    // ADTS AAC（0xFFF1/0xFFF9）：需先于 MP3 帧同步判定（AAC 的 layer 位为 00）
    if bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xF6) == 0xF0 {
        return Some("aac");
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2
            && bytes[0] == 0xFF
            && (bytes[1] & 0xE0) == 0xE0
            && (bytes[1] & 0x06) != 0)
    {
        return Some("mp3");
    }
    if bytes.starts_with(b"MAC ") {
        return Some("ape");
    }
    if bytes.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ]) {
        return Some("wma");
    }
    None
}

/// 用真实音频扩展名替换文件名后缀（保留标题主名）
fn with_audio_extension(file_name: &str, ext: &str) -> String {
    let cleaned = sanitize_file_name(file_name);
    if let Some((stem, old_ext)) = cleaned.rsplit_once('.') {
        if AUDIO_EXTS.contains(&old_ext.to_ascii_lowercase().as_str()) && !stem.is_empty() {
            return format!("{stem}.{ext}");
        }
    }
    format!("{cleaned}.{ext}")
}

fn numbered_file_name(base: &str, n: u32) -> String {
    if n == 0 {
        return base.to_string();
    }
    if let Some((stem, ext)) = base.rsplit_once('.') {
        if AUDIO_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
            return truncate_file_name(&format!("{stem} ({n}).{ext}"), 240);
        }
    }
    truncate_file_name(&format!("{base} ({n})"), 240)
}

/// 下载中途失败/超时/取消时的临时文件与预留占位清理守卫（Drop 自动清理，杜绝半成品遗留）
struct DownloadCleanupGuard {
    tmp_path: PathBuf,
    reserved_dest: Option<PathBuf>,
    committed: bool,
}

impl Drop for DownloadCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp_path);
        if !self.committed {
            if let Some(p) = &self.reserved_dest {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

fn is_non_audio_content_type(ct: &str) -> bool {
    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("text/")
        || essence.contains("html")
        || essence.contains("xml")
        || essence.contains("json")
        || essence == "application/javascript"
}

/// 已校验的 HTTP 响应体流式写入 `dir`：魔数/Content-Type 校验、真实扩展名纠正、
/// create_new 原子占位绝不覆盖同名既有文件、写临时 .part 成功后原子改名、失败清理全部残留。
fn write_verified_download<R: std::io::Read>(
    reader: &mut R,
    content_length: Option<u64>,
    content_type: &str,
    dir: &str,
    file_name: &str,
    emit_progress: impl Fn(DownloadProgress),
) -> Result<String, String> {
    if content_length == Some(0) {
        return Err("下载内容为空（0 字节）".to_string());
    }
    if let Some(len) = content_length {
        if len > MAX_DOWNLOAD_BYTES {
            return Err("下载文件超过大小上限（2GB）".to_string());
        }
    }
    if is_non_audio_content_type(content_type) {
        return Err(format!(
            "上游返回的不是音频内容（Content-Type: {content_type}）"
        ));
    }

    std::fs::create_dir_all(dir).map_err(|e| format!("创建下载目录失败: {e}"))?;
    // 先读首块做魔数嗅探（最多预读 64KB 保证完整文件头入缓冲，HTML/JSON 错误页不落盘）
    let mut first = vec![0u8; 64 * 1024];
    let mut first_len = 0usize;
    while first_len < first.len() {
        let n = reader
            .read(&mut first[first_len..])
            .map_err(|e| format!("读取音频流失败: {e}"))?;
        if n == 0 {
            break;
        }
        first_len += n;
    }
    let prefix = &first[..first_len];
    let magic_ext = sniff_audio_ext(prefix);
    let ct_is_audio = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .starts_with("audio/");
    let Some(actual_ext) = magic_ext.map(str::to_string).or_else(|| {
        if ct_is_audio {
            // 音频 MIME 明确但首块未匹配已知魔数：退回文件名原扩展名或 mp3
            let clean = sanitize_file_name(file_name);
            clean
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .filter(|e| AUDIO_EXTS.contains(&e.as_str()))
                .or_else(|| Some("mp3".to_string()))
        } else {
            None
        }
    }) else {
        return Err("无法识别的音频格式（文件头非音频魔数）".to_string());
    };

    let base_name = with_audio_extension(file_name, &actual_ext);

    // 临时文件：同目录内短名 create_new，杜绝并发冲突与长文件名超限
    static PART_SEQ: AtomicU64 = AtomicU64::new(0);
    let mut tmp_file = None;
    let mut tmp_path = PathBuf::new();
    for _ in 0..100 {
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = now_millis() as u64;
        let candidate = PathBuf::from(dir).join(format!(
            ".lanmusic-dl-{}-{seq}-{nanos}.part",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                tmp_path = candidate;
                tmp_file = Some(f);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建下载临时文件失败: {e}")),
        }
    }
    // 先声明 guard、后声明 file：栈展开时 file 先关闭，guard 再删除已关闭的临时文件
    let mut guard = DownloadCleanupGuard {
        tmp_path: tmp_path.clone(),
        reserved_dest: None,
        committed: false,
    };
    let mut file = tmp_file.ok_or_else(|| "无法分配唯一临时文件".to_string())?;

    use std::io::Write;
    let total = content_length.unwrap_or(0);
    let mut downloaded = 0u64;
    let mut last_emit = Instant::now();
    if first_len > 0 {
        file.write_all(prefix)
            .map_err(|e| format!("写入文件失败: {e}"))?;
        downloaded += first_len as u64;
    }
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            // 读取失败后先把错误抛出，guard 会在栈展开时清理临时文件
            log::warn!("在线下载读取中断: {e}");
            format!("下载中断: {e}")
        })?;
        if n == 0 {
            break;
        }
        if downloaded.saturating_add(n as u64) > MAX_DOWNLOAD_BYTES {
            return Err("下载文件超过大小上限（2GB）".to_string());
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入文件失败: {e}"))?;
        downloaded += n as u64;
        if last_emit.elapsed() >= Duration::from_millis(200) {
            last_emit = Instant::now();
            emit_progress(DownloadProgress { downloaded, total });
        }
    }
    if downloaded == 0 {
        return Err("下载内容为空（0 字节）".to_string());
    }
    if let Some(expected) = content_length {
        if downloaded != expected {
            return Err(format!("下载不完整（{downloaded}/{expected} 字节）"));
        }
    }
    file.sync_all().map_err(|e| format!("落盘同步失败: {e}"))?;
    drop(file);

    // create_new 原子预留最终文件名：任何已存在的同名文件（含用户曲库原文件）绝不覆盖
    let mut reserved_path = None;
    for n in 0..100_000u32 {
        let candidate = PathBuf::from(dir).join(numbered_file_name(&base_name, n));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(placeholder) => {
                drop(placeholder);
                reserved_path = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("预留下载文件名失败: {e}")),
        }
    }
    let dest = reserved_path.ok_or_else(|| "同名文件过多，无法生成唯一文件名".to_string())?;
    guard.reserved_dest = Some(dest.clone());
    std::fs::rename(&tmp_path, &dest).map_err(|e| format!("写入目标文件失败: {e}"))?;
    guard.committed = true;

    emit_progress(DownloadProgress { downloaded, total });
    log::info!("在线下载完成: {} ({downloaded} bytes)", dest.display());
    Ok(dest.display().to_string())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
}

/// 流式下载在线文件到指定目录（进度经 `online:download-progress` 事件，200ms 节流）。
/// 先写临时 .part 文件，校验与同步完成后原子改名；失败自动清理临时文件与预留占位。
pub fn download_file(
    app: &AppHandle,
    url: &str,
    headers: &[(String, String)],
    dir: &str,
    file_name: &str,
    meta: Option<&DownloadMeta>,
) -> Result<String, String> {
    validate_proxy_url(url)?;
    validate_headers(headers)?;
    let mut r = bridge_client().get(url).timeout(Duration::from_secs(3600));
    let mut has_ua = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        }
        r = r.header(k.as_str(), v);
    }
    if !has_ua {
        r = r.header("User-Agent", UA_DESKTOP);
    }
    let mut resp = r
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| online_http_error("在线下载请求", url, &e))?;
    let total = resp.content_length();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let dest = write_verified_download(&mut resp, total, &content_type, dir, file_name, |p| {
        let _ = app.emit(DOWNLOAD_PROGRESS_EVENT, p);
    })?;
    let dest_path = PathBuf::from(&dest);
    if let Some(meta) = meta {
        write_download_tags(&dest_path, meta);
    }
    Ok(dest)
}

/// 下载文件的元数据（前端随 `online_download` 传入，落盘后写入音频标签）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
    /// 搜索结果登记的封面代理 token（`cover://online/{token}` 同源），Rust 侧取图写嵌入封面
    pub cover_token: Option<String>,
    /// 内置歌词（行级 LRC），写入 USLT/LYRICS 标签
    pub lyric: Option<String>,
    /// 外置逐字歌词（含罗马音/译文副行的多时间标签 LRC），落盘为同名 .lrc 文件
    pub external_lrc: Option<String>,
}

const TAG_COVER_CAP: u64 = 8 * 1024 * 1024;

/// 从封面代理 token 取图片字节（registry 查 URL，走网络桥）。失败返回 None，
/// 不阻塞下载（标签其余字段照常写入）。
fn fetch_cover_bytes(token: &str) -> Option<(Vec<u8>, lofty::picture::MimeType)> {
    let target = proxy_target(token)?;
    let mut r = bridge_client()
        .get(&target.url)
        .timeout(Duration::from_secs(20));
    for (k, v) in &target.headers {
        r = r.header(k.as_str(), v);
    }
    let resp = r.send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    resp.take(TAG_COVER_CAP + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > TAG_COVER_CAP {
        return None;
    }
    let mime = crate::metadata::sniff_image_mime(&bytes)?;
    Some((bytes, mime))
}

/// 下载完成后把标题/艺人/专辑/封面/歌词写进音频标签（lofty，按实际格式
/// 自动选 ID3v2 / Vorbis Comment / MP4 ilst）。失败只记日志：文件本身已
/// 下载成功，标签缺失不应让整个下载报错。
fn write_download_tags(dest: &Path, meta: &DownloadMeta) {
    // 外置歌词 sidecar 与标签写入相互独立（标签失败不影响 .lrc 落盘）
    if let Some(lrc) = meta
        .external_lrc
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let sidecar = dest.with_extension("lrc");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&sidecar)
        {
            Ok(mut f) => {
                use std::io::Write as _;
                match f.write_all(lrc.as_bytes()) {
                    Ok(()) => log::info!("外置歌词已写入: {}", sidecar.display()),
                    Err(e) => log::warn!("写入外置歌词失败 {}: {e}", sidecar.display()),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                log::warn!(
                    "同名外置歌词已存在，跳过写入（不覆盖）: {}",
                    sidecar.display()
                );
            }
            Err(e) => log::warn!("写入外置歌词失败 {}: {e}", sidecar.display()),
        }
    }
    if let Err(e) = write_download_tags_inner(dest, meta) {
        log::warn!("写入音频标签失败 {}: {e}", dest.display());
    } else {
        log::info!("音频标签已写入: {}", dest.display());
    }
}

fn write_download_tags_inner(dest: &Path, meta: &DownloadMeta) -> Result<(), String> {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::{BoundTaggedFile, TaggedFileExt};
    use lofty::picture::{Picture, PictureType};
    use lofty::tag::{Accessor, ItemKey, ItemValue, Tag, TagItem};

    let has_any = meta
        .title
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        || meta
            .artist
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        || meta
            .album
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        || meta
            .year
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        || meta.cover_token.is_some()
        || meta
            .lyric
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
    if !has_any {
        return Ok(());
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dest)
        .map_err(|e| format!("打开文件失败: {e}"))?;
    let mut bound = BoundTaggedFile::read_from(file, ParseOptions::new())
        .map_err(|e| format!("解析音频格式失败: {e}"))?;
    // 取（或新建）主标签：刚下载的文件通常无标签
    if bound.primary_tag_mut().is_none() && bound.first_tag_mut().is_none() {
        bound.insert_tag(Tag::new(bound.file_type().primary_tag_type()));
    }
    let tag = match bound.primary_tag_mut() {
        Some(t) => t,
        None => bound
            .first_tag_mut()
            .ok_or_else(|| "创建音频标签失败".to_string())?,
    };
    if let Some(t) = meta.title.as_deref().filter(|s| !s.trim().is_empty()) {
        tag.set_title(t.to_string());
    }
    if let Some(a) = meta.artist.as_deref().filter(|s| !s.trim().is_empty()) {
        tag.set_artist(a.to_string());
    }
    if let Some(a) = meta.album.as_deref().filter(|s| !s.trim().is_empty()) {
        tag.set_album(a.to_string());
    }
    if let Some(y) = meta.year.as_deref().filter(|s| s.parse::<i32>().is_ok()) {
        tag.insert(TagItem::new(ItemKey::Year, ItemValue::Text(y.to_string())));
    }
    if let Some((bytes, mime)) = meta.cover_token.as_deref().and_then(fetch_cover_bytes) {
        // 文件自带封面时尊重原封面（CDN 直链极少内嵌封面，多数为空）
        if tag.pictures().is_empty() {
            let pic = Picture::unchecked(bytes)
                .pic_type(PictureType::CoverFront)
                .mime_type(mime)
                .build();
            tag.push_picture(pic);
        }
    }
    if let Some(l) = meta.lyric.as_deref().filter(|s| !s.trim().is_empty()) {
        tag.insert(TagItem::new(
            ItemKey::Lyrics,
            ItemValue::Text(l.to_string()),
        ));
    }
    bound
        .save(WriteOptions::default())
        .map_err(|e| format!("写回文件失败: {e}"))
}

/// 在线歌词结果：主歌词 + 可选的翻译 / 罗马音副歌词（均为标准 LRC 文本）。
/// 翻译 / 罗马音行的时间戳与主歌词同句对齐（或近似对齐），由前端按起点时间合并。
#[derive(serde::Serialize)]
pub struct LyricResult {
    pub lyric: Option<String>,
    pub trans: Option<String>,
    pub roma: Option<String>,
}

/// 按平台取歌词：kw/wy 行级 LRC；kg 走 KRC 逐字歌词（解密后转多时间标签 LRC，
/// 并从 `[language:...]` 标签提取逐行翻译与逐字罗马音）；tx 走 musicu QRC 逐字歌词
/// （crypt=1 加密载荷，QQ 改版 3DES + zlib，解密后转多时间标签 LRC + 翻译/罗马音）。
pub fn fetch_lyric(platform: &str, songmid: &str) -> Result<Option<LyricResult>, String> {
    if songmid.is_empty() {
        return Ok(None);
    }
    let client = search_client();
    match platform {
        "kw" => {
            // 酷我开放接口：逐行歌词数组 → 拼成标准 LRC
            let url = format!(
                "https://kuwo.cn/openapi/v1/www/lyric/getlyric?musicId={songmid}&httpsStatus=1"
            );
            let v: serde_json::Value = client
                .get(&url)
                .header("User-Agent", UA_DESKTOP)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| online_http_error("酷我歌词请求", &url, &e))?;
            if v.get("code").and_then(|x| x.as_i64()) != Some(200) {
                return Ok(None);
            }
            let list = match v.pointer("/data/lrclist").and_then(|x| x.as_array()) {
                Some(l) => l,
                None => return Ok(None),
            };
            let mut out = String::new();
            for item in list {
                let line = item
                    .get("lineLyric")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default();
                let t = item
                    .get("time")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let mm = (t / 60.0).floor() as i64;
                let ss = t - (mm as f64) * 60.0;
                out.push_str(&format!("[{mm:02}:{ss:05.2}]{line}\n"));
            }
            Ok((!out.is_empty()).then_some(LyricResult {
                lyric: Some(out),
                trans: None,
                roma: None,
            }))
        }
        "wy" => {
            // 网易云公开接口：lrc 主歌词 + tlyric 翻译 + romalrc 罗马音（有则返回）
            let url =
                format!("https://music.163.com/api/song/lyric?id={songmid}&lv=-1&tv=-1&rv=-1");
            let v: serde_json::Value = client
                .get(&url)
                .header("User-Agent", UA_DESKTOP)
                .header("Referer", "https://music.163.com/")
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| online_http_error("网易云歌词请求", &url, &e))?;
            let pick = |ptr: &str| {
                v.pointer(ptr)
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            };
            let lyric = pick("/lrc/lyric");
            let trans = pick("/tlyric/lyric");
            let roma = pick("/romalrc/lyric");
            if lyric.is_none() && trans.is_none() && roma.is_none() {
                return Ok(None);
            }
            Ok(Some(LyricResult { lyric, trans, roma }))
        }
        "kg" => {
            // 酷狗 KRC 逐字歌词：搜索（hash 匹配）→ 下载（krc1 魔数 + XOR + zlib）→
            // 解密后是 `[秒,时长]<偏移,持续,0>字...` 格式，转换为多时间标签 LRC
            // （`[行起]字[词起]字...[行尾]`），前端 parseWordLrc 直接消费出逐字时间轴。
            // 注意：密钥是 16 字节（酷狗已弃用旧的 4 字节 [64,71,86,129]），来源见
            // LDDC 项目（GPL-3.0）core/decryptor。
            const KRC_KEY: &[u8] = b"@Gaw^2tGQ61-\xce\xd2ni";
            let surl = format!(
                "https://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword=&duration=&hash={songmid}"
            );
            let sv: serde_json::Value = client
                .get(&surl)
                .header("User-Agent", UA_DESKTOP)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| online_http_error("酷狗歌词搜索", &surl, &e))?;
            let Some(cand) = sv
                .get("candidates")
                .and_then(|x| x.as_array())
                .and_then(|a| a.first())
                .cloned()
            else {
                return Ok(None);
            };
            let Some(id) = cand.get("id").and_then(|x| x.as_str()) else {
                return Ok(None);
            };
            let Some(accesskey) = cand.get("accesskey").and_then(|x| x.as_str()) else {
                return Ok(None);
            };
            let durl = format!(
                "https://krcs.kugou.com/download?ver=1&client=mobi&id={id}&accesskey={accesskey}&fmt=krc&charset=utf8"
            );
            let dv: serde_json::Value = client
                .get(&durl)
                .header("User-Agent", UA_DESKTOP)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| online_http_error("酷狗歌词下载", &durl, &e))?;
            let Some(content_b64) = dv.get("content").and_then(|x| x.as_str()) else {
                return Ok(None);
            };
            let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(content_b64) else {
                return Ok(None);
            };
            if raw.len() <= 4 || &raw[..4] != b"krc1" {
                return Ok(None);
            }
            let data = &raw[4..];
            let dec: Vec<u8> = data
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ KRC_KEY[i % KRC_KEY.len()])
                .collect();
            let Some(krc_text) = miniz_oxide::inflate::decompress_to_vec_zlib(&dec)
                .ok()
                .and_then(|v| String::from_utf8(v).ok())
            else {
                return Ok(None);
            };
            Ok(krc_to_lyric(&krc_text))
        }
        "tx" => {
            // 首选 musicu GetPlayLyricInfo：加密 QRC 逐字歌词（crypt=1 + qrc=1），
            // 同时可取翻译（trans）与罗马音（roma，同为加密载荷，QRC 行式）
            if let Some(r) = fetch_tx_qrc(client, songmid) {
                return Ok(Some(r));
            }
            // 兜底：旧公开歌词接口（无逐字，仅行级 LRC + 翻译）。
            // nobase64=1 直接返回明文；必须带 Referer: https://y.qq.com/
            let url = format!(
                "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={songmid}&format=json&nobase64=1"
            );
            let v: serde_json::Value = client
                .get(&url)
                .header("User-Agent", UA_DESKTOP)
                .header("Referer", "https://y.qq.com/")
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json())
                .map_err(|e| online_http_error("QQ 歌词请求", &url, &e))?;
            let pick = |key: &str| {
                v.get(key)
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            };
            let lyric = pick("lyric");
            let trans = pick("trans");
            if lyric.is_none() && trans.is_none() {
                return Ok(None);
            }
            Ok(Some(LyricResult {
                lyric,
                trans,
                roma: None,
            }))
        }
        _ => Ok(None),
    }
}

/// 单条 KRC 内容行的解析数据（含未被主输出发出的空行，供 language 标签按下标对齐）
struct KrcLineData {
    start: u64,
    end: u64,
    /// 词段：`(绝对起点 ms, 文本)`（`<偏移,持续,0>文本`）
    words: Vec<(u64, String)>,
    /// 无词标签时的整行文本（`[起,时长]整行`）
    plain: String,
}

impl KrcLineData {
    /// 该行是否会出现在主输出中（有词或有可显示文本）
    fn emittable(&self) -> bool {
        !self.plain.trim().is_empty() || self.words.iter().any(|(_, t)| !t.trim().is_empty())
    }
}

/// 时间标签：`[mm:ss.mmm]`
fn fmt_lrc_tag(ms: u64) -> String {
    let mm = ms / 60_000;
    let ss = (ms % 60_000) / 1000;
    let mmm = ms % 1000;
    format!("[{mm}:{ss:02}.{mmm:03}]")
}

/// QRC 解析结果 → 多时间标签逐字 LRC（`[行起]词[词起]词...[行尾]`，与 KRC 输出同格式，
/// 前端 parseWordLrc 直接消费逐字高亮）；无词行按行级纯文本输出，间奏占位行跳过。
fn qrc_to_word_lrc(lines: &[crate::qrc::QrcLine]) -> Option<String> {
    let mut out = String::new();
    for l in lines {
        if l.words.is_empty() {
            let text = l.text.trim();
            if !text.is_empty() {
                out.push_str(&fmt_lrc_tag(l.start_time));
                out.push_str(text);
                out.push('\n');
            }
            continue;
        }
        let mut tags = String::new();
        let mut last_start = l.start_time;
        for (i, w) in l.words.iter().enumerate() {
            if i > 0 {
                tags.push_str(&fmt_lrc_tag(w.start_time));
            }
            tags.push_str(&w.word);
            last_start = last_start.max(w.start_time);
        }
        if tags.is_empty() {
            continue;
        }
        out.push_str(&fmt_lrc_tag(l.start_time));
        out.push_str(&tags);
        out.push_str(&fmt_lrc_tag(l.end_time.max(last_start)));
        out.push('\n');
    }
    (!out.is_empty()).then_some(out)
}

/// QRC 行 → 普通行级 LRC（翻译/罗马音副歌词用：前端按行起点时间挂到主歌词行上）
fn qrc_to_line_lrc(lines: &[crate::qrc::QrcLine]) -> Option<String> {
    let mut out = String::new();
    for l in lines {
        let text = l.text.trim();
        if text.is_empty() {
            continue;
        }
        out.push_str(&fmt_lrc_tag(l.start_time));
        out.push_str(text);
        out.push('\n');
    }
    (!out.is_empty()).then_some(out)
}

/// QQ 翻译/罗马音字段解码：加密 hex 载荷 → 明文；译词是普通 LRC，罗马音是 QRC 行式；
/// 统一归一成行级 LRC（解析不了则原样返回明文，交给前端 parseLrc 处理）
fn tx_sub_lrc(data: &serde_json::Value, key: &str) -> Option<String> {
    let raw = data.get(key)?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let plain = crate::qrc::decrypt_hex(raw).unwrap_or_else(|| raw.to_string());
    let plain = plain.trim();
    if plain.is_empty() {
        return None;
    }
    if let Some(lines) = crate::qrc::parse(plain) {
        if let Some(lrc) = qrc_to_line_lrc(&lines) {
            return Some(lrc);
        }
    }
    Some(plain.to_string())
}

/// QQ musicu GetPlayLyricInfo：加密 QRC 逐字歌词 + 翻译 + 罗马音（匿名可用）。
/// 失败/无内容返回 None，由调用方回退旧公开歌词接口（行级 LRC）
fn fetch_tx_qrc(client: &reqwest::blocking::Client, songmid: &str) -> Option<LyricResult> {
    let body = serde_json::json!({
        "comm": { "ct": 24, "cv": 4747474, "format": "json" },
        "lyric": {
            "module": "music.musichallSong.PlayLyricInfo",
            "method": "GetPlayLyricInfo",
            "param": {
                "songMid": songmid,
                "crypt": 1,
                "qrc": 1,
                "trans": 1,
                "roma": 1,
                "lrc_t": 0,
                "qrc_t": 0,
                "trans_t": 0,
                "roma_t": 0,
                "type": 1
            }
        }
    });
    let v: serde_json::Value = client
        .post("https://u.y.qq.com/cgi-bin/musicu.fcg")
        .header("User-Agent", UA_DESKTOP)
        .header("Referer", "https://y.qq.com/")
        .json(&body)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .ok()?;
    let data = v.pointer("/lyric/data")?;
    let raw_lyric = data
        .get("lyric")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim();
    // 主歌词：加密 hex → QRC 解析 → 多时间标签逐字 LRC；解析不出 QRC 再尝试明文 LRC
    let mut lyric: Option<String> = None;
    if !raw_lyric.is_empty() {
        if let Some(lines) = crate::qrc::parse(raw_lyric) {
            lyric = qrc_to_word_lrc(&lines);
        }
        if lyric.is_none() {
            let plain = crate::qrc::decrypt_hex(raw_lyric).unwrap_or_else(|| raw_lyric.to_string());
            if let Some(lines) = crate::qrc::parse(plain.trim()) {
                lyric = qrc_to_word_lrc(&lines);
            } else if plain.contains('[') {
                lyric = Some(plain);
            }
        }
    }
    let trans = tx_sub_lrc(data, "trans");
    let roma = tx_sub_lrc(data, "roma");
    if lyric.is_none() && trans.is_none() && roma.is_none() {
        return None;
    }
    Some(LyricResult { lyric, trans, roma })
}

/// 把解密后的 KRC 文本解析为歌词三件套：
/// - 主歌词：多时间标签逐字 LRC（`[行起]词[词起]词...[行尾]`），前端 parseWordLrc 直接消费；
/// - 翻译 / 罗马音：取自 `[language:<base64 JSON>]` 元数据标签（酷狗 KRC 约定，解析口径
///   参考 LDDC 项目 GPL-3.0）：type 1 = 逐行翻译（下标对齐全部内容行）、type 0 = 逐字
///   罗马音（词数组与原文词按下标对齐，跳过无内容行的 offset 口径同 LDDC）。
///   各自输出为独立的标准 LRC 文本（与主歌词同句同起点），前端按行起点时间合并。
///
/// 整体无内容行时返回 None。
fn krc_to_lyric(krc: &str) -> Option<LyricResult> {
    // KRC 文件常带 UTF-8 BOM，先剥掉否则首个元数据行的 `[` 匹配不上
    let krc = krc.trim_start_matches('\u{feff}');
    // 内容行判定：`[` 开头且首个字段（到 `,` 或 `]`）能解析为毫秒数。
    let is_content_line = |line: &str| -> bool {
        let Some(inner) = line.strip_prefix('[') else {
            return false;
        };
        inner
            .split([',', ']'])
            .next()
            .unwrap_or("")
            .trim()
            .parse::<u64>()
            .is_ok()
    };

    // ---- 第一遍：收集全部内容行 + language 标签；其余元数据行原样保留 ----
    let mut lines: Vec<KrcLineData> = Vec::new();
    let mut language_tag: Option<String> = None;
    let mut meta = String::new();
    for raw_line in krc.lines() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let Some(inner) = line.strip_prefix('[') else {
            meta.push_str(line);
            meta.push('\n');
            continue;
        };
        let Some((header, rest)) = inner.split_once(']') else {
            meta.push_str(line);
            meta.push('\n');
            continue;
        };
        // language 元数据标签：`[language:<base64>]`（体积大，不透传给前端）
        if let Some(b64) = header.strip_prefix("language:") {
            if language_tag.is_none() {
                language_tag = Some(b64.trim().to_string());
            }
            continue;
        }
        if !is_content_line(line) {
            meta.push_str(line);
            meta.push('\n');
            continue;
        }
        let Ok(line_start_ms) = header.split(',').next().unwrap_or("").trim().parse::<u64>() else {
            continue;
        };
        let line_end_ms = header
            .split(',')
            .nth(1)
            .and_then(|d| d.trim().parse::<u64>().ok())
            .map(|d| line_start_ms + d)
            .unwrap_or(line_start_ms);
        // 词段：`<偏移,持续,0>文本` 逐段手动切分（不引入 regex 依赖）
        let mut words: Vec<(u64, String)> = Vec::new();
        if rest.contains('<') {
            for chunk in rest.split('<').skip(1) {
                let Some((params_str, text)) = chunk.split_once('>') else {
                    break;
                };
                let mut ps = params_str.split(',');
                let (Some(off), Some(_dur)) = (
                    ps.next().and_then(|x| x.trim().parse::<u64>().ok()),
                    ps.next().and_then(|x| x.trim().parse::<u64>().ok()),
                ) else {
                    break;
                };
                words.push((line_start_ms + off, text.to_string()));
            }
        }
        lines.push(KrcLineData {
            start: line_start_ms,
            end: line_end_ms,
            words,
            plain: if rest.contains('<') {
                String::new()
            } else {
                rest.to_string()
            },
        });
    }

    // ---- 第二遍：主歌词输出（元数据在前，内容行转多时间标签逐字；无词标签的行按行级文本输出）----
    let mut out = meta;
    for l in &lines {
        if l.words.is_empty() {
            if !l.plain.trim().is_empty() {
                out.push_str(&fmt_lrc_tag(l.start));
                out.push_str(&l.plain);
                out.push('\n');
            }
            continue;
        }
        let mut tags = String::new();
        let mut last_end = l.start;
        for (i, (st, text)) in l.words.iter().enumerate() {
            // 词起点标签：首个词已由行起点标签引导，后续词各自带起点
            if i > 0 {
                tags.push_str(&fmt_lrc_tag(*st));
            }
            tags.push_str(text);
            last_end = last_end.max(*st);
        }
        if tags.is_empty() {
            continue;
        }
        out.push_str(&fmt_lrc_tag(l.start));
        out.push_str(&tags);
        // 行尾空文本结束标签
        out.push_str(&fmt_lrc_tag(l.end.max(last_end)));
        out.push('\n');
    }
    if out.is_empty() {
        return None;
    }

    // ---- 第三遍：language 标签 → 翻译 / 罗马音 ----
    let mut trans = String::new();
    let mut roma = String::new();
    if let Some(tag) = language_tag {
        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(tag.trim()) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) {
                if let Some(arr) = v.get("content").and_then(|x| x.as_array()) {
                    for lang in arr {
                        let Some(rows) = lang.get("lyricContent").and_then(|x| x.as_array()) else {
                            continue;
                        };
                        match lang.get("type").and_then(|x| x.as_i64()) {
                            // 逐行翻译：第 i 行翻译 ↔ 第 i 条内容行（对齐全部行，同 LDDC）
                            Some(1) => {
                                for (i, row) in rows.iter().enumerate() {
                                    let Some(l) = lines.get(i) else { break };
                                    let text = row
                                        .get(0)
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    if text.is_empty() || !l.emittable() {
                                        continue;
                                    }
                                    trans.push_str(&fmt_lrc_tag(l.start));
                                    trans.push_str(&text);
                                    trans.push('\n');
                                }
                            }
                            // 逐字罗马音：词数组 ↔ 原文词按下标对齐；
                            // 无内容行不占用罗马音下标（offset 跳过口径同 LDDC）
                            Some(0) => {
                                let mut offset = 0usize;
                                for (i, l) in lines.iter().enumerate() {
                                    if !l.emittable() {
                                        offset += 1;
                                        continue;
                                    }
                                    let Some(rwords) =
                                        rows.get(i - offset).and_then(|x| x.as_array())
                                    else {
                                        continue;
                                    };
                                    let mut s = String::new();
                                    s.push_str(&fmt_lrc_tag(l.start));
                                    for (j, w) in rwords.iter().enumerate() {
                                        if j > 0 {
                                            match l.words.get(j) {
                                                Some((st, _)) => s.push_str(&fmt_lrc_tag(*st)),
                                                // 原文词数少于罗马音词数：多余的丢弃
                                                None => break,
                                            }
                                        }
                                        s.push_str(w.as_str().unwrap_or(""));
                                    }
                                    s.push_str(&fmt_lrc_tag(l.end));
                                    s.push('\n');
                                    roma.push_str(&s);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    Some(LyricResult {
        lyric: Some(out),
        trans: (!trans.is_empty()).then_some(trans),
        roma: (!roma.is_empty()).then_some(roma),
    })
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_script_header_meta() {
        let script = r#"/**
 * @name 测试音乐源
 * @description 我只是一个测试音乐源哦
 * @version 1.0.0
 * @author xxx
 * @homepage http://xxx
 */
const { EVENT_NAMES, request, on, send } = globalThis.lx
on(EVENT_NAMES.request, () => { return Promise.reject(new Error('e')) })
"#;
        let meta = parse_script_meta(script);
        assert_eq!(meta.name, "测试音乐源");
        assert_eq!(meta.description.as_deref(), Some("我只是一个测试音乐源哦"));
        assert_eq!(meta.version.as_deref(), Some("1.0.0"));
        assert_eq!(meta.author.as_deref(), Some("xxx"));
        assert_eq!(meta.homepage.as_deref(), Some("http://xxx"));
    }

    #[test]
    fn script_meta_defaults_and_no_header() {
        let meta = parse_script_meta("const a = 1");
        assert_eq!(meta.name, "未命名音源");
        assert_eq!(
            meta,
            ScriptMeta {
                name: "未命名音源".into(),
                ..Default::default()
            }
        );
        // 字段缺省可删注释行
        let meta2 = parse_script_meta("/**\n * @name 只有名字\n */\nconst a = 1");
        assert_eq!(meta2.name, "只有名字");
        assert!(meta2.description.is_none());
        // 冒号分隔容忍
        let meta3 = parse_script_meta("/**\n * @version: 2.1\n */");
        assert_eq!(meta3.version.as_deref(), Some("2.1"));
    }

    #[test]
    fn relaxes_single_quote_json() {
        let raw = "{'A':'x','B':'say \"hi\"','C':'','N':123,'arr':[{'K':'v'}]}";
        let fixed = relax_single_quotes(raw);
        let v: serde_json::Value = serde_json::from_str(&fixed).expect("转换后应为合法 JSON");
        assert_eq!(v["A"], "x");
        assert_eq!(v["B"], "say \"hi\"");
        assert_eq!(v["C"], "");
        assert_eq!(v["N"], 123);
        assert_eq!(v["arr"][0]["K"], "v");
    }

    #[test]
    fn parses_bang_comment_header() {
        // 聚合音源惯用 /*! 保留注释头（如豆包定制 v11.11）
        let script = r#"/*!
 * @name 豆包定制[聚合音源]
 * @description v11.11接口满编版
 * @author 豆包定制
 */
const a = 1"#;
        let meta = parse_script_meta(script);
        assert_eq!(meta.name, "豆包定制[聚合音源]");
        assert_eq!(meta.author.as_deref(), Some("豆包定制"));
    }

    #[test]
    fn year_from_unix_ms_works() {
        // 2018-08-17 ≈ 1534464000000ms；1970-01-01 00:00:00.000 = 1970
        assert_eq!(year_from_unix_ms(1534464000000), Some("2018".to_string()));
        assert_eq!(year_from_unix_ms(0), None);
        assert_eq!(year_from_unix_ms(-5), None);
        // 2005-11-01 ≈ 1130803200000
        assert_eq!(year_from_unix_ms(1130803200000), Some("2005".to_string()));
    }

    #[test]
    fn download_tags_written_to_wav() {
        use lofty::file::TaggedFileExt;
        use lofty::tag::ItemKey;
        // 构造最小合法 WAV（44 字节头 + 8kHz 8bit mono 0.1s 静音）
        let sample_rate = 8000u32;
        let data_len = 800u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes()); // byte rate
        wav.extend_from_slice(&1u16.to_le_bytes()); // block align
        wav.extend_from_slice(&8u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&vec![128u8; data_len as usize]);

        let dir = std::env::temp_dir().join("lanmusic_tag_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tag_test.wav");
        std::fs::write(&path, &wav).unwrap();

        let meta = DownloadMeta {
            title: Some("测试标题".into()),
            artist: Some("测试艺人".into()),
            album: Some("测试专辑".into()),
            year: Some("2018".into()),
            cover_token: None,
            lyric: Some("[00:01.00]测试歌词".into()),
            external_lrc: None,
        };
        write_download_tags_inner(&path, &meta).expect("WAV 标签写入应成功");

        let tf = lofty::read_from_path(&path).unwrap();
        let tag = tf
            .primary_tag()
            .or_else(|| tf.first_tag())
            .expect("应有标签");
        assert_eq!(tag.get_string(ItemKey::TrackTitle), Some("测试标题"));
        assert_eq!(tag.get_string(ItemKey::TrackArtist), Some("测试艺人"));
        assert_eq!(tag.get_string(ItemKey::AlbumTitle), Some("测试专辑"));
        // WAV 的 RiffInfo 不支持歌词项（insert 会被跳过），其余格式（MP3/FLAC/M4A）支持
        let _ = meta.lyric.clone();
    }

    #[test]
    fn download_tags_skipped_when_meta_empty() {
        let dir = std::env::temp_dir().join("lanmusic_tag_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tag_empty.wav");
        std::fs::write(&path, b"RIFFnotreally").unwrap();
        let meta = DownloadMeta {
            title: None,
            artist: None,
            album: None,
            year: None,
            cover_token: None,
            lyric: None,
            external_lrc: None,
        };
        // 全空 meta：直接返回 Ok，不碰文件（文件内容无效也不会报错）
        write_download_tags_inner(&path, &meta).expect("空 meta 应直接跳过");
    }

    #[test]
    fn krc_converts_to_word_lrc() {
        let krc = "[ti:晴天]\n[offset:0]\n[0,2250]<0,160,0>晴<160,160,0>天<320,160,0> <480,160,0>-\n[2250,2250]<0,450,0>词<450,450,0>：<900,450,0>周\n";
        let out = krc_to_lyric(krc).expect("应转换成功");
        let lyric = out.lyric.expect("应产出主歌词");
        // 元数据原样保留
        assert!(lyric.contains("[ti:晴天]"));
        assert!(lyric.contains("[offset:0]"));
        // 内容行：词后跟绝对起点标签；行尾空文本结束标签
        assert!(lyric.contains("[0:00.000]晴[0:00.160]天[0:00.320] [0:00.480]-[0:02.250]"));
        assert!(lyric.contains("[0:02.250]词[0:02.700]：[0:03.150]周[0:04.500]"));
        // 无 language 标签 → 无翻译 / 罗马音
        assert!(out.trans.is_none() && out.roma.is_none());
    }

    #[test]
    fn krc_metadata_with_comma_stays_metadata() {
        let krc = "[al:叶惠美,精选]\n[0,1000]<0,500,0>歌\n";
        let out = krc_to_lyric(krc).expect("应转换成功");
        let lyric = out.lyric.expect("应产出");
        assert!(lyric.contains("[al:叶惠美,精选]"));
        assert!(lyric.contains("[0:00.000]歌[0:01.000]"));
    }

    #[test]
    fn krc_language_tag_yields_trans_and_roma() {
        // language 标签：type 1 逐行翻译（第 i 行 ↔ 第 i 条内容行）、type 0 逐字罗马音
        let lang = r#"{"content":[
            {"type":1,"lyricContent":[["hello world"],["二行译文"]]},
            {"type":0,"lyricContent":[["ni ","hao "],["shi ","jie "]]}
        ]}"#;
        let krc = format!(
            "[ti:t]\n[language:{}]\n[0,1000]<0,500,0>你<500,500,0>好\n[1000,1000]<0,1000,0>世界\n",
            base64::engine::general_purpose::STANDARD.encode(lang)
        );
        let out = krc_to_lyric(&krc).expect("应转换成功");
        let trans = out.trans.expect("应有翻译");
        assert!(trans.contains("[0:00.000]hello world"));
        assert!(trans.contains("[0:01.000]二行译文"));
        let roma = out.roma.expect("应有罗马音");
        // 罗马音词用原文词起点：你@0 好@500 / 世界@1000，行尾结束标签
        assert!(roma.contains("[0:00.000]ni [0:00.500]hao [0:01.000]"));
        // 原文该行只有 1 个词（世界），罗马音多余的词丢弃（同 LDDC 口径）
        assert!(roma.contains("[0:01.000]shi [0:02.000]"));
    }

    #[test]
    fn krc_language_roma_skips_empty_lines_like_lddc() {
        // 空内容行不占用罗马音下标（offset 口径同 LDDC）；翻译仍按原下标对齐
        let lang = r#"{"content":[
            {"type":1,"lyricContent":[["t1"],["t2"],["t3"]]},
            {"type":0,"lyricContent":[["r1"],["r3"]]}
        ]}"#;
        let krc = format!(
            "[language:{}]\n[0,1000]<0,1000,0>一\n[1000,1000]\n[2000,1000]<0,1000,0>三\n",
            base64::engine::general_purpose::STANDARD.encode(lang)
        );
        let out = krc_to_lyric(&krc).expect("应转换成功");
        let roma = out.roma.expect("应有罗马音");
        assert!(roma.contains("[0:00.000]r1["));
        assert!(roma.contains("[0:02.000]r3["));
        let trans = out.trans.expect("应有翻译");
        assert!(trans.contains("[0:00.000]t1"));
        // 空行不显示：挂在它上面的翻译随之跳过
        assert!(trans.contains("[0:02.000]t3"));
        assert!(!trans.contains("t2"));
    }

    #[test]
    fn krc_bom_and_plain_content_line_handled() {
        // BOM 开头的文件 + 无词标签的纯文本内容行：BOM 剥除、纯文本行按行级输出
        let krc = "\u{feff}[ti:t]\n[0,1000]纯文本行\n[1000,1000]<0,500,0>词\n";
        let out = krc_to_lyric(krc).expect("应转换成功");
        let lyric = out.lyric.expect("应产出");
        assert!(lyric.contains("[ti:t]"));
        assert!(lyric.contains("[0:00.000]纯文本行\n"));
        assert!(lyric.contains("[0:01.000]词[0:02.000]"));
    }

    #[test]
    fn kw_fixture_parses() {
        // 依据 2026-12 实测响应裁剪的关键字段形态（单引号伪 JSON + DURATION 为字符串秒）
        let raw = r"{'HIT':'3575','PN':'0','RN':'1','SHOW':'1','TOTAL':'3575','abslist':[{'AARTIST':'Jay&nbsp;Chou','ALBUM':'叶惠美','ALBUMID':'1293','ARTIST':'周杰伦','COPYRIGHT':'0','DURATION':'269','MUSICRID':'MUSIC_228908','NAME':'晴天','web_albumpic_short':'90/33/25.jpg'}]}";
        let v: serde_json::Value =
            serde_json::from_str(&relax_single_quotes(raw)).expect("伪 JSON 转换后应可解析");
        let list = v.get("abslist").and_then(|x| x.as_array()).unwrap();
        let item = &list[0];
        let rid = get_str(item, "MUSICRID").unwrap();
        assert_eq!(rid.strip_prefix("MUSIC_").unwrap(), "228908");
        assert_eq!(get_str(item, "NAME").unwrap(), "晴天");
        assert_eq!(
            unescape_entities(&get_str(item, "AARTIST").unwrap()),
            "Jay Chou"
        );
        assert_eq!(
            get_str(item, "DURATION").and_then(|s| s.parse::<i64>().ok()),
            Some(269)
        );
    }

    #[test]
    fn kg_fixture_parses() {
        // 依据 2026-12 实测响应：FileHash/Image({size} 占位)/Duration 秒
        let raw = r#"{"status":1,"error_code":0,"data":{"total":480,"lists":[{"FileHash":"48C685F679FFC7CF08B8A8341CA9DB44","SongName":"晴天","SingerName":"蓝心羽","AlbumID":"79360569","AlbumName":"网瘾少女叽","Duration":176,"Image":"http://imge.kugou.com/stdmusic/{size}/20231016/a.jpg"}]}}"#;
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let item = &v.pointer("/data/lists").unwrap()[0];
        let hash = get_str(item, "FileHash").unwrap().to_ascii_lowercase();
        assert_eq!(hash, "48c685f679ffc7cf08b8a8341ca9db44");
        assert_eq!(
            get_str(item, "Image").unwrap().replace("{size}", "1000"),
            "http://imge.kugou.com/stdmusic/1000/20231016/a.jpg"
        );
        assert_eq!(item["Duration"].as_i64(), Some(176));
    }

    #[test]
    fn tx_fixture_parses() {
        // 依据 2026-12 实测响应（旧版 client_search_cp 格式）
        let raw = r#"{"code":0,"data":{"song":{"curnum":3,"curpage":1,"list":[{"songmid":"0039MnYb0qxYhV","songname":"晴天","interval":269,"albummid":"000MkMni19ClKG","albumname":"叶惠美","media_mid":"003Qui1q2u1Zho","singer":[{"id":4558,"mid":"0025NhlN2yWrP4","name":"周杰伦"}]}]}}}"#;
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let item = &v.pointer("/data/song/list").unwrap()[0];
        assert_eq!(get_str(item, "songmid").unwrap(), "0039MnYb0qxYhV");
        assert_eq!(item["singer"][0]["name"], "周杰伦");
        assert_eq!(item["interval"].as_i64(), Some(269));
    }

    #[test]
    fn wy_fixture_parses() {
        // 依据 2026-12 实测响应（/api/search/get/web：duration 毫秒，album 无 picUrl）
        let raw = r#"{"result":{"songs":[{"id":186016,"name":"晴天","duration":269332,"artists":[{"id":6452,"name":"周杰伦"}],"album":{"id":18918,"name":"叶惠美","picUrl":null}}],"songCount":100}}"#;
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let item = &v.pointer("/result/songs").unwrap()[0];
        assert_eq!(item["id"].as_i64(), Some(186016));
        assert_eq!(item["duration"].as_i64(), Some(269332));
    }

    #[test]
    fn validate_proxy_url_blocks_local_and_private_targets() {
        for bad in [
            "http://127.0.0.1:8080/x",
            "http://localhost/x",
            "http://route.localhost/x",
            "http://10.0.0.5/x",
            "http://192.168.1.2/x",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.1.2/x",
            "http://[::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://foo.local/x",
            "http://0.0.0.0/x",
        ] {
            assert!(validate_proxy_url(bad).is_err(), "{bad} 应被拦截");
        }
        assert!(validate_proxy_url("https://example.com/a.mp3").is_ok());
        assert!(validate_proxy_url("http://111.222.3.4/a.mp3").is_ok());
        assert!(validate_proxy_url("ftp://example.com/a.mp3").is_err());
        assert!(validate_proxy_url("not a url").is_err());
    }

    #[test]
    fn sanitize_file_name_strips_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "etcpasswd");
        assert_eq!(sanitize_file_name("a/b\\c:d"), "abcd");
        assert_eq!(sanitize_file_name("..hidden.."), "hidden");
        assert_eq!(sanitize_file_name("  "), "download");
        assert_eq!(sanitize_file_name(""), "download");
        assert_eq!(
            sanitize_file_name("周杰伦 - 晴天.flac"),
            "周杰伦 - 晴天.flac"
        );
    }

    #[test]
    fn sanitize_file_name_defuses_windows_reserved() {
        // 保留设备名加前缀（含带扩展名变体），普通词不受影响
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("con.mp3"), "_con.mp3");
        assert_eq!(sanitize_file_name("LPT9"), "_LPT9");
        assert_eq!(sanitize_file_name("Com1"), "_Com1");
        assert_eq!(sanitize_file_name("concert"), "concert");
        assert_eq!(sanitize_file_name("NUL "), "_NUL");
    }

    #[test]
    fn proxy_target_ttl_sweeps_expired_entries() {
        let token =
            register_proxy_target("https://example.com/ttl.mp3".to_string(), vec![], None).unwrap();
        assert!(proxy_target(&token).is_some());
        // 人为把条目置为过期：下一次查询应触发惰性清理并返回 None
        {
            let mut map = registry().lock().unwrap();
            let arc = map.get_mut(&token).unwrap();
            if let Some(t) = Arc::get_mut(arc) {
                t.created_at = Instant::now() - PROXY_TARGET_TTL - Duration::from_secs(1);
            }
        }
        assert!(proxy_target(&token).is_none());
        // 已清除的条目不会复活
        assert!(proxy_target(&token).is_none());
    }

    #[test]
    fn proxy_token_format_is_validated() {
        // scheme::parse_remote_token 校验 24 位十六进制；这里确保生成格式一致
        let token = register_proxy_target(
            "https://example.com/a.mp3".to_string(),
            vec![("Referer".to_string(), "https://example.com/".to_string())],
            None,
        )
        .unwrap();
        assert_eq!(token.len(), 24);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(proxy_target(&token).is_some());
        assert!(proxy_target("非token").is_none());
        release_proxy_target(&token);
        assert!(proxy_target(&token).is_none());
        // 非 http(s) 地址拒绝登记
        assert!(register_proxy_target("file:///etc/passwd".to_string(), vec![], None).is_err());
        // 缓存键长度约束
        assert!(register_proxy_target(
            "https://a.com/x.mp3".to_string(),
            vec![],
            Some(String::new())
        )
        .is_err());
        assert!(register_proxy_target(
            "https://a.com/x.mp3".to_string(),
            vec![],
            Some("k".repeat(513))
        )
        .is_err());
        assert!(register_proxy_target(
            "https://a.com/x.mp3".to_string(),
            vec![],
            Some("kw|123|320k".to_string())
        )
        .is_ok());
    }

    fn scripts_test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE source_scripts (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                author TEXT,
                version TEXT,
                homepage TEXT,
                update_url TEXT,
                script TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn
    }

    fn make_script(name: &str, version: &str, body: &str) -> String {
        format!("/**\n * @name {name}\n * @version {version}\n */\n{body}")
    }

    fn enabled_ids(conn: &Connection) -> Vec<i64> {
        list_scripts(conn)
            .into_iter()
            .filter(|s| s.enabled)
            .map(|s| s.id)
            .collect()
    }

    #[test]
    fn script_import_and_toggle_keep_single_active() {
        let conn = scripts_test_conn();
        let a = import_script_text(&conn, &make_script("源A", "1.0", "const a = 1"), None).unwrap();
        assert_eq!(enabled_ids(&conn), vec![a.id]);
        let b = import_script_text(&conn, &make_script("源B", "1.0", "const b = 1"), None).unwrap();
        // 新导入激活自己并停用旧的
        assert_eq!(enabled_ids(&conn), vec![b.id]);
        // 勾选 A → 切到 A，B 自动停用
        set_script_enabled(&conn, a.id, true).unwrap();
        assert_eq!(enabled_ids(&conn), vec![a.id]);
        // 取消勾选 A → 允许全部停用
        set_script_enabled(&conn, a.id, false).unwrap();
        assert!(enabled_ids(&conn).is_empty());
        // 重复导入同原文（即使已被停用）→ 返回原条目、不新增行，并重新激活
        let a2 =
            import_script_text(&conn, &make_script("源A", "1.0", "const a = 1"), None).unwrap();
        assert_eq!(a2.id, a.id);
        assert_eq!(list_scripts(&conn).len(), 2);
        assert_eq!(enabled_ids(&conn), vec![a.id]);
        assert!(set_script_enabled(&conn, 99999, true).is_err());
        // 不存在的 id 启用失败不应误伤当前启用项
        assert_eq!(enabled_ids(&conn), vec![a.id]);
    }

    #[test]
    fn script_update_url_overwrites_in_place() {
        let conn = scripts_test_conn();
        let url = "https://example.com/source.js";
        let first = import_script_text(
            &conn,
            &make_script("测试源", "1.0", "const v = 1"),
            Some(url),
        )
        .unwrap();
        assert_eq!(enabled_ids(&conn), vec![first.id]);
        // 同来源链接的新版本：原地覆盖（id 不变、不新增行）
        let v2 = make_script("测试源", "2.0", "const v = 2");
        let updated = import_script_text(&conn, &v2, Some(url)).unwrap();
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.version.as_deref(), Some("2.0"));
        assert_eq!(
            get_script_text(&conn, first.id).as_deref(),
            Some(v2.as_str())
        );
        assert_eq!(list_scripts(&conn).len(), 1);
        assert!(updated.enabled);
        // 未启用的脚本更新后保持未启用（不悄悄切换当前生效源）
        set_script_enabled(&conn, first.id, false).unwrap();
        let updated3 = import_script_text(
            &conn,
            &make_script("测试源", "3.0", "const v = 3"),
            Some(url),
        )
        .unwrap();
        assert_eq!(updated3.id, first.id);
        assert!(!updated3.enabled);
        assert_eq!(list_scripts(&conn).len(), 1);
        // 不同来源链接、不同原文 → 新条目（单活切到新条目）
        let other = import_script_text(
            &conn,
            &make_script("另一个源", "1.0", "const x = 1"),
            Some("https://example.com/other.js"),
        )
        .unwrap();
        assert_ne!(other.id, first.id);
        assert_eq!(enabled_ids(&conn), vec![other.id]);
        assert_eq!(list_scripts(&conn).len(), 2);
    }

    #[test]
    fn qrc_lines_convert_to_word_and_line_lrc() {
        use crate::qrc::{QrcLine, QrcWord};
        let lines = vec![
            QrcLine {
                start_time: 1000,
                end_time: 2000,
                text: "你好".into(),
                words: vec![
                    QrcWord {
                        word: "你".into(),
                        start_time: 1000,
                        end_time: 1400,
                    },
                    QrcWord {
                        word: "好".into(),
                        start_time: 1400,
                        end_time: 2000,
                    },
                ],
            },
            // 间奏占位：逐字输出跳过，行级输出也不产生空行
            QrcLine {
                start_time: 2000,
                end_time: 2500,
                text: "".into(),
                words: vec![],
            },
            // 无词标签的普通行：按行级文本输出
            QrcLine {
                start_time: 2500,
                end_time: 3000,
                text: "plain".into(),
                words: vec![],
            },
        ];
        assert_eq!(
            qrc_to_word_lrc(&lines).unwrap(),
            "[0:01.000]你[0:01.400]好[0:02.000]\n[0:02.500]plain\n"
        );
        assert_eq!(
            qrc_to_line_lrc(&lines).unwrap(),
            "[0:01.000]你好\n[0:02.500]plain\n"
        );
    }

    fn fresh_download_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lanmusic-dl-{tag}-{}-{}",
            std::process::id(),
            now_millis()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct BrokenAfterFirstChunk {
        data: Vec<u8>,
        pos: usize,
        fail_after: usize,
    }

    impl std::io::Read for BrokenAfterFirstChunk {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.fail_after {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "simulated drop",
                ));
            }
            let n = (self.data.len() - self.pos)
                .min(buf.len())
                .min(self.fail_after - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn download_never_overwrites_and_uses_magic_extension() {
        let dir = fresh_download_dir("no-clobber");
        let existing = dir.join("周杰伦 - 晴天.mp3");
        std::fs::write(&existing, b"ORIGINAL-USER-FILE").unwrap();
        // 内容实际为 MP3（ID3 头），即使传入 .flac 文件名也应纠正为 .mp3
        let mut payload = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        payload.extend_from_slice(&vec![0xAA; 100_000]);
        let out1 = write_verified_download(
            &mut &payload[..],
            Some(payload.len() as u64),
            "audio/mpeg",
            dir.to_str().unwrap(),
            "周杰伦 - 晴天.flac",
            |_| {},
        )
        .unwrap();
        assert!(out1.ends_with("周杰伦 - 晴天 (1).mp3"));
        assert_eq!(std::fs::read(&existing).unwrap(), b"ORIGINAL-USER-FILE");

        // 再来一次同名下载：继续生成 (2)，不覆盖 (1) 与原始文件
        let out2 = write_verified_download(
            &mut &payload[..],
            Some(payload.len() as u64),
            "application/octet-stream",
            dir.to_str().unwrap(),
            "周杰伦 - 晴天.flac",
            |_| {},
        )
        .unwrap();
        assert!(out2.ends_with("周杰伦 - 晴天 (2).mp3"));
        assert_eq!(std::fs::read(&existing).unwrap(), b"ORIGINAL-USER-FILE");
        assert_eq!(std::fs::read(&out1).unwrap().len(), payload.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_rejects_html_empty_and_cleans_partial_on_error() {
        let dir = fresh_download_dir("cleanup");
        let dir_str = dir.to_str().unwrap();
        // 1. HTTP 200 但 Content-Type 是 HTML → 拒绝且目录无文件
        let html = b"<html>vip expired</html>";
        assert!(write_verified_download(
            &mut &html[..],
            Some(html.len() as u64),
            "text/html; charset=utf-8",
            dir_str,
            "a.mp3",
            |_| {}
        )
        .is_err());
        // 2. octet-stream 但内容不是音频魔数 → 拒绝且目录无文件
        let garbage = b"<html>not audio</html>".to_vec();
        assert!(write_verified_download(
            &mut &garbage[..],
            None,
            "application/octet-stream",
            dir_str,
            "a.mp3",
            |_| {}
        )
        .is_err());
        // 3. 空内容 → 拒绝
        assert!(write_verified_download(
            &mut &[][..],
            Some(0),
            "audio/mpeg",
            dir_str,
            "a.mp3",
            |_| {}
        )
        .is_err());
        // 4. 流中途断开且长度不符 → 失败，临时文件和半成品全部清理
        let mut payload = b"ID3\x04".to_vec();
        payload.extend(vec![0x55u8; 200_000]);
        let mut broken = BrokenAfterFirstChunk {
            data: payload,
            pos: 0,
            fail_after: 100_000,
        };
        assert!(write_verified_download(
            &mut broken,
            Some(200_004),
            "audio/mpeg",
            dir_str,
            "b.mp3",
            |_| {}
        )
        .is_err());

        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "目录不应残留任何文件或 .part"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filename_utf8_truncation_and_sanitize_keep_extension() {
        let long_cn = format!("{}.flac", "歌".repeat(120));
        let s = sanitize_file_name(&long_cn);
        assert!(s.len() <= 200);
        assert!(s.ends_with(".flac"));
        assert_eq!(sanitize_file_name("a*b?c<>|d.mp3"), "abcd.mp3");
        assert_eq!(sniff_audio_ext(&[0xFF, 0xF1, 0x50, 0x80]), Some("aac"));
        assert_eq!(sniff_audio_ext(&[0xFF, 0xFB, 0x90, 0x00]), Some("mp3"));
    }

    #[test]
    fn url_log_redaction_and_platform_cap() {
        let red = redact_url_for_log(
            "https://user:pass@example.com/api/geturl?token=SECRET123&id=42#frag",
        );
        assert!(red.contains("https://example.com/api/geturl"));
        assert!(red.contains("token") && red.contains("id"));
        assert!(!red.contains("SECRET123") && !red.contains("pass") && !red.contains("frag"));

        let mut platforms = vec!["kw".to_string(); 500];
        platforms.extend((0..500).map(|i| format!("invalid{i}")));
        let outcome = search_all("", &platforms, 20);
        // 空关键词下合法平台立即失败，kw 只搜一次（仅 1 条 kw 错误，不 spawn 500 线程）
        assert_eq!(
            outcome.errors.iter().filter(|e| e.platform == "kw").count(),
            1
        );
    }
}
