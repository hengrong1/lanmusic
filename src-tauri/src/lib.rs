mod commands;
mod covers;
mod db;
mod diagnostics;
mod error;
#[cfg(any(windows, target_os = "macos"))]
mod fonts;
mod global_shortcuts;
mod keyring;
mod lyrics;
#[cfg(target_os = "macos")]
mod macos_menubar;
mod media_controls;
mod metadata;
mod network;
mod now_playing;
mod online;
pub mod qrc;
mod scanner;
mod scheme;
mod search;
mod state;
#[cfg(windows)]
mod thumbbar;
#[cfg(target_os = "macos")]
mod transcode;
mod updater;
mod watcher;

use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition};

/// WebView2 额外浏览器参数：在 wry 默认禁用的三项之上，再禁用 Chromium 的
/// 媒体会话服务（MediaSessionService）。
///
/// 不禁的话，`<audio>` 会在系统媒体浮层（SMTC）注册一个**空元数据的幽灵会话**
/// （显示为「应用名 + 三个按钮」的紧凑卡片）：播放中我们每秒更新 souvlaki 会话、
/// 活跃度压过它看不出异常；**一旦暂停**我们的会话静默，浮层就切到幽灵会话、
/// 卡片塌缩，恢复播放又切回来。SMTC 由 Rust 侧 souvlaki 全权负责
/// （见 now_playing.rs），WebView2 的媒体会话对本应用毫无用处，直接关掉。
///
/// 注意：`additional_browser_args` 会**整体替换** wry 的默认值，故必须带上原三项
/// （msWebOOUI=迷你菜单 wry#535、msPdfOOUI、msSmartScreenProtection tauri#1345）。
/// **应用内所有** WebView2 窗口（主/托盘/桌面歌词）都必须带同一组参数：同一用户
/// 数据目录下已有带参环境在跑，再以不同参数建新环境会报 0x8007139F
/// （ERROR_INVALID_STATE）——新窗口一律 `crate::WEBVIEW2_BROWSER_ARGS`。
#[cfg(windows)]
pub(crate) const WEBVIEW2_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,MediaSessionService";

