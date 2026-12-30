//! macOS 菜单栏歌词与 Touch Bar 歌词（原生 AppKit 自绘，仅 macOS 编译）
//!
//! 设计（与前端 `useMacMenuBar.ts` 配合，状态由 `mac_menubar_update` 命令推送）：
//! - **菜单栏歌词**：自建 `NSStatusItem`（固定宽度 135–300pt）+ 自绘 `NSView` 挂在
//!   `NSStatusBarButton` 上。内容 = 应用图标 + 当前歌词单行（超宽自动省略号截断）+ 底部
//!   2pt 进度条；鼠标移入时隐藏文字、改画「上一首 / 播放暂停 / 下一首」三键（宽度三等分命中）。
//! - **仅显示图标模式**：本状态栏项隐藏，交回 Tauri 托盘图标（原样保留其点击/弹窗行为）；
//!   歌词模式时反过来隐藏 Tauri 托盘图标。切换在 `apply_main` 里完成。
//! - **点击**：非悬停控制态左键 = 唤起主窗口（同托盘左键）；右键 / 中键 = 托盘弹窗菜单。
//!   悬停控制态左键按命中区发 `media-control` 事件（`prev` / `playpause` / `next`，由
//!   `useMediaControls.ts` 统一消费）。
//! - **Touch Bar**：以系统模态方式常驻（`presentSystemModalTouchBar:` + DFRFoundation，
//!   避免播放时被系统 Now Playing 媒体条顶掉；`touch_bar` 开关控制显示 / 收起），
//!   自绘视图居中显示当前歌词。
//! - **逐字染色**：前端推送当前行的词级时间轴（`words`）与歌词轴时钟锚点（`lyric_ms`），
//!   播放中由本地 30fps 定时器按速率插值重绘；已有歌词先画未唱色，再按已唱宽度裁剪
//!   叠画高亮色（菜单栏歌词与 Touch Bar 共用同一绘制，超宽按省略号截断）。
//! - 所有 AppKit 对象只在主线程创建 / 访问：状态存全局 `Mutex`，`apply_main` 经
//!   `AppHandle::run_on_main_thread` 调度；UI 指针以 `usize` 存在 `OnceLock` / `AtomicUsize`
//!   （应用生命周期内泄漏保活，仅主线程解引用）。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, ClassType, DeclaredClass, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBezierPath, NSColor,
    NSCompositingOperation, NSCustomTouchBarItem, NSEvent, NSFont, NSFontAttributeName,
    NSFontWeightMedium, NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSImageView,
    NSStatusBar, NSStatusItem, NSTouchBar, NSTouchBarDelegate, NSTouchBarItem,
    NSTouchBarItemIdentifier, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSMutableAttributedString, NSObjectProtocol, NSRange, NSTimer,
    NSString,
};
use std::cell::Cell;
use std::time::Instant;
use tauri::{AppHandle, Emitter};

const WIDTH_MIN: f64 = 135.0;
const WIDTH_MAX: f64 = 300.0;
const DEFAULT_WIDTH: f64 = 200.0;
const ICON_SIZE: f64 = 18.0;
const VIEW_STATUS: u8 = 0;
const VIEW_TOUCH: u8 = 1;
/// Touch Bar 歌词项尺寸（逻辑点）：单行居中歌词
const TOUCH_BAR_WIDTH: f64 = 420.0;
const TOUCH_BAR_HEIGHT: f64 = 30.0;
const TOUCH_ITEM_ID: &str = "com.lanmusic.touchbar.lyric";
/// Control Strip 托盘项标识：系统模态 Touch Bar 以它作为 systemTrayItemIdentifier 锚点
const TOUCH_TRAY_ID: &str = "com.lanmusic.touchbar.tray";

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width: w, height: h },
    }
}

// ---------------- 全局状态 ----------------

/// 当前行的逐字时间轴（歌词轴毫秒；与 `lyric_ms` 同基准）
#[derive(Clone)]
pub struct WordMeta {
    word: String,
    start_ms: f64,
    end_ms: f64,
}

#[derive(Clone)]
struct MenuState {
    icon_only: bool,
    width: f64,
    show_progress: bool,
    show_controls: bool,
    touch_bar: bool,
    text: String,
    title: String,
    artist: String,
    playing: bool,
    /// 播放中且未缓冲：决定逐字染色是否随本地时钟推进
    running: bool,
    rate: f64,
    position_ms: f64,
    duration_ms: f64,
    /// 逐字时钟锚点（歌词轴毫秒，= currentTime - lyricOffset）与接收时刻
    lyric_ms: f64,
    anchor_at: Option<Instant>,
    words: Vec<WordMeta>,
    has_track: bool,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            icon_only: true,
            width: DEFAULT_WIDTH,
            show_progress: true,
            show_controls: true,
            touch_bar: true,
            text: String::new(),
            title: String::new(),
            artist: String::new(),
            playing: false,
            running: false,
            rate: 1.0,
            position_ms: 0.0,
            duration_ms: 0.0,
            lyric_ms: 0.0,
            anchor_at: None,
            words: Vec::new(),
            has_track: false,
        }
    }
}

