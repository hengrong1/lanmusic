//! 用户可见错误的结构化编码（错误码契约）。
//!
//! 前端 i18n 翻不了 Rust 侧的文案，所以用户可见的错误统一在这里编码成
//! `LMERR:{json}` 信封（code + 插值参数），由前端 `src/i18n/error.ts` 的
//! `errorText()` 解码后按当前语言翻译。
//!
//! 约定：
//! - **code 是前后端契约**，改名等于破坏翻译，必须同步改两份语言包的 `error.*`；
//!   前端校验脚本（`.workbuddy/tmp/check-error-codes.cjs`）会反查两侧是否对齐；
//! - 第三方 / OS 错误（本就多为英文）**不编码**，保持 `e.to_string()` 原样透传；
//! - 语言包未命中某个 code 时前端回退显示 code 本身，不会露出中文。

/// 错误码集中定义：命名 `域.原因`，前端语言包按 `.` 分层挂在 `error.*` 下。
pub mod codes {
    // ---- 来源 ----
    /// 该来源正在扫描中（重复触发扫描）
    pub const SOURCE_SCANNING: &str = "source.scanning";
    /// 该来源正在扫描中，请稍后再移除
    pub const SOURCE_SCANNING_BUSY: &str = "source.scanningBusy";
    /// 来源不存在
    pub const SOURCE_NOT_FOUND: &str = "source.notFound";
    /// 目录不存在（添加本地来源）
    pub const SOURCE_DIR_MISSING: &str = "source.dirMissing";
    /// 该文件夹已在音乐库中
    pub const SOURCE_DUPLICATE: &str = "source.duplicate";
    /// 该地址已添加过（WebDAV）
    pub const SOURCE_DUPLICATE_URL: &str = "source.duplicateUrl";
    /// 未知来源类型：{kind}
    pub const SOURCE_KIND_UNKNOWN: &str = "source.kindUnknown";
    /// WebDAV 地址缺失（来源记录里没有 base_url）
    pub const SOURCE_URL_MISSING: &str = "source.urlMissing";

    // ---- 曲目 / 文件 ----
    /// 曲目不存在
    pub const TRACK_NOT_FOUND: &str = "track.notFound";
    /// 仅本地曲目支持此操作（WebDAV 曲目无法在文件管理器中显示）
    pub const TRACK_NOT_LOCAL: &str = "track.notLocal";
    /// 文件不存在
    pub const FILE_MISSING: &str = "file.missing";

    // ---- 歌单 ----
    /// 歌单名不能为空
    pub const PLAYLIST_NAME_EMPTY: &str = "playlist.nameEmpty";

    // ---- WebDAV / 网络 ----
    /// WebDAV 地址无效：{error}
    pub const WEBDAV_INVALID_URL: &str = "webdav.invalidUrl";
    /// PROPFIND 失败：{error}
    pub const WEBDAV_PROPFIND_FAILED: &str = "webdav.propfindFailed";
    /// PROPFIND 返回 {status}
    pub const WEBDAV_PROPFIND_STATUS: &str = "webdav.propfindStatus";
    /// 下载失败：{error}
    pub const DOWNLOAD_FAILED: &str = "download.failed";
    /// 下载返回 {status}
    pub const DOWNLOAD_STATUS: &str = "download.status";
    /// 下载歌词失败：{error}
    pub const LYRICS_DOWNLOAD_FAILED: &str = "lyrics.downloadFailed";
    /// 下载歌词返回 {status}
    pub const LYRICS_DOWNLOAD_STATUS: &str = "lyrics.downloadStatus";

    // ---- 艺人 ----
    /// 自定义合并的源与目标是同一位艺人
    pub const ARTIST_MERGE_SAME: &str = "artist.mergeSame";
    /// 艺人不存在（自定义合并时选中的艺人已被删除等）
    pub const ARTIST_NOT_FOUND: &str = "artist.notFound";
    /// 合并记录不存在（取消合并时该旧名已不是别名）
    pub const ARTIST_ALIAS_NOT_FOUND: &str = "artist.aliasNotFound";

    // ---- 系统钥匙串 ----
    /// 系统钥匙串不可用：{error}
    pub const KEYRING_UNAVAILABLE: &str = "keyring.unavailable";
    /// 凭证写入钥匙串失败：{error}
    pub const KEYRING_WRITE_FAILED: &str = "keyring.writeFailed";