/// 注册 AppUserModelID（AUMID）：系统媒体浮层（SMTC）右上角的应用名由此而来。
///
/// souvlaki 的 `app_name` 只用于 Linux MPRIS，Windows 的 SMTC 应用名由系统按
/// 「进程 AUMID → shell 应用条目」解析；未注册 AUMID 的 Win32 进程一律显示
/// 「未知应用」，且应用无法通过 SMTC API 自行改名。分两步补齐：
///
/// 1. `SetCurrentProcessExplicitAppUserModelID`：进程级显式 AUMID。官方要求在
///    呈现任何 UI 之前调用，故放在 setup 创建主窗口前；identifier 与 tauri.conf
///    保持一致（dev 是 `com.lanmusic.desktop.dev`，与正式版在任务栏/浮层区分开）。
/// 2. 写 `HKCU\Software\Classes\AppUserModelId\<AUMID>` 的 DisplayName/IconUri：
///    系统 UI（SMTC、Toast）把它解析成「LanMusic」+ 应用图标。安装器
///    （installer/LanMusic.iss [Registry]）写同键并在卸载时清理，这里每次启动
///    幂等重写，兜底便携运行与开发环境（不带 IconUri 时浮层没有应用图标）。
///
/// 全程失败静默（let _）：AUMID 缺失只是显示名退化为「未知应用」，不值得为它
/// 中断启动。
#[cfg(windows)]
fn ensure_app_user_model_id(identifier: &str, product_name: &str) {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 只跑一次（setup 早于一切窗口，理论上只会调一次，防御未来重入）
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }

    // 1) 进程级显式 AUMID（UTF-16 + NUL）
    let wide: Vec<u16> = std::ffi::OsStr::new(identifier)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
            windows::core::PCWSTR::from_raw(wide.as_ptr()),
        );
    }

    // 2) AUMID 显示名注册（HKCU 幂等）
    use winreg::enums::HKEY_CURRENT_USER;
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    if let Ok((key, _)) =
        hkcu.create_subkey(format!(r"Software\Classes\AppUserModelId\{identifier}"))
    {
        let _ = key.set_value("DisplayName", &product_name.to_string());
        if let Ok(exe) = std::env::current_exe() {
            let uri = format!("file:///{}", exe.to_string_lossy().replace('\\', "/"));
            let _ = key.set_value("IconUri", &uri);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 诊断：进程启动时刻（计算运行时长用）
    *diagnostics::STARTED.lock().unwrap() = Some(std::time::Instant::now());
    let setup_started = std::time::Instant::now();

    // 日志目标：落盘为主，开发期额外同步输出到终端。
    // release 版 windows_subsystem = "windows" 没有控制台，日志文件是唯一排查出口。
    // mut 仅 debug 需要（下面 push Stdout）；release 下该 cfg 分支被剔除，
    // 因此按 profile 精准放行 unused_mut，而不是删掉 mut（那会让 debug 构建编译不过）
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut log_targets = vec![tauri_plugin_log::Target::new(
        tauri_plugin_log::TargetKind::LogDir {
            file_name: Some("lanmusic".into()),
        },
    )];
    #[cfg(debug_assertions)]
    log_targets.push(tauri_plugin_log::Target::new(
        tauri_plugin_log::TargetKind::Stdout,
    ));

    // Builder::run 返回 Result：错误时落日志再以非零码退出（release 版无控制台，
    // 不写日志的话启动崩溃只有系统事件查看器里一行宽泛记录可看）
    if let Err(e) = tauri::Builder::default()
        // 日志插件必须最先注册（早于业务 setup），后续插件初始化与启动日志才能被捕获。
        // - 落盘位置：系统日志目录下 {identifier}/logs/lanmusic.log
        //   （Windows: %LOCALAPPDATA%\com.lanmusic.desktop\logs\；macOS: ~/Library/Logs/com.lanmusic.desktop/）
        // - 级别 Info 起步；HTTP 栈（hyper/reqwest 等）啰嗦且无排查价值，压到 Warn
        // - 单文件 ~1MB，超出自动滚动并保留历史文件（KeepAll），按本地时区记时间戳
        .plugin(
            tauri_plugin_log::Builder::new()
                .targets(log_targets)
                .level(log::LevelFilter::Info)
                .level_for("hyper", log::LevelFilter::Warn)
                .level_for("hyper_util", log::LevelFilter::Warn)
                .level_for("reqwest", log::LevelFilter::Warn)
                .level_for("rustls", log::LevelFilter::Warn)
                .max_file_size(1_024_000)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepAll)
                .timezone_strategy(tauri_plugin_log::TimezoneStrategy::UseLocal)
                .build(),
        )
        // 单实例：二次启动时唤起已运行实例的主窗口（官方建议此插件最先注册）
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        // 全局快捷键：系统级热键（设置页可配置，默认关闭；触发时经 global-shortcut 事件
        // 分发给主窗口，见 global_shortcuts.rs；注册由前端命令驱动，无需 capability 权限）
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(move |app| {
            // Windows：注册 AUMID（SMTC 媒体浮层的应用名/图标来源）。
            // 必须先于任何窗口创建——官方要求在呈现 UI 前设置进程 AUMID。
            #[cfg(windows)]
            ensure_app_user_model_id(
                &app.config().identifier,
                app.config().product_name.as_deref().unwrap_or("LanMusic"),
            );

            // panic 钩子：release 版无控制台，panic 默认只写 stderr = 完全丢失。
            // 启动路径的 .expect（数据目录 / DB 打开）正是「应用打不开」的高发点，
            // 没有这条日志就只能看系统事件查看器里一行宽泛记录。此钩子在日志插件
            // 初始化之后挂上，此后任何线程的 panic 都会落日志；保留默认 hook，
            // dev 模式终端仍有正常输出。
            let default_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                log::error!("panic: {info}");
                diagnostics::PANIC_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                default_hook(info);
            }));

            // KeepAll 滚动策略会无限堆积 1MB 历史日志，启动时清一次账。
            // 放在最前：日志插件此时已初始化（当前文件已打开，不受删除影响）。
            prune_old_logs(app.handle());

            // 主窗口：在 Rust 侧按平台创建（官方《窗口自定义》推荐做法）
            // - macOS：保留系统窗口框架（圆角/阴影/边缘缩放/双击缩放）。
            // 标题栏必须用 Overlay + hidden_title：Content 铺满整个窗口（fullSizeContentView），
            // 标题文字隐藏；若用 Transparent 则 fullSizeContentView=false，系统标题栏仍占位并显示标题。
            // 原生红绿灯随后隐藏，由前端自绘（见下方 macOS 块）
            // - Windows/Linux：完全无边框（decorations: false），由前端自绘控制按钮
            let win_builder = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
                .title("LanMusic")
                .inner_size(1280.0, 820.0)
                .min_inner_size(980.0, 640.0)
                .center();
            // 禁用 WebView2 幽灵媒体会话（暂停时顶掉 SMTC 卡片，见 WEBVIEW2_BROWSER_ARGS 注释）
            #[cfg(windows)]
            let win_builder = win_builder.additional_browser_args(WEBVIEW2_BROWSER_ARGS);
            #[cfg(target_os = "macos")]
            let win_builder = win_builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true);
            #[cfg(not(target_os = "macos"))]
            let win_builder = win_builder.decorations(false);
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            let window = win_builder.build().map_err(|e| e.to_string())?;

            // macOS：设置原生窗口背景色（跟随系统深浅色外观），
            // 避免启动首帧白闪，以及窗口圆角处露出默认底色；
            // 同时隐藏原生红绿灯——由前端 TrafficLights 在左上角自绘（样式/失焦置灰对齐原生）。
            // 只隐藏按钮而不改无边框：保留系统窗口圆角、阴影、边缘缩放与双击标题栏缩放行为
            #[cfg(target_os = "macos")]
            {
                use objc2_app_kit::{NSColor, NSWindow, NSWindowButton};
                let ns_window_ptr = window.ns_window().unwrap() as *mut NSWindow;
                let ns_window = unsafe { &*ns_window_ptr };
                ns_window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
                for button in [
                    NSWindowButton::CloseButton,
                    NSWindowButton::MiniaturizeButton,
                    NSWindowButton::ZoomButton,
                ] {
                    if let Some(btn) = ns_window.standardWindowButton(button) {
                        btn.setHidden(true);
                    }
                }
            }

            // 系统级「正在播放」（SMTC / macOS Now Playing / MPRIS，默认开启）。
            // 必须在主窗口创建之后：Windows 侧要拿 hwnd 绑 SMTC（缺失会 panic）。
            // 用户主动关闭过的（lm.nowPlaying='0'），前端启动对账时会调 now_playing_enable(false) 关掉。
            // macOS：设置里可单独开关；与菜单栏歌词 / Touch Bar 歌词互不干扰（后者走 AppKit 自绘 /
            // 系统模态 Touch Bar，见 macos_menubar.rs）。
            now_playing::init(app.handle());

            // 关闭窗口行为：
            // - 用户已选择过（lm.closeAction = 'tray' | 'quit'）→ 按选择执行；
            // - 首次（键不存在）→ 不擅自决定，emit 事件交前端弹窗询问
            //   （见 CloseConfirmDialog.vue；选择后由前端写设置并执行隐藏/退出）。
            {
                let app_handle = app.handle().clone();
                let main_window = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // 读取用户设置（None = 首次未选择）。
                        // 读取失败（数据库锁被污染/被占用）时按「最小化到托盘」处理，
                        // 不能退回默认行为——默认行为只销毁主窗口，进程不会退出。
                        let action: Option<String> =
                            match app_handle.state::<crate::state::AppState>().db.lock() {
                                Ok(guard) => crate::db::get_setting(&guard, "lm.closeAction"),
                                Err(_) => Some("tray".to_string()),
                            };

                        match action.as_deref() {
                            // 首次（键不存在）或用户选择「每次询问」（'ask'）：
                            // 交给前端询问（弹窗提供「记住我的选择」）
                            None | Some("ask") => {
                                api.prevent_close();
                                log::info!("首次关闭或「每次询问」：通知前端询问关闭行为");
                                let _ = app_handle.emit("close-confirm-needed", ());
                            }
                            Some("quit") => {
                                // 用户选择关闭时退出应用。
                                // 注意：不能直接依赖默认行为（销毁主窗口）——托盘菜单窗口 tray
                                // 是常驻的隐藏窗口，桌面歌词窗口也可能开着，只要还有窗口存活
                                // Tauri 就不会退出进程，托盘图标会残留在系统托盘区。
                                // 因此这里必须显式 exit；放到子线程执行，避免在窗口事件回调
                                // 中重入事件循环造成死锁。
                                api.prevent_close();
                                let handle = app_handle.clone();
                                std::thread::spawn(move || {
                                    handle.exit(0);
                                });
                            }
                            // 默认（'tray' 及未知值）：隐藏窗口到托盘，不退出
                            _ => {
                                api.prevent_close();
                                let _ = main_window.hide();
                            }
                        }
                    }
                });
            }

            let data_dir = app.path().app_data_dir().expect("无法获取应用数据目录");
            // 启动日志：版本 + 数据目录，日志排查的第一条锚点（此后各模块日志以它对齐会话）
            log::info!(
                "LanMusic v{} 启动，数据目录 {}",
                app.package_info().version,
                data_dir.display()
            );
            std::fs::create_dir_all(&data_dir)?;
            let covers_dir = data_dir.join("covers");
            std::fs::create_dir_all(&covers_dir)?;
            let db_path = data_dir.join("library.db");
            let conn = db::open(&db_path).expect("无法打开数据库");
            log::info!("数据库已打开: {}", db_path.display());

            // WebDAV 凭证一次性迁移：旧版本明文存于 sources.config，迁入系统钥匙串
            keyring::migrate_plaintext(&conn);

            // 一次性自愈：旧版本删除专辑时未清理 covers/{id}.jpg，而 SQLite 会复用已删除
            // 专辑的 rowid，导致新专辑命中旧封面（表现为部分歌曲显示别人的封面）。
            // 存量缓存已被污染且无法与专辑一一对应，启动时清空一次，之后惰性重建。
            let covers_selfheal: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = 'covers.selfheal.v1'",
                    [],
                    |r| r.get(0),
                )
                .ok();
            if covers_selfheal.is_none() {
                log::info!("执行封面缓存一次性自愈（covers.selfheal.v1）：清空 covers/ 待惰性重建");
                let _ = std::fs::remove_dir_all(&covers_dir);
                std::fs::create_dir_all(&covers_dir)?;
                // 标志必须落库：写失败的话下次启动 covers_selfheal 仍为 none，
                // 会再清一次 covers/ → WebDAV 封面每次启动都重新下载
                if let Err(e) = conn.execute(
                    "INSERT OR REPLACE INTO app_settings (key, value) VALUES ('covers.selfheal.v1', '1')",
                    [],
                ) {
                    log::error!("封面自愈标志写入失败（下次启动将重复清空 covers/）：{e}");
                }
            }

            // 一次性升级：封面缓存规格 512 → 1024（播放页 HiDPI 大封面不再发糊）。
            // 旧缓存图清空后按需重提取（ensure_cover 惰性重建）；`.none` 哨兵保留，
            // 避免无封面专辑重跑提取（WebDAV 会发网络请求）。
            let covers_hires: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = 'covers.hires.v1'",
                    [],
                    |r| r.get(0),
                )
                .ok();
            if covers_hires.is_none() {
                log::info!("执行封面缓存规格升级（covers.hires.v1）：清空旧封面图待按需重提取");
                covers::purge_cached_images(&covers_dir);
                if let Err(e) = conn.execute(
                    "INSERT OR REPLACE INTO app_settings (key, value) VALUES ('covers.hires.v1', '1')",
                    [],
                ) {
                    log::error!("封面升级标志写入失败（下次启动将重复清空封面图）：{e}");
                }
            }

            app.manage(state::AppState {
                db: std::sync::Mutex::new(conn),
                db_path,
                covers_dir,
                scanning: std::sync::Mutex::new(std::collections::HashSet::new()),
                cover_extract: std::sync::Mutex::new(()),
                watcher: std::sync::Mutex::new(watcher::WatchState::default()),
            });

            // 本地来源目录监听：文件变化后自动增量扫描（WebDAV 源无法监听）
            {
                let state = app.state::<state::AppState>();
                let conn = state.db.lock().map_err(|e| e.to_string())?;
                let rows: Vec<(i64, String, bool)> = {
                    let mut stmt = conn
                        .prepare("SELECT id, base_path, scan_subdirs FROM sources WHERE kind = 'local' AND base_path IS NOT NULL")
                        .map_err(|e| e.to_string())?;
                    let rows = stmt
                        .query_map([], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
                        })
                        .map_err(|e| e.to_string())?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
                };
                drop(conn);
                for (id, base, recursive) in rows {
                    // 监听模式跟随来源的「子目录扫描」开关
                    watcher::watch_source(app.handle(), id, &base, recursive);
                }
            }
            watcher::init(app.handle().clone());

            // 歌词搜索索引：启动时后台回填存量曲目（跨启动续跑，不阻塞 UI）
            {
                let app_handle = app.handle().clone();
                std::thread::spawn(move || search::backfill_lyrics_index(&app_handle));
            }

            // 封面缓存容量控制：启动时清理一次（后台执行，扫描结束时也会再执行）
            {
                let app_handle = app.handle().clone();
                std::thread::spawn(move || covers::enforce_limit_with_setting(&app_handle));
            }

            // 更新安装包清理：删除临时目录中旧于当前版本的 LanMusic 安装包
            // （应用内更新升级后残留，Inno Setup 不自删临时文件；后台执行）
            std::thread::spawn(updater::cleanup_old_installers);

            // Ogg 转码缓存清理：启动时清空上次会话的 WAV 缓存（后台执行；仅 macOS 编译）
            #[cfg(target_os = "macos")]
            {
                let app_handle = app.handle().clone();
                std::thread::spawn(move || transcode::cleanup_cache(&app_handle));
            }

            // 系统托盘：点击图标弹出自定义菜单弹窗（类似 QQ 音乐）。
            // 原生托盘菜单无法实现圆角/封面/悬停高亮等样式，改用独立 tray 窗口渲染；
            // 启动时预创建为隐藏窗口，点击即现，失焦自动收起。
            let tray_builder =
                tauri::WebviewWindowBuilder::new(app, "tray", tauri::WebviewUrl::App("index.html".into()))
                    .title("LanMusic 托盘菜单")
                    .decorations(false)
                    .always_on_top(true)
                    .skip_taskbar(true)
                    .resizable(false)
                    .shadow(false)
                    .focused(false)
                    .visible(false)
                    .inner_size(TRAY_MENU_W, TRAY_MENU_H);
            // 托盘窗口也承载完整前端（含 player store），同样禁幽灵会话（见上）
            #[cfg(windows)]
            let tray_builder = tray_builder.additional_browser_args(WEBVIEW2_BROWSER_ARGS);
            // 透明背景：托盘弹窗圆角浮窗需要（macOS 已启用 macos-private-api，见 Cargo.toml / tauri.conf.json）
            let tray_builder = tray_builder.transparent(true);
            let tray_window = tray_builder.build()?;

            // 失焦自动收起：延迟 150ms，避免「点击托盘关闭菜单」时 blur 先隐藏、
            // 随后托盘 Click 事件又把菜单重新弹出的竞态
            {
                let w = tray_window.clone();
                tray_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::Focused(false) = event {
                        let w = w.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            if !w.is_focused().unwrap_or(true) {
                                let _ = w.hide();
                            }
                        });
                    }
                });
            }

            let _tray = TrayIconBuilder::with_id("main-tray")
                .icon(app.default_window_icon().expect("缺少应用图标").clone())
                .tooltip("LanMusic")
                .on_tray_icon_event(|tray, event| {
                    // 左键：根据主窗口状态决定还原/前置（最小化 → 还原；可见但被遮 → 前置聚焦）
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        focus_or_show_main_window(tray.app_handle());
                        return;
                    }
                    // 右键（或中键）：切换自定义菜单弹窗（原行为保留）
                    if let TrayIconEvent::Click {
                        position,
                        rect,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_tray_menu(tray.app_handle(), position, rect);
                    }
                })
                .build(app)?;

            // Windows：任务栏缩略图工具栏（悬停任务栏图标时的 上一首/播放暂停/下一首）
            #[cfg(windows)]
            if let Ok(hwnd) = window.hwnd() {
                // tauri 的 HWND 绑定其依赖的 windows 0.61，与本 crate 的 0.62 类型不同，
                // 按内部裸指针重建（HWND 本身只是指针新类型）
                thumbbar::init(
                    app.handle().clone(),
                    windows::Win32::Foundation::HWND(hwnd.0),
                );
            }

            // macOS：菜单栏歌词状态栏项（原生自绘）与主窗口 Touch Bar 歌词。
            // 必须在 Tauri 托盘（"main-tray"）与主窗口创建之后；显隐互斥由前端设置推送触发
            #[cfg(target_os = "macos")]
            macos_menubar::init(app.handle());

            // 诊断：Rust setup 阶段耗时（不含 WebView 首帧渲染）
            diagnostics::SETUP_MS.store(setup_started.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);

            Ok(())
        })
        // 音频流协议：music://track/{id}（Windows 上为 http://music.localhost/track/{id}）
        .register_asynchronous_uri_scheme_protocol("music", scheme::music_protocol)
        // 封面协议：cover://album/{album_id}
        .register_asynchronous_uri_scheme_protocol("cover", scheme::cover_protocol)
        // 视频流协议：video://mv/{track_id}（Windows 上为 http://video.localhost/mv/{track_id}）
        .register_asynchronous_uri_scheme_protocol("video", scheme::video_protocol)
        // 自定义背景协议：bg://file/{name}（Windows 上为 http://bg.localhost/file/{name}）
        .register_asynchronous_uri_scheme_protocol("bg", scheme::bg_protocol)
        .invoke_handler(tauri::generate_handler![
            commands::add_local_source,
            commands::list_sources,
            commands::remove_source,
            commands::rescan_source,
            commands::set_source_fast_import,
            commands::set_source_scan_subdirs,
            commands::query_tracks,
            commands::query_albums,
            commands::query_artists,
            commands::query_folders,
            commands::query_tracks_by_folder,
            commands::save_loudness,
            commands::media_controls_enable,
            commands::now_playing_set,
            commands::now_playing_state,
            commands::now_playing_enable,
            commands::mac_menubar_update,
            commands::get_track,
            commands::get_tracks_by_ids,
            commands::get_stream_url,
            commands::library_stats,
            commands::reveal_track,
            commands::show_main_window,
            commands::playlist_list,
            commands::playlist_create,
            commands::playlist_rename,
            commands::playlist_set_description,
            commands::playlist_delete,
            commands::playlist_get_items,
            commands::playlist_add_tracks,
            commands::playlist_remove_track,
            commands::playlist_remove_tracks,
            commands::playlist_reorder,
            commands::playlist_cover,
            commands::report_play,
            commands::report_listen,
            commands::listen_stats_summary,
            commands::listen_top_tracks,
            commands::listen_daily,
            commands::listen_hourly,
            commands::listen_heatmap,
            commands::listen_streak,
            commands::library_health,
            commands::scan_history_list,
            commands::report_play_latency,
            commands::diagnostics_snapshot,
            commands::get_lyrics,
            commands::save_lyric_override,
            commands::track_file_writable,
            commands::refresh_cover,
            commands::apply_album_cover,
            commands::parse_qrc,
            commands::frontend_log,
            commands::favorite_toggle,
            commands::get_setting,
            commands::set_setting,
            commands::get_builtin_skip_dirs,
            commands::set_background_image,
            commands::get_artist_separators,
            commands::set_artist_separators,
            commands::normalize_artist_names,
            commands::merge_artist,
            commands::unmerge_artist,
            commands::list_artist_aliases,
            commands::set_thumbbar_playing,
            commands::set_thumbbar_album,
            commands::desktop_lyrics_set,
            commands::list_system_fonts,
            commands::exit_app,
            commands::set_prevent_sleep,
            commands::remove_tracks,
            commands::list_removed_tracks,
            commands::clear_removed_tracks,
            commands::restore_removed_tracks,
            commands::webdav_add_source,
            commands::check_github_update,
            commands::download_update_installer,
            commands::install_update_and_restart,
            commands::get_mv_url,
            commands::global_shortcut_apply,
            commands::global_shortcut_clear,
            commands::global_shortcut_is_registered,
            commands::source_script_list,
            commands::source_script_import_text,
            commands::source_script_import_url,
            commands::source_script_import_file,
            commands::source_script_get_script,
            commands::source_script_remove,
            commands::source_script_set_enabled,
            commands::online_search,
            commands::online_lyric,
            commands::online_proxy_register,
            commands::online_proxy_release,
            commands::online_proxy_http,
            commands::online_download
        ])
        .run(tauri::generate_context!())
    {
        // 正常退出也会走到 Ok 分支（事件循环结束），只有出错才进这里
        log::error!("Tauri 事件循环异常退出: {e}");
        std::process::exit(1);
    }
}