static STATE: OnceLock<Mutex<MenuState>> = OnceLock::new();

fn state_lock() -> MutexGuard<'static, MenuState> {
    STATE
        .get_or_init(|| Mutex::new(MenuState::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn snapshot() -> MenuState {
    state_lock().clone()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordPayload {
    #[serde(default)]
    word: String,
    #[serde(default)]
    start_time: f64,
    #[serde(default)]
    end_time: f64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Payload {
    pub icon_only: bool,
    pub width: f64,
    pub show_progress: bool,
    pub show_controls: bool,
    pub touch_bar: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub playing: bool,
    /// 是否正在真正推进（播放且未缓冲/暂停）
    #[serde(default)]
    pub running: bool,
    #[serde(default = "default_rate")]
    pub rate: f64,
    #[serde(default)]
    pub position_ms: f64,
    #[serde(default)]
    pub duration_ms: f64,
    /// 歌词轴时钟（毫秒，含歌词偏移；与 words 的 startTime/endTime 同基准）
    #[serde(default)]
    pub lyric_ms: f64,
    /// 当前行逐字时间轴（行级歌词为空数组）
    #[serde(default)]
    pub words: Vec<WordPayload>,
    #[serde(default)]
    pub has_track: bool,
}

fn default_rate() -> f64 {
    1.0
}

// UI 对象只在本模块主线程函数中使用；以裸指针 usize 存放并泄漏保活
static APP: OnceLock<AppHandle> = OnceLock::new();
static STATUS_ITEM: OnceLock<usize> = OnceLock::new();
static STATUS_VIEW: OnceLock<usize> = OnceLock::new();
static TOUCH_BAR: OnceLock<usize> = OnceLock::new();
static TOUCH_VIEW: AtomicUsize = AtomicUsize::new(0);
static ICON: OnceLock<usize> = OnceLock::new();
static TOUCH_ATTACHED: AtomicBool = AtomicBool::new(false);
/// Tauri 托盘图标当前是否可见（macOS 侧 set_visible 会移除 / 重建 NSStatusItem，只在切换时调用）
static TRAY_VISIBLE: AtomicBool = AtomicBool::new(true);

fn display_text(st: &MenuState) -> String {
    let t = st.text.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    if st.has_track && !st.title.is_empty() {
        return st.title.clone();
    }
    "LanMusic".to_string()
}

// ---------------- 入口 ----------------

/// setup 末尾（主线程、主窗口与 Tauri 托盘已创建）调用一次。
pub fn init(app: &AppHandle) {
    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("macOS 菜单栏歌词初始化不在主线程，跳过");
        return;
    };
    let _ = APP.set(app.clone());

    // 菜单栏图标：内置 32px 应用图标（2x 屏显示 18pt 仍清晰）
    let data = NSData::with_bytes(include_bytes!("../icons/32x32.png"));
    if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
        img.setSize(CGSize {
            width: ICON_SIZE,
            height: ICON_SIZE,
        });
        let _ = ICON.set(Retained::into_raw(img) as usize);
    }

    // 歌词模式状态栏项：默认隐藏（默认设置「仅显示图标」，由 Tauri 托盘图标显示）
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(DEFAULT_WIDTH);
    item.setVisible(false);
    if let Some(button) = item.button(mtm) {
        let frame = button.frame();
        let view = LyricView::new(
            mtm,
            VIEW_STATUS,
            rect(0.0, 0.0, DEFAULT_WIDTH, frame.size.height.max(22.0)),
        );
        button.addSubview(&view);
        button.setToolTip(Some(&NSString::from_str("LanMusic")));
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let _ = STATUS_VIEW.set(Retained::into_raw(view) as usize);
    }
    let _ = STATUS_ITEM.set(Retained::into_raw(item) as usize);

    // Touch Bar：系统模态（DFRFoundation 私有接口，BTT / Pock 同款）——普通窗口级
    // NSTouchBar 在播放时会被系统 Now Playing 媒体条（进度条）顶掉，系统模态条常驻最前，
    // 才能在下播放时持续显示歌词。挂 / 摘由前端设置决定（present_touch_bar / dismiss_touch_bar）
    let item_id = NSString::from_str(TOUCH_ITEM_ID);
    let bar = NSTouchBar::new(mtm);
    bar.setDefaultItemIdentifiers(&NSArray::from_retained_slice(&[item_id.clone()]));
    // 主项：唯一一个项目时居中显示
    bar.setPrincipalItemIdentifier(Some(&item_id));
    let delegate: Retained<TouchBarDelegate> =
        unsafe { msg_send![super(mtm.alloc().set_ivars(())), init] };
    bar.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // 委托属性是弱引用：泄漏保活（应用生命周期内唯一）
    std::mem::forget(delegate);

    // Control Strip 托盘项（系统模态条的锚点；只显示应用图标，不可交互）
    let tray_id = NSString::from_str(TOUCH_TRAY_ID);
    let tray_item = NSCustomTouchBarItem::initWithIdentifier(
        mtm.alloc::<NSCustomTouchBarItem>(),
        &tray_id,
    );
    let tray_view = NSImageView::new(mtm);
    tray_view.setFrame(rect(0.0, 0.0, 36.0, 30.0));
    if let Some(&icon_p) = ICON.get() {
        let img = unsafe { &*(icon_p as *const NSImage) };
        tray_view.setImage(Some(img));
    }
    tray_item.setView(&tray_view);
    tray_item.setCustomizationLabel(Some(&NSString::from_str("LanMusic")));
    // +[NSTouchBarItem addSystemTrayItem:]
    let tray_item_ref: &NSCustomTouchBarItem = &tray_item;
    unsafe {
        let _: () = msg_send![NSTouchBarItem::class(), addSystemTrayItem: tray_item_ref];
    }
    // 托盘项由系统持有；再泄漏一份防回收（应用生命周期内有效）
    std::mem::forget(tray_item);
    // 初始隐藏托盘图标（等启用歌词时再常驻）
    dfr_set_presence(&tray_id, false);
    let _ = TOUCH_BAR.set(Retained::into_raw(bar) as usize);
    log::info!("Touch Bar 系统模态歌词条已创建（等待前端设置启用）");

}

/// 前端推送（任意线程）：写入全局状态后切主线程刷 UI。
pub fn update(app: &AppHandle, payload: serde_json::Value) -> Result<(), String> {
    let p: Payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
    {
        let mut s = state_lock();
        s.icon_only = p.icon_only;
        s.width = p.width.clamp(WIDTH_MIN, WIDTH_MAX);
        s.show_progress = p.show_progress;
        s.show_controls = p.show_controls;
        s.touch_bar = p.touch_bar;
        s.text = p.text;
        s.title = p.title;
        s.artist = p.artist;
        s.playing = p.playing;
        s.running = p.running;
        s.rate = if p.rate.is_finite() && p.rate > 0.0 {
            p.rate
        } else {
            1.0
        };
        s.position_ms = p.position_ms.max(0.0);
        s.duration_ms = p.duration_ms.max(0.0);
        s.lyric_ms = if p.lyric_ms.is_finite() {
            p.lyric_ms
        } else {
            0.0
        };
        s.anchor_at = Some(Instant::now());
        s.words = p
            .words
            .into_iter()
            .map(|w| WordMeta {
                word: w.word,
                start_ms: w.start_time,
                end_ms: w.end_time,
            })
            .collect();
        s.has_track = p.has_track;
    }
    app.run_on_main_thread(apply_main).map_err(|e| e.to_string())
}

fn apply_main() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let st = snapshot();
    let text = display_text(&st);

    // 1) 状态栏项显隐 / 宽度 / 与 Tauri 托盘图标互斥
    if let Some(&item_p) = STATUS_ITEM.get() {
        let item = unsafe { &*(item_p as *const NSStatusItem) };
        if st.icon_only {
            if item.isVisible() {
                item.setVisible(false);
            }
        } else {
            if (item.length() - st.width).abs() > 0.01 {
                item.setLength(st.width);
            }
            if !item.isVisible() {
                item.setVisible(true);
            }
        }
        if let Some(button) = item.button(mtm) {
            let tip = if st.has_track && !st.title.is_empty() {
                if st.artist.is_empty() {
                    st.title.clone()
                } else {
                    format!("{} — {}", st.title, st.artist)
                }
            } else {
                "LanMusic".to_string()
            };
            button.setToolTip(Some(&NSString::from_str(&tip)));
        }
    }
    // Tauri 托盘图标只在「仅显示图标」模式出现（歌词模式让位给自绘状态栏项）。
    // 只在显隐切换时调用：macOS 的 set_visible 会移除 / 重建 NSStatusItem
    let want_tray = st.icon_only;
    if TRAY_VISIBLE.swap(want_tray, Ordering::Relaxed) != want_tray {
        if let Some(app) = APP.get() {
            if let Some(tray) = app.tray_by_id("main-tray") {
                let _ = tray.set_visible(want_tray);
            }
        }
    }

    // 2) 状态栏歌词视图
    if let Some(&view_p) = STATUS_VIEW.get() {
        let view = unsafe { &*(view_p as *const LyricView) };
        if st.icon_only {
            view.reset_hover();
        }
        // 宽度可能刚变：先同步子视图布局再更新文本 / 重绘
        view.layout_children();
        view.set_text(&text);
    }

    // 3) Touch Bar 系统模态条 显示 / 收起 + 歌词
    let attached = TOUCH_ATTACHED.load(Ordering::Relaxed);
    if st.touch_bar && !attached {
        present_touch_bar();
        TOUCH_ATTACHED.store(true, Ordering::Relaxed);
    } else if !st.touch_bar && attached {
        dismiss_touch_bar();
        TOUCH_ATTACHED.store(false, Ordering::Relaxed);
    }
    let tv_p = TOUCH_VIEW.load(Ordering::Relaxed);
    if tv_p != 0 {
        let view = unsafe { &*(tv_p as *const LyricView) };
        view.set_text(&text);
    }

    // 4) 逐字染色本地时钟：有逐字行、正在播放且歌词可见（Touch Bar 已挂载或菜单栏歌词模式）时开 30fps 重绘
    let karaoke_visible =
        (st.touch_bar && TOUCH_ATTACHED.load(Ordering::Relaxed)) || !st.icon_only;
    set_karaoke_ticker(st.running && st.words.len() > 1 && karaoke_visible);
}

// ---------------- 自绘视图 ----------------

struct LyricViewIvars {
    kind: u8,
    hover: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "LMLyricView"]
    #[ivars = LyricViewIvars]
    struct LyricView;

    impl LyricView {
        /// 翻转坐标系：原点左上，y 向下（绘制与命中计算更直观）
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// 应用未激活时首击也直接生效（菜单栏项常见场景）
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        /// 始终由本视图接管鼠标（内部文字子视图不拦截点击与悬停）
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: CGPoint) -> Option<Retained<NSView>> {
            let p = self.convertPoint_fromView(point, None);
            let b = self.bounds();
            if p.x >= 0.0 && p.y >= 0.0 && p.x < b.size.width && p.y < b.size.height {
                let ptr = self as *const Self as *mut NSView;
                unsafe { Retained::retain(ptr) }
            } else {
                None
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: CGRect) {
            self.render();
        }

        /// Touch Bar 自定义项没有固有尺寸会被排成 0 宽：显式给出内容尺寸（固定宽度单行歌词）
        #[unsafe(method(intrinsicContentSize))]
        fn intrinsic_content_size(&self) -> CGSize {
            if self.ivars().kind == VIEW_TOUCH {
                CGSize {
                    width: TOUCH_BAR_WIDTH,
                    height: TOUCH_BAR_HEIGHT,
                }
            } else {
                CGSize {
                    width: -1.0,
                    height: -1.0,
                }
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: CGSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.layout_children();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let areas = self.trackingAreas();
            for area in areas {
                self.removeTrackingArea(&area);
            }
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    rect(0.0, 0.0, 0.0, 0.0),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if self.ivars().kind != VIEW_STATUS || self.ivars().hover.get() {
                return;
            }
            self.ivars().hover.set(true);
            self.sync_hover_visual();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if self.ivars().kind != VIEW_STATUS || !self.ivars().hover.get() {
                return;
            }
            self.ivars().hover.set(false);
            self.sync_hover_visual();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.ivars().kind != VIEW_STATUS {
                return;
            }
            let st = snapshot();
            if self.ivars().hover.get() && st.show_controls && !st.icon_only {
                // 悬停控制态：宽度三等分 = 上一首 / 播放暂停 / 下一首
                let w = self.bounds().size.width;
                let x = self.convertPoint_fromView(event.locationInWindow(), None).x;
                let action = if x < w / 3.0 {
                    "prev"
                } else if x < w * 2.0 / 3.0 {
                    "playpause"
                } else {
                    "next"
                };
                if let Some(app) = APP.get() {
                    let _ = app.emit("media-control", serde_json::json!({ "action": action }));
                }
                return;
            }
            // 非控制态：左键唤起主窗口（与托盘左键行为一致）
            if let Some(app) = APP.get() {
                crate::focus_or_show_main_window(app);
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _event: &NSEvent) {
            open_tray_menu();
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, _event: &NSEvent) {
            open_tray_menu();
        }
    }

    unsafe impl NSObjectProtocol for LyricView {}
);

/// 歌词轴上当前时钟（毫秒）：以最近一次前端推送为锚点，播放中按速率本地插值
fn lyric_now_ms(st: &MenuState) -> f64 {
    match st.anchor_at {
        Some(at) if st.running => {
            st.lyric_ms + at.elapsed().as_secs_f64() * 1000.0 * st.rate
        }
        _ => st.lyric_ms,
    }
}

/// 构造单行富文本（字体 + 前景色）
fn attr_string(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSMutableAttributedString> {
    let ns = NSString::from_str(text);
    let attr = NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &ns);
    let len = ns.length();
    if len > 0 {
        unsafe {
            attr.addAttribute_value_range(NSFontAttributeName, font, NSRange::new(0, len));
            attr.addAttribute_value_range(
                NSForegroundColorAttributeName,
                color,
                NSRange::new(0, len),
            );
        }
    }
    attr
}

/// 单行文本绘制宽度（逻辑点）
fn measure_text(text: &str, font: &NSFont) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    let attr = attr_string(text, font, &NSColor::whiteColor());
    attr.size().width
}

/// 按 UTF-16 下标截取前缀（落在代理对中间时回退到完整字符边界）
fn prefix_by_utf16(s: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    let mut used = 0usize;
    for (idx, ch) in s.char_indices() {
        let l = ch.len_utf16();
        if used + l > n {
            return &s[..idx];
        }
        used += l;
        if used == n {
            return &s[..idx + ch.len_utf8()];
        }
    }
    s
}

/// 超宽截断（尾部省略号）：返回显示文本与「可见原文」的 UTF-16 长度
fn fit_text(text: &str, max_w: f64, font: &NSFont) -> (String, usize) {
    let full_len = text.encode_utf16().count();
    if measure_text(text, font) <= max_w {
        return (text.to_string(), full_len);
    }
    let mut best = String::new();
    let mut best_len = 0usize;
    let mut acc = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        acc.push(ch);
        used += ch.len_utf16();
        let cand = format!("{acc}…");
        if measure_text(&cand, font) <= max_w {
            best = cand;
            best_len = used;
        } else {
            break;
        }
    }
    if best.is_empty() {
        best = "…".to_string();
        best_len = 0;
    }
    (best, best_len)
}

