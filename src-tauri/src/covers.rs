//! 专辑封面的惰性提取与缓存。
//!
//! 提取优先级：本地缓存 → WebDAV 目录约定文件（cover_url）→ WebDAV 曲目内嵌封面
//! → 本地文件内嵌/同级封面。
//! 确认无封面的专辑写入 `{id}.none` 哨兵，避免重复网络 I/O；但「一个字节都没拿到」
//! 的情况（网络不通/文件暂不可读）不写哨兵，否则一次瞬时故障会让封面永久缺失。

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, Runtime};

use crate::state::AppState;

pub(crate) const COVER_NAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "front.png",
];
/// 封面缓存边长上限。播放页大封面为 340 CSS px，HiDPI 屏（2x/3x）实际需要
/// 680–1020 物理像素——旧值 512 会被放大，显示发糊。1024 覆盖到 3x。
const MAX_DIM: u32 = 1024;

/// WebDAV 内嵌封面的头部字节试探量：先用小探针命中大多数封面，不中再退到上限
const REMOTE_COVER_PROBE: u64 = 512 * 1024;
const REMOTE_COVER_MAX: u64 = 2 * 1024 * 1024;

/// 确保专辑封面已缓存。返回 Some(缓存文件路径) / None（确认无封面或暂不可得）。
pub fn ensure_cover<R: Runtime>(
    app: &AppHandle<R>,
    album_id: i64,
) -> Result<Option<PathBuf>, String> {
    let started = std::time::Instant::now();
    let result = ensure_cover_inner(app, album_id);
    // 诊断：Err 只可能来自提取路径（缓存命中不会 Err）；总耗时含命中（命中耗时极小）
    if result.is_err() {
        crate::diagnostics::COVER_EXTRACT_FAIL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    crate::diagnostics::COVER_TOTAL_MS.fetch_add(
        started.elapsed().as_millis() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    result
}

fn ensure_cover_inner<R: Runtime>(
    app: &AppHandle<R>,
    album_id: i64,
) -> Result<Option<PathBuf>, String> {
    use std::sync::atomic::Ordering;
    let state = app.state::<AppState>();
    let jpg = state.covers_dir.join(format!("{album_id}.jpg"));
    let none = state.covers_dir.join(format!("{album_id}.none"));
    let manual = manual_cover_path(&state.covers_dir, album_id);
    if jpg.is_file() {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(Some(jpg));
    }
    if let Some(p) = manual_cover_hit(&jpg, &manual) {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(Some(p));
    }
    if none.is_file() {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(None);
    }

    // 串行化提取：专辑网格首屏可能同时请求几十个封面，避免并发网络读风暴
    let _guard = state.cover_extract.lock().map_err(|e| e.to_string())?;
    // 双重检查（排队期间可能已被其他请求完成）
    if jpg.is_file() {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(Some(jpg));
    }
    if let Some(p) = manual_cover_hit(&jpg, &manual) {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(Some(p));
    }
    if none.is_file() {
        crate::diagnostics::COVER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(None);
    }
    crate::diagnostics::COVER_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

    // 专辑信息与候选来源
    let (cover_url, local_candidates, remote_candidates) = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        let cover_url = conn
            .query_row(
                "SELECT cover_url FROM albums WHERE id = ?1",
                [album_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap_or(None);

        let mut locals = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT t.path, s.base_path FROM tracks t
                     JOIN sources s ON s.id = t.source_id
                     WHERE t.album_id = ?1 AND s.kind = 'local' AND s.base_path IS NOT NULL
                     ORDER BY t.disc_no, t.track_no, t.path LIMIT 8",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([album_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                locals.push(row.map_err(|e| e.to_string())?);
            }
        }

        // WebDAV 曲目：（来源内相对路径, source_id, base_url, config）
        let mut remotes = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT t.path, s.id, s.base_url, s.config FROM tracks t
                     JOIN sources s ON s.id = t.source_id
                     WHERE t.album_id = ?1 AND s.kind = 'webdav' AND s.base_url IS NOT NULL
                     ORDER BY t.disc_no, t.track_no, t.path LIMIT 4",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([album_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                remotes.push(row.map_err(|e| e.to_string())?);
            }
        }

        (cover_url, locals, remotes)
    };

    let save =
        |bytes: &[u8]| -> Result<(), String> { save_cover(&state.covers_dir, album_id, bytes) };
    let mut attempted = false; // 是否真的向某个来源发起过尝试
    let mut got_bytes = false; // 是否至少从某个来源拿到了数据

    // 1) WebDAV 目录约定封面（扫描时已记录 URL）
    if let Some(url) = cover_url {
        attempted = true;
        if let Ok(parsed) = url::Url::parse(&url) {
            let auth = webdav_auth_for_album(app, album_id);
            if let Ok(bytes) = crate::network::webdav::download_short(&parsed, auth.as_ref(), None)
            {
                got_bytes = true;
                if save(&bytes).is_ok() {
                    mark_cover(app, album_id)?;
                    crate::diagnostics::COVER_EXTRACT_OK.fetch_add(1, Ordering::Relaxed);
                    return Ok(Some(jpg));
                }
            }
        }
    }

    // 2) WebDAV 曲目内嵌封面。云端曲库一般不放同级 cover.jpg（cover_url 因此为 NULL），
    //    封面在内嵌标签里，只能拉文件头部字节交给 lofty 解析——与扫描读标签同一套路。
    for (rel, source_id, base_url, config) in &remote_candidates {
        let Ok(base) = crate::network::webdav::normalize_base(base_url) else {
            continue;
        };
        let url = crate::network::webdav::file_url(&base, rel);
        let auth = crate::network::webdav::Auth::from_source(config.as_deref(), *source_id);
        // 先用 512KB 试探（覆盖绝大多数 ID3v2/FLAC 封面），不中再退到 2MB
        for size in [REMOTE_COVER_PROBE, REMOTE_COVER_MAX] {
            attempted = true;
            let fetched =
                crate::network::webdav::download_short(&url, auth.as_ref(), Some((0, size - 1)));
            let Ok(bytes) = fetched else { break };
            got_bytes = true;
            let short = (bytes.len() as u64) < size; // 响应体小于请求量 ⇒ 文件已全部拿到
            if let Ok(meta) = crate::metadata::read_bytes(&bytes, true) {
                if let Some(cover) = meta.cover {
                    if save(&cover).is_ok() {
                        mark_cover(app, album_id)?;
                        crate::diagnostics::COVER_EXTRACT_OK.fetch_add(1, Ordering::Relaxed);
                        return Ok(Some(jpg));
                    }
                }
            }
            if short {
                break;
            }
        }
    }

    // 3) 本地文件：内嵌封面 / 同级约定文件
    for (rel, base) in &local_candidates {
        let full = PathBuf::from(base).join(rel);
        if !full.is_file() {
            continue;
        }
        attempted = true;
        if let Ok(meta) = crate::metadata::read(&full, true) {
            got_bytes = true;
            if let Some(bytes) = meta.cover {
                if save(&bytes).is_ok() {
                    mark_cover(app, album_id)?;
                    crate::diagnostics::COVER_EXTRACT_OK.fetch_add(1, Ordering::Relaxed);
                    return Ok(Some(jpg));
                }
            }
        }
        if let Some(bytes) = find_sibling_cover(&full) {
            got_bytes = true;
            if save(&bytes).is_ok() {
                mark_cover(app, album_id)?;
                crate::diagnostics::COVER_EXTRACT_OK.fetch_add(1, Ordering::Relaxed);
                return Ok(Some(jpg));
            }
        }
    }

    if !attempted {
        // 专辑下没有任何可尝试的来源：不写哨兵（可能后续扫描会补充曲目）
        return Ok(None);
    }
    if !got_bytes {
        // 所有尝试都停在「没拿到数据」（网络不通 / 文件暂不可读）：不写哨兵，留待下次重试。
        // 否则一次瞬时故障就会让该专辑永久不再提取封面。
        return Ok(None);
    }

    std::fs::write(&none, b"").map_err(|e| e.to_string())?;
    Ok(None)
}