    // ---- 电源 ----
    /// SetThreadExecutionState 调用失败（阻止休眠；仅 Windows 实现使用，其它平台需门控）
    #[cfg(windows)]
    pub const PREVENT_SLEEP_FAILED: &str = "power.preventSleepFailed";

    // ---- 自定义背景 ----
    /// 不支持的背景图片格式（仅 png/jpg/jpeg/webp/bmp/gif）
    pub const BG_FORMAT: &str = "bg.format";
    /// 背景图片保存失败：{error}
    pub const BG_SAVE_FAILED: &str = "bg.saveFailed";
    /// 背景图片分辨率过低（宽或高小于 MIN_BG_DIMENSION）
    pub const BG_TOO_SMALL: &str = "bg.tooSmall";

    // ---- 转码（macOS Ogg → WAV，见 transcode.rs；transcode.rs 仅 macOS 编译，
    //      这些码在 Windows 下是死代码，需随平台门控）----
    /// 无法定位缓存目录
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_CACHE_DIR: &str = "transcode.cacheDirMissing";
    /// 音频探测失败：{error}
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_PROBE_FAILED: &str = "transcode.probeFailed";
    /// 文件中没有音频轨
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_NO_AUDIO_TRACK: &str = "transcode.noAudioTrack";
    /// 解码器初始化失败：{error}
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_DECODER_INIT: &str = "transcode.decoderInitFailed";
    /// 读取音频帧失败：{error}
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_READ_FRAME: &str = "transcode.readFrameFailed";
    /// 解码失败：{error}
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_DECODE_FAILED: &str = "transcode.decodeFailed";
    /// 文件中没有可解码的音频数据
    #[cfg(target_os = "macos")]
    pub const TRANSCODE_NO_DECODABLE: &str = "transcode.noDecodableAudio";

    // ---- 本地音频文件标签写入 ----
    /// 仅本地音频文件支持写入标签
    pub const TAG_NOT_LOCAL: &str = "tag.notLocal";
    /// 本地来源目录不存在
    pub const TAG_LOCAL_DIR_MISSING: &str = "tag.localDirMissing";
    /// 音频文件不存在或已被移动
    pub const TAG_FILE_MISSING: &str = "tag.fileMissing";
    /// 专辑不存在（写封面时校验）
    pub const TAG_ALBUM_NOT_FOUND: &str = "tag.albumNotFound";
    /// 缺少当前曲目信息，无法写入文件
    pub const TAG_MISSING_TRACK: &str = "tag.missingTrack";
    /// 曲目不属于当前专辑，无法写入封面
    pub const TAG_TRACK_ALBUM_MISMATCH: &str = "tag.trackAlbumMismatch";
    /// 下载内容不是有效图片
    pub const TAG_INVALID_IMAGE: &str = "tag.invalidImage";
    /// 歌词内容为空
    pub const TAG_EMPTY_LYRIC: &str = "tag.emptyLyric";
    /// 打开音频文件失败：{error}
    pub const TAG_OPEN_FAILED: &str = "tag.openFailed";
    /// 解析音频格式失败：{error}
    pub const TAG_PARSE_FAILED: &str = "tag.parseFailed";
    /// 当前音频格式不支持写入标签
    pub const TAG_UNSUPPORTED: &str = "tag.unsupported";
    /// 当前音频格式不支持写入内嵌歌词
    pub const TAG_UNSUPPORTED_LYRIC: &str = "tag.unsupportedLyric";
    /// 写回文件失败：{error}
    pub const TAG_WRITE_FAILED: &str = "tag.writeFailed";
    /// 更新专辑封面失败：{error}
    pub const TAG_CACHE_UPDATE_FAILED: &str = "tag.cacheUpdateFailed";
}

/// 信封前缀：前端据此识别「可翻译错误」。其余字符串一律原样显示。
pub const PREFIX: &str = "LMERR:";

struct AppErr {
    code: &'static str,
    params: Vec<(&'static str, String)>,
}

impl AppErr {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            params: Vec::new(),
        }
    }

    fn param(mut self, key: &'static str, value: impl std::fmt::Display) -> Self {
        self.params.push((key, value.to_string()));
        self
    }

    fn build(self) -> String {
        if self.params.is_empty() {
            return format!("{}{}", PREFIX, serde_json::json!({ "code": self.code }));
        }
        let mut map = serde_json::Map::new();
        for (k, v) in self.params {
            map.insert(k.to_string(), serde_json::Value::String(v));
        }
        format!(
            "{}{}",
            PREFIX,
            serde_json::json!({ "code": self.code, "params": map })
        )
    }
}