/// 日志文件保留总数（当前 lanmusic.log + 历史滚动文件）。KeepAll 策略每次滚满
/// 1MB 就新建一个文件且永不删除，长期使用会无限堆积；启动时清理到该数量。
const LOG_KEEP_FILES: usize = 5;

/// 启动时清理历史日志：按最后修改时间从旧到新删，保留最近 `LOG_KEEP_FILES - 1`
/// 个滚动文件（当前正在写的 lanmusic.log 恒保留）。清理失败只记 warn，不影响启动。
fn prune_old_logs(app: &AppHandle) {
    let Some(dir) = app.path().app_log_dir().ok() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    // 只认本应用名开头的 .log，且排除当前文件（plugin-log 已打开，删了也会重建，
    // 但跳过它可以省一次打开/关闭开销）
    let mut rotated: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("lanmusic") || !name.ends_with(".log") || name == "lanmusic.log" {
                return None;
            }
            let modified = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((modified, path))
        })
        .collect();
    if rotated.len() + 1 <= LOG_KEEP_FILES {
        return;
    }
    rotated.sort_by(|a, b| b.0.cmp(&a.0)); // 新 → 旧
    let mut deleted = 0usize;
    for (_, path) in rotated.drain(LOG_KEEP_FILES - 1..) {
        if std::fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    if deleted > 0 {
        log::info!("清理历史日志 {deleted} 个（保留最近 {LOG_KEEP_FILES} 个）");
    }
}