/// 已唱宽度（相对行首，逻辑点）：按词时间轴与词内进度插值；未到首词为 0
fn karaoke_sung_width(
    st: &MenuState,
    display: &str,
    visible_len: usize,
    font: &NSFont,
    now_ms: f64,
) -> f64 {
    let total_w = measure_text(display, font);
    let visible_w = measure_text(prefix_by_utf16(display, visible_len), font);
    let mut acc_u16 = 0usize;
    let mut hi = 0.0f64;
    for wm in &st.words {
        let wlen = wm.word.encode_utf16().count();
        let ws = acc_u16;
        let we = acc_u16 + wlen;
        acc_u16 = we;
        if wlen == 0 {
            continue;
        }
        if ws >= visible_len {
            break;
        }
        if now_ms <= wm.start_ms {
            break;
        }
        let dur = (wm.end_ms - wm.start_ms).max(1.0);
        let p = ((now_ms - wm.start_ms) / dur).clamp(0.0, 1.0);
        let x_before = measure_text(prefix_by_utf16(display, ws), font);
        let x_after = if we >= visible_len {
            visible_w
        } else {
            measure_text(prefix_by_utf16(display, we), font)
        };
        hi = x_before + (x_after - x_before) * p;
        if p < 1.0 {
            break;
        }
    }
    hi.clamp(0.0, total_w)
}