/// 从专辑所属的 webdav 来源恢复认证（cover_url 的下载需要凭证）
fn webdav_auth_for_album<R: Runtime>(
    app: &AppHandle<R>,
    album_id: i64,
) -> Option<crate::network::webdav::Auth> {
    let state = app.state::<AppState>();
    let conn = state.db.lock().ok()?;
    conn.query_row(
        "SELECT s.id, s.config FROM tracks t JOIN sources s ON s.id = t.source_id
         WHERE t.album_id = ?1 AND s.kind = 'webdav' LIMIT 1",
        [album_id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
    )
    .ok()
    .and_then(|(source_id, cfg)| {
        crate::network::webdav::Auth::from_source(cfg.as_deref(), source_id)
    })
}

fn mark_cover<R: Runtime>(app: &AppHandle<R>, album_id: i64) -> Result<(), String> {
    let state = app.state::<AppState>();
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    conn.execute("UPDATE albums SET has_cover = 1 WHERE id = ?1", [album_id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn find_sibling_cover(track_path: &Path) -> Option<Vec<u8>> {
    let dir = track_path.parent()?;
    for name in COVER_NAMES {
        let p = dir.join(name);
        if p.is_file() {
            return std::fs::read(&p).ok();
        }
    }
    None
}

/// 手动替换封面在缓存目录中的副本路径（清缓存后靠它恢复，防止回退到旧内嵌封面）
pub(crate) fn manual_cover_path(covers_dir: &Path, album_id: i64) -> PathBuf {
    covers_dir.join(format!("{album_id}.manual.jpg"))
}

fn manual_cover_hit(jpg: &Path, manual: &Path) -> Option<PathBuf> {
    if !manual.is_file() {
        return None;
    }
    if std::fs::copy(manual, jpg).is_ok() {
        Some(jpg.to_path_buf())
    } else {
        Some(manual.to_path_buf())
    }
}

/// 删除专辑的封面缓存文件（专辑被删除/合并且曲目迁移时调用）。
///
/// 必须与 `DELETE FROM albums` 配对执行：SQLite 会复用已删除专辑的 rowid，
/// 若残留 `{id}.jpg` / `{id}.none`，新专辑会直接命中旧封面，表现为「歌和封面对不上」。
pub fn purge(covers_dir: &Path, album_ids: &[i64]) {
    for id in album_ids {
        let _ = std::fs::remove_file(covers_dir.join(format!("{id}.jpg")));
        let _ = std::fs::remove_file(covers_dir.join(format!("{id}.none")));
        let _ = std::fs::remove_file(manual_cover_path(covers_dir, *id));
    }
}

/// 曲目重新解析后的缓存失效：只清普通缓存，保留手动封面副本（手动选择的封面优先）
pub fn purge_cache(covers_dir: &Path, album_ids: &[i64]) {
    for id in album_ids {
        let _ = std::fs::remove_file(covers_dir.join(format!("{id}.jpg")));
        let _ = std::fs::remove_file(covers_dir.join(format!("{id}.none")));
    }
}

/// 降采样到 MAX_DIM 存为 JPEG（q90）；不超过上限的图不放大（放大只会更糊）；
/// 解码失败则原样保存。返回实际写入字节（供标签嵌入/手动副本复用同一规格）。
pub(crate) fn normalize_cover(bytes: &[u8]) -> Result<Vec<u8>, String> {
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let img = if img.width() > MAX_DIM || img.height() > MAX_DIM {
                img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
                .encode_image(&img)
                .map_err(|e| e.to_string())?;
            Ok(out)
        }
        Err(_) => Ok(bytes.to_vec()),
    }
}

/// 写入已规范化的封面缓存（{album_id}.jpg）
pub(crate) fn save_cover_normalized(
    covers_dir: &Path,
    album_id: i64,
    normalized: &[u8],
) -> Result<(), String> {
    std::fs::write(covers_dir.join(format!("{album_id}.jpg")), normalized)
        .map_err(|e| e.to_string())
}

/// 保存手动替换封面的长期副本（清缓存后恢复用）
pub(crate) fn save_manual_cover(
    covers_dir: &Path,
    album_id: i64,
    normalized: &[u8],
) -> Result<(), String> {
    std::fs::write(manual_cover_path(covers_dir, album_id), normalized).map_err(|e| e.to_string())
}

/// 降采样到 MAX_DIM 存为 JPEG（q90）；不超过上限的图不放大；解码失败则原样保存
pub(crate) fn save_cover(covers_dir: &Path, album_id: i64, bytes: &[u8]) -> Result<(), String> {
    let normalized = normalize_cover(bytes)?;
    save_cover_normalized(covers_dir, album_id, &normalized)
}

/// 清空所有已缓存的封面图（只删 `.jpg`，保留 `.none` 哨兵与占位图）：
/// 封面缓存规格升级（512 → 1024）后让旧图按需重提取。哨兵是「确认无封面」的结论，
/// 保留可避免对无封面专辑重跑提取（WebDAV 会发网络请求）。
pub fn purge_cached_images(covers_dir: &Path) {
    let Ok(rd) = std::fs::read_dir(covers_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("jpg") {
            let _ = std::fs::remove_file(&p);
        }
    }
}

// ================================================================ 缓存容量控制（LRU 式清理）

/// 上限设置键：app_settings.covers.max_mb（兆字节），缺省 500MB；0 表示不限制
const MAX_MB_KEY: &str = "covers.max_mb";
const DEFAULT_MAX_MB: u64 = 500;

/// 按设置清理封面缓存（启动时与每次扫描结束时调用）
pub fn enforce_limit_with_setting<R: Runtime>(app: &AppHandle<R>) {
    let state = app.state::<AppState>();
    let max_mb: u64 = {
        let Ok(conn) = state.db.lock() else { return };
        crate::db::get_setting(&conn, MAX_MB_KEY)
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_MB)
    };
    enforce_limit(&state.covers_dir, max_mb * 1024 * 1024);
}

/// 缓存总量超限时清理：先删 `.none` 哨兵（零成本，可重建），再按修改时间从旧到新删 `.jpg`。
/// `max_bytes` = 0 表示不限制。
pub fn enforce_limit(covers_dir: &Path, max_bytes: u64) {
    if max_bytes == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(covers_dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime, bool)> = Vec::new();
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let is_sentinel = name.ends_with(".none");
        if !is_sentinel && !name.ends_with(".jpg") {
            continue;
        }
        total += meta.len();
        files.push((
            p,
            meta.len(),
            meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            is_sentinel,
        ));
    }
    if total <= max_bytes {
        return;
    }
    // 排序：哨兵优先（is_none 排前），其后按 mtime 旧 → 新
    files.sort_by_key(|(_, _, mtime, is_none)| (!*is_none, *mtime));
    for (path, size, _, _) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("lanmusic-covers-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn manual_cover_survives_cache_purge_until_album_purge() {
        let dir = tmp_dir("manual");
        save_manual_cover(&dir, 7, b"manual-cover").unwrap();
        let jpg = dir.join("7.jpg");
        purge_cache(&dir, &[7]);
        let manual = manual_cover_path(&dir, 7);
        assert!(manual.is_file(), "缓存失效不应删除手动封面副本");
        let restored = manual_cover_hit(&jpg, &manual).unwrap();
        assert_eq!(restored, jpg);
        assert_eq!(std::fs::read(&restored).unwrap(), b"manual-cover");
        purge(&dir, &[7]);
        assert!(!manual.is_file(), "专辑删除时应连手动封面副本一并清理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_cover_keeps_small_and_caps_large() {
        let dir = tmp_dir("scale");
        // 小图不放大：300x300 原尺寸留存
        let small = image::DynamicImage::ImageRgb8(image::RgbImage::new(300, 300));
        let mut buf = Vec::new();
        small
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        save_cover(&dir, 1, &buf).unwrap();
        let out = image::open(dir.join("1.jpg")).unwrap();
        assert_eq!((out.width(), out.height()), (300, 300));

        // 超限图等比压缩到长边 1024（非方图保持比例）
        let large = image::DynamicImage::ImageRgb8(image::RgbImage::new(2048, 1024));
        let mut buf2 = Vec::new();
        large
            .write_to(
                &mut std::io::Cursor::new(&mut buf2),
                image::ImageFormat::Png,
            )
            .unwrap();
        save_cover(&dir, 2, &buf2).unwrap();
        let out2 = image::open(dir.join("2.jpg")).unwrap();
        assert_eq!((out2.width(), out2.height()), (1024, 512));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