/// 托盘菜单弹窗逻辑尺寸（物理像素 = 逻辑 × DPI 缩放）
const TRAY_MENU_W: f64 = 288.0;
/// 初始高度（内容自然高度约 183）。前端挂载后会按实际内容高度调用 setSize 校正，
/// 这里只是首帧兜底值；定位统一用窗口当前真实尺寸，不依赖本常量。
const TRAY_MENU_H: f64 = 184.0;

/// 托盘点击：菜单弹窗已显示则收起，否则按托盘图标位置弹出
pub(crate) fn toggle_tray_menu(app: &AppHandle, cursor: PhysicalPosition<f64>, tray_rect: tauri::Rect) {
    let Some(w) = app.get_webview_window("tray") else {
        return;
    };
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
        return;
    }
    position_tray_menu(&w, cursor, &tray_rect);
    let _ = w.show();
    let _ = w.set_focus();
}

/// 单击托盘图标（左键）：按主窗口当前状态决定是还原还是前置聚焦
///
/// - 隐藏或最小化：`show() + unminimize()` 还原
/// - 可见但被其它窗口遮挡：`set_focus()` 前置到 Z 序顶部（`SetForegroundWindow`）
/// - 已经在最前：不操作，避免误隐藏
///
/// 顺带关掉可能正显示的菜单弹窗，避免「主窗口浮起来 + 菜单弹窗还盖在上面」的怪态。
pub(crate) fn focus_or_show_main_window(app: &AppHandle) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    if let Some(tray) = app.get_webview_window("tray") {
        if tray.is_visible().unwrap_or(false) {
            let _ = tray.hide();
        }
    }
    let minimized = w.is_minimized().unwrap_or(false);
    let visible = w.is_visible().unwrap_or(false);
    if minimized || !visible {
        let _ = w.show();
        let _ = w.unminimize();
    }
    let _ = w.set_focus();
}