impl LyricView {
    fn new(mtm: MainThreadMarker, kind: u8, frame: CGRect) -> Retained<Self> {
        let alloc = mtm.alloc::<Self>().set_ivars(LyricViewIvars {
            kind,
            hover: Cell::new(false),
        });
        let view: Retained<Self> = unsafe { msg_send![super(alloc), initWithFrame: frame] };
        view
    }

    fn layout_children(&self) {
        self.setNeedsDisplay(true);
    }

    /// 状态更新后刷新重绘（文本与逐字数据都来自全局状态）
    fn set_text(&self, _text: &str) {
        self.sync_hover_visual();
    }

    fn reset_hover(&self) {
        if self.ivars().hover.get() {
            self.ivars().hover.set(false);
            self.sync_hover_visual();
        }
    }

    fn sync_hover_visual(&self) {
        self.setNeedsDisplay(true);
    }

    /// 单行歌词绘制：整行先画底色，逐字行再按已唱宽度裁剪叠画高亮色
    #[allow(clippy::too_many_arguments)]
    fn render_lyric(
        &self,
        area: CGRect,
        centered: bool,
        font: &NSFont,
        sung: &NSColor,
        unsung: &NSColor,
        st: &MenuState,
        now_ms: f64,
    ) {
        if area.size.width <= 2.0 || area.size.height <= 2.0 {
            return;
        }
        let from_words: String = st.words.iter().map(|w| w.word.as_str()).collect();
        let karaoke = st.words.len() > 1 && !from_words.trim().is_empty();
        let full = if karaoke {
            from_words
        } else {
            display_text(st)
        };
        if full.trim().is_empty() {
            return;
        }
        let (display, visible_len) = fit_text(&full, area.size.width, font);
        let base_color = if karaoke { unsung } else { sung };
        let base = attr_string(&display, font, base_color);
        let size = base.size();
        let x = if centered {
            area.origin.x + ((area.size.width - size.width) / 2.0).max(0.0)
        } else {
            area.origin.x
        };
        let y = area.origin.y + ((area.size.height - size.height) / 2.0).max(0.0);
        let point = CGPoint { x, y };
        base.drawAtPoint(point);

        if !karaoke {
            return;
        }
        let sung_w = karaoke_sung_width(st, &display, visible_len, font, now_ms);
        if sung_w <= 0.0 {
            return;
        }
        let highlight = attr_string(&display, font, sung);
        if sung_w >= size.width - 0.01 {
            highlight.drawAtPoint(point);
        } else {
            NSGraphicsContext::saveGraphicsState_class();
            NSBezierPath::bezierPathWithRect(rect(x, area.origin.y, sung_w, area.size.height))
                .addClip();
            highlight.drawAtPoint(point);
            NSGraphicsContext::restoreGraphicsState_class();
        }
    }

