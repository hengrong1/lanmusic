use lofty::config::ParseOptions;
use lofty::picture::PictureType;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue, Tag};
use std::io::Cursor;
use std::path::Path;

use crate::error::{codes, err, err1};

#[derive(Debug, Default)]
pub struct TrackMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub year: Option<i64>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub duration: Option<f64>,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub channels: Option<i64>,
    pub bit_depth: Option<i64>,
    pub has_lyrics: bool,
    /// 歌词正文（内嵌 USLT），用于歌词展示
    pub lyrics: Option<String>,
    pub cover: Option<Vec<u8>>,
    /// ReplayGain 轨道增益（dB，如 -6.12）；标签缺失为 None
    pub rg_track_gain: Option<f64>,
    /// ReplayGain 轨道峰值（线性 0..1+，如 0.987654）；标签缺失为 None
    pub rg_track_peak: Option<f64>,
}

/// 解析 "3/12" 这类带总轨数的字段
fn parse_num(s: &str) -> Option<i64> {
    s.split('/').next()?.trim().parse::<i64>().ok()
}

fn clean(s: Option<&str>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// 按魔数嗅探图片 MIME（标签写入/嵌入封面用）
pub fn sniff_image_mime(bytes: &[u8]) -> Option<lofty::picture::MimeType> {
    use lofty::picture::MimeType;
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(MimeType::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(MimeType::Jpeg)
    } else if bytes.len() > 6 && bytes.starts_with(b"GIF8") {
        Some(MimeType::Gif)
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(MimeType::Unknown("image/webp".into()))
    } else {
        None
    }
}

/// 读取单个音频文件的元数据。解析失败时返回 Err，由调用方降级为文件名。
///
/// `include_cover=false`（扫描路径）时 lofty 跳过封面解析，避免把每首歌几百 KB～几 MB 的
/// 封面字节读进内存——封面改为展示时经 cover:// 协议惰性提取（见 covers.rs）。
pub fn read(path: &Path, include_cover: bool) -> Result<TrackMeta, String> {
    let tagged = Probe::open(path)
        .map_err(|e| e.to_string())?
        .options(ParseOptions::new().read_cover_art(include_cover))
        .guess_file_type()
        .map_err(|e| e.to_string())?
        .read()
        .map_err(|e| e.to_string())?;
    Ok(from_tagged(tagged, include_cover))
}

/// 从内存字节解析（远程源：只拉取文件头部字节用于标签读取）
pub fn read_bytes(data: &[u8], include_cover: bool) -> Result<TrackMeta, String> {
    let cursor = Cursor::new(data);
    let tagged = Probe::new(cursor)
        .options(ParseOptions::new().read_cover_art(include_cover))
        .guess_file_type()
        .map_err(|e| e.to_string())?
        .read()
        .map_err(|e| e.to_string())?;
    Ok(from_tagged(tagged, include_cover))
}

fn from_tagged(tagged: lofty::file::TaggedFile, include_cover: bool) -> TrackMeta {
    let props = tagged.properties();
    let tag: Option<&Tag> = tagged.primary_tag().or_else(|| tagged.first_tag());

    let mut meta = TrackMeta {
        duration: Some(props.duration().as_secs_f64()),
        bitrate: props.audio_bitrate().map(|v| v as i64),
        sample_rate: props.sample_rate().map(|v| v as i64),
        channels: props.channels().map(|v| v as i64),
        bit_depth: props.bit_depth().map(|v| v as i64),
        ..Default::default()
    };

    if let Some(tag) = tag {
        meta.title = clean(tag.title().as_deref());
        meta.artist = clean(tag.artist().as_deref());
        meta.album = clean(tag.album().as_deref());
        meta.album_artist = clean(tag.get_string(ItemKey::AlbumArtist));
        meta.genre = clean(tag.genre().as_deref());
        meta.year = tag.get_string(ItemKey::Year).and_then(parse_num);
        meta.track_no = tag.get_string(ItemKey::TrackNumber).and_then(parse_num);
        meta.disc_no = tag.get_string(ItemKey::DiscNumber).and_then(parse_num);
        // 注意：ID3v2 USLT（MP3 常见）映射到 UnsyncLyrics；Vorbis/M4A 才是 Lyrics，两者都要读
        let lyric_text = tag
            .get_string(ItemKey::Lyrics)
            .or_else(|| tag.get_string(ItemKey::UnsyncLyrics))
            .map(str::to_string);
        if let Some(text) = lyric_text {
            meta.has_lyrics = !text.trim().is_empty();
            if meta.has_lyrics {
                meta.lyrics = Some(text);
            }
        }
        let (rg_gain, rg_peak) = parse_replaygain(tag);
        meta.rg_track_gain = rg_gain;
        meta.rg_track_peak = rg_peak;
        if include_cover {
            meta.cover = pick_cover(tag);
        }
    }
    meta
}

/// 读取 ReplayGain 轨道增益/峰值。lofty 0.25 把这两项统一落为字符串
/// （增益形如 "-6.12 dB"，峰值为线性小数如 "0.987654"），因此提取其中的数字再解析。
fn parse_replaygain(tag: &Tag) -> (Option<f64>, Option<f64>) {
    let mut gain = None;
    let mut peak = None;
    for item in tag.items() {
        match item.key() {
            ItemKey::ReplayGainTrackGain => gain = rg_value(item.value()),
            ItemKey::ReplayGainTrackPeak => peak = rg_value(item.value()),
            _ => {}
        }
    }
    (gain, peak)
}

/// 从 ReplayGain 文本（如 "-6.12 dB" / "0.987654"）提取数值部分
fn rg_value(v: &ItemValue) -> Option<f64> {
    let s = match v {
        ItemValue::Text(s) | ItemValue::Locator(s) => s,
        ItemValue::Binary(_) => return None,
    };
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<f64>().ok()
}

fn pick_cover(tag: &Tag) -> Option<Vec<u8>> {
    let pics = tag.pictures();
    let pic = pics
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pics.first())?;
    let data = pic.data();
    if data.is_empty() {
        None
    } else {
        Some(data.to_vec())
    }
}