/// 把弹窗定位到托盘图标上方居中（任务栏在顶部时改为下方），并 clamp 在光标所在显示器内
fn position_tray_menu(
    w: &tauri::WebviewWindow,
    cursor: PhysicalPosition<f64>,
    tray_rect: &tauri::Rect,
) {
    // 光标所在显示器（多显示器时弹窗与托盘同屏）
    let monitor = w
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| w.primary_monitor().ok().flatten());
    let scale = monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
    // 用窗口当前真实尺寸定位：前端会按内容高度收缩窗口（去掉底部空白），
    // 若仍按常量计算，菜单底边会偏离托盘图标（空隙变大）。
    let (pw, ph) = match w.inner_size() {
        Ok(s) => (s.width as i32, s.height as i32),
        Err(_) => ((TRAY_MENU_W * scale) as i32, (TRAY_MENU_H * scale) as i32),
    };
    // 托盘图标矩形：事件的 position/size 为逻辑/物理混合的枚举，统一转物理像素
    let icon_pos = tray_rect.position.to_physical::<i32>(scale);
    let icon = tray_rect.size.to_physical::<u32>(scale);

    // 水平：托盘图标中心对齐弹窗中心；垂直：图标上方留 8 物理像素
    let icon_cx = icon_pos.x + icon.width as i32 / 2;
    let mut x = icon_cx - pw / 2;
    let mut y = icon_pos.y - ph - 8;
    if let Some(m) = &monitor {
        let mp = m.position();
        let ms = m.size();
        x = x.clamp(mp.x + 8, mp.x + ms.width as i32 - pw - 8);
        if y < mp.y + 8 {
            // 任务栏在屏幕顶部：弹窗改到图标下方
            y = icon_pos.y + icon.height as i32 + 8;
        }
    }
    let _ = w.set_position(PhysicalPosition::new(x, y));
}