    fn render(&self) {
        let st = snapshot();
        let b = self.bounds();
        let (w, h) = (b.size.width, b.size.height);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let now_ms = lyric_now_ms(&st);

        if self.ivars().kind == VIEW_TOUCH {
            // Touch Bar 始终深色底：白字高亮，未唱 40% 白
            let font = NSFont::systemFontOfSize_weight(20.0, unsafe { NSFontWeightMedium });
            let white = NSColor::whiteColor();
            let unsung = white.colorWithAlphaComponent(0.4);
            self.render_lyric(b, true, &font, &white, &unsung, &st, now_ms);
            return;
        }

        if st.icon_only {
            return;
        }
        let progress = st.show_progress && st.has_track && st.duration_ms > 0.0;
        let content_h = if progress { (h - 3.0).max(12.0) } else { h };

        let hover_controls = self.ivars().hover.get() && st.show_controls;
        if hover_controls {
            let color = NSColor::labelColor();
            let cy = content_h / 2.0;
            // 三等分格中心：与控制态命中区一致
            draw_prev(w / 6.0, cy, &color);
            draw_play_pause(w / 2.0, cy, &color, st.playing);
            draw_next(w * 5.0 / 6.0, cy, &color);
        } else {
            if let Some(&icon_p) = ICON.get() {
                let img = unsafe { &*(icon_p as *const NSImage) };
                let y = ((content_h - ICON_SIZE) / 2.0).max(0.0);
                unsafe {
                    img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        rect(6.0, y, ICON_SIZE, ICON_SIZE),
                        rect(0.0, 0.0, 0.0, 0.0),
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    );
                }
            }
            // 图标 18pt + 左内边距 6px + 间隔 5px = 29px 起排文字；右侧留 8px
            let label_x = 6.0 + ICON_SIZE + 5.0;
            let label_w = (w - label_x - 8.0).max(8.0);
            let font = NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightMedium });
            let label_color = NSColor::labelColor();
            let unsung = label_color.colorWithAlphaComponent(0.38);
            self.render_lyric(
                rect(label_x, 0.0, label_w, content_h),
                false,
                &font,
                &label_color,
                &unsung,
                &st,
                now_ms,
            );
        }

        if progress {
            let ratio = (st.position_ms / st.duration_ms).clamp(0.0, 1.0);
            let bar_h = 2.0;
            let y = (h - bar_h - 1.5).max(0.0);
            let track_w = (w - 16.0).max(10.0);
            NSColor::labelColor()
                .colorWithAlphaComponent(0.22)
                .setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect(8.0, y, track_w, bar_h),
                bar_h / 2.0,
                bar_h / 2.0,
            )
            .fill();
            if ratio > 0.0 {
                let fill_w = (track_w * ratio).max(bar_h).min(track_w);
                NSColor::controlAccentColor().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect(8.0, y, fill_w, bar_h),
                    bar_h / 2.0,
                    bar_h / 2.0,
                )
                .fill();
            }
        }
    }
}