/// 无参数错误：`Err(error::err(codes::SOURCE_SCANNING))`
pub fn err(code: &'static str) -> String {
    AppErr::new(code).build()
}

/// 单参数错误：`Err(error::err1(codes::WEBDAV_INVALID_URL, "error", e))`
pub fn err1(code: &'static str, key: &'static str, value: impl std::fmt::Display) -> String {
    AppErr::new(code).param(key, value).build()
}

/// HTTP 状态码 → 简短的失败原因（用户提示用，避免露出英文原文与长 URL）
pub fn http_status_text(code: u16) -> String {
    match code {
        400 => "请求参数有误（HTTP 400）".to_string(),
        401 | 403 => format!("访问被拒绝（HTTP {code}）"),
        404 => "接口不存在（HTTP 404）".to_string(),
        408 => "请求超时（HTTP 408）".to_string(),
        429 => "请求过于频繁（HTTP 429）".to_string(),
        500..=599 => format!("服务暂时不可用（HTTP {code}）"),
        _ => format!("服务返回异常（HTTP {code}）"),
    }
}

/// 日志用 reqwest 错误摘要：去掉 Display 末尾的 `for url (…)`（调用方另行记录脱敏 URL）
pub fn reqwest_error_for_log(e: &reqwest::Error) -> String {
    let raw = e.to_string();
    match raw.find(" for url (") {
        Some(idx) => raw[..idx].to_string(),
        None => raw,
    }
}

/// 把 reqwest 错误收敛成用户可读的短句（丢掉 `for url (…)` 等长技术细节）。
/// 完整错误由调用方记录到日志，这里只负责界面提示。
pub fn http_error_text(e: &reqwest::Error) -> String {
    if let Some(status) = e.status() {
        return http_status_text(status.as_u16());
    }
    if e.is_timeout() {
        return "请求超时，请稍后重试".to_string();
    }
    if e.is_connect() {
        return "无法连接服务器，请检查网络".to_string();
    }
    if e.is_redirect() {
        return "重定向次数过多".to_string();
    }
    if e.is_decode() {
        return "响应数据解析失败".to_string();
    }
    if e.is_body() {
        return "响应读取失败".to_string();
    }
    "网络请求失败".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_text_is_short_and_actionable() {
        assert_eq!(http_status_text(403), "访问被拒绝（HTTP 403）");
        assert_eq!(http_status_text(404), "接口不存在（HTTP 404）");
        assert_eq!(http_status_text(429), "请求过于频繁（HTTP 429）");
        assert_eq!(http_status_text(500), "服务暂时不可用（HTTP 500）");
        assert_eq!(http_status_text(503), "服务暂时不可用（HTTP 503）");
        assert_eq!(http_status_text(418), "服务返回异常（HTTP 418）");
        assert!(http_status_text(500).len() < 40);
    }

    #[test]
    fn envelope_without_params() {
        assert_eq!(
            err(codes::SOURCE_SCANNING),
            r#"LMERR:{"code":"source.scanning"}"#
        );
    }

    #[test]
    fn envelope_with_param() {
        let s = err1(
            codes::WEBDAV_INVALID_URL,
            "error",
            "relative URL without a base",
        );
        assert!(s.starts_with(PREFIX));
        let parsed: serde_json::Value =
            serde_json::from_str(&s[PREFIX.len()..]).expect("信封必须是合法 JSON");
        assert_eq!(parsed["code"], "webdav.invalidUrl");
        assert_eq!(parsed["params"]["error"], "relative URL without a base");
    }

    #[test]
    fn param_value_with_quotes_and_newlines_is_json_safe() {
        let s = err1(codes::DOWNLOAD_FAILED, "error", "he said \"hi\"\nbye");
        assert!(s.starts_with(PREFIX));
        let parsed: serde_json::Value =
            serde_json::from_str(&s[PREFIX.len()..]).expect("信封必须是合法 JSON");
        assert_eq!(parsed["params"]["error"], "he said \"hi\"\nbye");
    }
}