/// 在已有音频文件上就地修改标签（保留其余标签字段；无标签时新建主标签）
fn edit_tag(
    path: &Path,
    edit: impl FnOnce(&mut Tag) -> Result<(), String>,
) -> Result<(), String> {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::{BoundTaggedFile, TaggedFileExt};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| err1(codes::TAG_OPEN_FAILED, "error", e))?;
    let mut bound = BoundTaggedFile::read_from(file, ParseOptions::new())
        .map_err(|e| err1(codes::TAG_PARSE_FAILED, "error", e))?;
    if bound.primary_tag_mut().is_none() && bound.first_tag_mut().is_none() {
        bound.insert_tag(Tag::new(bound.file_type().primary_tag_type()));
    }
    let tag = match bound.primary_tag_mut() {
        Some(t) => t,
        None => bound
            .first_tag_mut()
            .ok_or_else(|| err(codes::TAG_UNSUPPORTED))?,
    };
    edit(tag)?;
    bound
        .save(WriteOptions::default())
        .map_err(|e| err1(codes::TAG_WRITE_FAILED, "error", e))
}

/// 把封面图写入音频文件标签（替换原正面封面，保留其它标签）
pub fn write_cover(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use lofty::picture::{Picture, PictureType};
    let mime = sniff_image_mime(bytes).ok_or_else(|| err(codes::TAG_INVALID_IMAGE))?;
    edit_tag(path, |tag| {
        tag.remove_picture_type(PictureType::CoverFront);
        let pic = Picture::unchecked(bytes.to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(mime)
            .build();
        tag.push_picture(pic);
        Ok(())
    })
}

/// 把歌词文本写入音频文件标签（替换原内嵌歌词；ID3v2 用 USLT，其余格式用 LYRICS）
pub fn write_lyrics(path: &Path, lyric: &str) -> Result<(), String> {
    use lofty::tag::{ItemKey, ItemValue, TagItem, TagType};
    if lyric.trim().is_empty() {
        return Err(err(codes::TAG_EMPTY_LYRIC));
    }
    edit_tag(path, |tag| {
        tag.remove_key(ItemKey::Lyrics);
        tag.remove_key(ItemKey::UnsyncLyrics);
        let key = if tag.tag_type() == TagType::Id3v2 {
            ItemKey::UnsyncLyrics
        } else {
            ItemKey::Lyrics
        };
        if !tag.insert(TagItem::new(key, ItemValue::Text(lyric.to_string()))) {
            return Err(err(codes::TAG_UNSUPPORTED_LYRIC));
        }
        Ok(())
    })
}

/// 读取（可能是部分的）远程文件头部字节的推荐大小：足以覆盖绝大多数 ID3v2/FLAC 元数据块
pub const HEAD_FETCH_SIZE: u64 = 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小 MP3：MPEG-1 Layer III / 128kbps / 44.1kHz 三帧（每帧 417 字节），供 lofty 读写标签
    fn minimal_mp3() -> Vec<u8> {
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x64];
        frame.resize(417, 0);
        let mut out = Vec::with_capacity(417 * 3);
        for _ in 0..3 {
            out.extend_from_slice(&frame);
        }
        out
    }

    #[test]
    fn writes_and_replaces_embedded_cover_and_lyrics() {
        let dir = std::env::temp_dir().join(format!(
            "lanmusic-meta-write-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("track.mp3");
        std::fs::write(&path, minimal_mp3()).unwrap();

        let png1 = b"\x89PNG\r\n\x1a\ncover-one".to_vec();
        let png2 = b"\x89PNG\r\n\x1a\ncover-two".to_vec();
        write_cover(&path, &png1).unwrap();
        write_lyrics(&path, "[00:01.00]first").unwrap();
        let m1 = read(&path, true).unwrap();
        assert_eq!(m1.lyrics.as_deref(), Some("[00:01.00]first"));
        assert_eq!(m1.cover.as_deref(), Some(png1.as_slice()));

        // 再写一次：替换旧封面/旧歌词而不是追加
        write_cover(&path, &png2).unwrap();
        write_lyrics(&path, "[00:02.00]second").unwrap();
        let m2 = read(&path, true).unwrap();
        assert_eq!(m2.lyrics.as_deref(), Some("[00:02.00]second"));
        assert_eq!(m2.cover.as_deref(), Some(png2.as_slice()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_cover_rejects_non_image() {
        let dir = std::env::temp_dir().join(format!(
            "lanmusic-meta-badimg-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("track.mp3");
        std::fs::write(&path, minimal_mp3()).unwrap();
        let err = write_cover(&path, b"not an image").unwrap_err();
        assert!(err.starts_with("LMERR:"), "用户可见错误应走错误码信封: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