// ---------------- 逐字时钟（本地 30fps 重绘） ----------------

static TOUCH_TIMER: AtomicUsize = AtomicUsize::new(0);
static TICKER: OnceLock<usize> = OnceLock::new();

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "LMKaraokeTicker"]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct KaraokeTicker;

    impl KaraokeTicker {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            let tv = TOUCH_VIEW.load(Ordering::Relaxed);
            if tv != 0 {
                let view = unsafe { &*(tv as *const LyricView) };
                view.setNeedsDisplay(true);
            }
            if let Some(&sv) = STATUS_VIEW.get() {
                if !snapshot().icon_only {
                    let view = unsafe { &*(sv as *const LyricView) };
                    view.setNeedsDisplay(true);
                }
            }
        }
    }

    unsafe impl NSObjectProtocol for KaraokeTicker {}
);

/// 有逐字行且歌词可见、正在播放时开启 30fps 重绘定时器，否则停掉
fn set_karaoke_ticker(active: bool) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let cur = TOUCH_TIMER.load(Ordering::Relaxed);
    if active {
        if cur != 0 {
            return;
        }
        let ticker_ptr = *TICKER.get_or_init(|| {
            let ticker: Retained<KaraokeTicker> =
                unsafe { msg_send![super(mtm.alloc().set_ivars(())), init] };
            Retained::into_raw(ticker) as usize
        });
        let ticker = unsafe { &*(ticker_ptr as *const KaraokeTicker) };
        let target: &AnyObject = unsafe { &*(ticker as *const KaraokeTicker as *const AnyObject) };
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                1.0 / 30.0,
                target,
                objc2::sel!(tick:),
                None,
                true,
            )
        };
        TOUCH_TIMER.store(Retained::into_raw(timer) as usize, Ordering::Relaxed);
    } else if cur != 0 {
        TOUCH_TIMER.store(0, Ordering::Relaxed);
        let timer = unsafe { Retained::from_raw(cur as *mut NSTimer) };
        if let Some(t) = timer {
            t.invalidate();
        }
    }
}

fn fill_triangle(a: CGPoint, b: CGPoint, c: CGPoint, color: &NSColor) {
    color.setFill();
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(a);
    path.lineToPoint(b);
    path.lineToPoint(c);
    path.closePath();
    path.fill();
}

fn fill_rounded(x: f64, y: f64, w: f64, h: f64, color: &NSColor) {
    color.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x, y, w, h), 1.2, 1.2).fill();
}

fn draw_prev(cx: f64, cy: f64, color: &NSColor) {
    let hh = 4.6;
    fill_triangle(
        CGPoint {
            x: cx - 7.0,
            y: cy,
        },
        CGPoint {
            x: cx - 1.5,
            y: cy - hh,
        },
        CGPoint {
            x: cx - 1.5,
            y: cy + hh,
        },
        color,
    );
    fill_triangle(
        CGPoint {
            x: cx - 0.8,
            y: cy,
        },
        CGPoint {
            x: cx + 4.7,
            y: cy - hh,
        },
        CGPoint {
            x: cx + 4.7,
            y: cy + hh,
        },
        color,
    );
}

fn draw_next(cx: f64, cy: f64, color: &NSColor) {
    let hh = 4.6;
    fill_triangle(
        CGPoint {
            x: cx + 7.0,
            y: cy,
        },
        CGPoint {
            x: cx + 1.5,
            y: cy - hh,
        },
        CGPoint {
            x: cx + 1.5,
            y: cy + hh,
        },
        color,
    );
    fill_triangle(
        CGPoint {
            x: cx + 0.8,
            y: cy,
        },
        CGPoint {
            x: cx - 4.7,
            y: cy - hh,
        },
        CGPoint {
            x: cx - 4.7,
            y: cy + hh,
        },
        color,
    );
}

fn draw_play_pause(cx: f64, cy: f64, color: &NSColor, playing: bool) {
    let hh = 4.8;
    if playing {
        // 暂停：两条圆角竖条
        fill_rounded(cx - 4.4, cy - hh, 3.0, hh * 2.0, color);
        fill_rounded(cx + 1.4, cy - hh, 3.0, hh * 2.0, color);
    } else {
        // 播放：右向三角
        fill_triangle(
            CGPoint {
                x: cx - 3.2,
                y: cy - hh,
            },
            CGPoint {
                x: cx - 3.2,
                y: cy + hh,
            },
            CGPoint {
                x: cx + 5.2,
                y: cy,
            },
            color,
        );
    }
}

// ---------------- 系统模态 Touch Bar（私有接口，运行时查找，缺失时静默降级） ----------------

unsafe extern "C" {
    fn dlopen(filename: *const std::ffi::c_char, flag: std::ffi::c_int) -> *mut std::ffi::c_void;
    fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
}

/// 运行时解析 DFRFoundation 符号（macOS 私有框架，路径固定）
fn dfr_symbol(name: &std::ffi::CStr) -> usize {
    static HANDLE: OnceLock<usize> = OnceLock::new();
    let handle = *HANDLE.get_or_init(|| unsafe {
        dlopen(
            c"/System/Library/PrivateFrameworks/DFRFoundation.framework/DFRFoundation".as_ptr(),
            1, // RTLD_LAZY
        ) as usize
    });
    if handle == 0 {
        return 0;
    }
    unsafe { dlsym(handle as *mut std::ffi::c_void, name.as_ptr()) as usize }
}

/// 让 Control Strip 常驻 / 隐藏图标（DFRElementSetControlStripPresenceForIdentifier）
fn dfr_set_presence(identifier: &NSString, present: bool) {
    let addr = dfr_symbol(c"DFRElementSetControlStripPresenceForIdentifier");
    if addr == 0 {
        return;
    }
    let f: unsafe extern "C" fn(*const std::ffi::c_void, i8) = unsafe { std::mem::transmute(addr) };
    let cf = identifier as *const NSString as *const std::ffi::c_void;
    unsafe { f(cf, if present { 1 } else { 0 }) };
}

/// 系统模态条显示时是否在前台显示左侧"×"关闭箱（我们不给关闭箱，靠设置开关收起）
fn dfr_show_close_box(show: bool) {
    let addr = dfr_symbol(c"DFRSystemModalShowsCloseBoxWhenFrontMost");
    if addr == 0 {
        return;
    }
    let f: unsafe extern "C" fn(i8) = unsafe { std::mem::transmute(addr) };
    unsafe { f(if show { 1 } else { 0 }) };
}

/// 以系统模态方式显示歌词条（+[NSTouchBar presentSystemModalTouchBar:placement:systemTrayItemIdentifier:]）
fn present_touch_bar() {
    let Some(&bar_p) = TOUCH_BAR.get() else {
        return;
    };
    let bar = unsafe { &*(bar_p as *const NSTouchBar) };
    let tray_id = NSString::from_str(TOUCH_TRAY_ID);
    dfr_set_presence(&tray_id, true);
    dfr_show_close_box(false);
    let bar_ref: &NSTouchBar = bar;
    let tray_ref: &NSString = &tray_id;
    unsafe {
        let _: () = msg_send![
            NSTouchBar::class(),
            presentSystemModalTouchBar: bar_ref,
            placement: 0isize,
            systemTrayItemIdentifier: tray_ref
        ];
    }
    log::info!("Touch Bar 歌词条已以系统模态方式显示");
}

/// 收起系统模态歌词条（+[NSTouchBar dismissSystemModalTouchBar:]）
fn dismiss_touch_bar() {
    let Some(&bar_p) = TOUCH_BAR.get() else {
        return;
    };
    let bar = unsafe { &*(bar_p as *const NSTouchBar) };
    let bar_ref: &NSTouchBar = bar;
    unsafe {
        let _: () = msg_send![NSTouchBar::class(), dismissSystemModalTouchBar: bar_ref];
    }
    let tray_id = NSString::from_str(TOUCH_TRAY_ID);
    dfr_set_presence(&tray_id, false);
    log::info!("Touch Bar 歌词条已收起（系统模态）");
}

/// 右键 / 中键：按光标位置弹出托盘菜单弹窗（复用 lib.rs 的定位逻辑）
fn open_tray_menu() {
    let Some(app) = APP.get() else {
        return;
    };
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    // 以光标为中心构造 24×24 图标矩形：托盘在屏幕顶部时 position_tray_menu 会把弹窗放在下方
    let tray_rect = tauri::Rect {
        position: tauri::Position::Physical(tauri::PhysicalPosition::new(
            (cursor.x - 12.0).round() as i32,
            (cursor.y - 12.0).round() as i32,
        )),
        size: tauri::Size::Physical(tauri::PhysicalSize::new(24u32, 24u32)),
    };
    crate::toggle_tray_menu(app, cursor, tray_rect);
}

// ---------------- Touch Bar 委托 ----------------

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "LMLyricTouchBarDelegate"]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct TouchBarDelegate;

    impl TouchBarDelegate {}

    unsafe impl NSObjectProtocol for TouchBarDelegate {}

    unsafe impl NSTouchBarDelegate for TouchBarDelegate {
        #[unsafe(method_id(touchBar:makeItemForIdentifier:))]
        fn make_item(
            &self,
            _touch_bar: &NSTouchBar,
            identifier: &NSTouchBarItemIdentifier,
        ) -> Option<Retained<NSTouchBarItem>> {
            let mtm = MainThreadMarker::from(self);
            if identifier.isEqualToString(&NSString::from_str(TOUCH_ITEM_ID)) {
                let item = NSCustomTouchBarItem::initWithIdentifier(
                    mtm.alloc::<NSCustomTouchBarItem>(),
                    identifier,
                );
                let view = LyricView::new(
                    mtm,
                    VIEW_TOUCH,
                    rect(0.0, 0.0, TOUCH_BAR_WIDTH, TOUCH_BAR_HEIGHT),
                );
                // 初次创建即带上当前歌词（不必等下一次心跳）
                let st = snapshot();
                view.set_text(&display_text(&st));
                item.setView(&view);
                // 切换重绘指针；旧视图的生命周期由 AppKit 视图层级持有，
                // 这里释放我们先前 into_raw 保留的那一份引用（避免每次重建泄漏）
                let old = TOUCH_VIEW.swap(Retained::into_raw(view) as usize, Ordering::Relaxed);
                if old != 0 {
                    unsafe {
                        drop(Retained::from_raw(old as *mut LyricView));
                    }
                }
                log::info!("Touch Bar 已创建歌词项（宽 {TOUCH_BAR_WIDTH}pt）");
                Some(item.into_super())
            } else {
                None
            }
        }
    }
);
