//! Popped-out frames: single stills of a playing video, each in its own floating window,
//! for looking at one closely or holding several side by side.
//!
//! The windows are shaped after the floating image windows of clipboard-manager-tauri and
//! super-image-viewer (undecorated, edge-drag, wheel zoom, close with their owner), with two
//! deliberate differences. A frame window never takes the focus when it opens: picking frames
//! is step, pop, step, pop — the keys have to stay with the player. And it is an ordinary
//! window, not one kept on top of everything: focusing the player brings its frames forward
//! with it (`raise_with_player`), and other programs cover both.
//!
//! A pop-out is two calls. `frame_claim` settles whether this frame may open at all (it is
//! not already out, there is room under the limit) and reserves its slot, before the page
//! spends time encoding a PNG; `frame_open` then delivers the picture. The window itself is
//! built by the same one-at-a-time queue as player windows (`drain_open_requests`), because
//! two overlapping webview builds hang the app.

use super::*;
use tauri::{PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl};

/// Every frame open at once, minimized ones and all player windows' together.
pub(crate) const MAX_FRAMES: usize = 16;
const LABEL_PREFIX: &str = "frame-";
/// Two timestamps closer than this are the same frame. Far below any real frame spacing
/// (1000 fps would be 1000 us), far above rounding noise.
const SAME_FRAME_US: i64 = 400;

pub(crate) fn is_frame_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

/// Which frame of which file. The modification time is part of it because an A-B save can
/// rewrite a file in place, after which the same timestamp is a different picture.
#[derive(Clone, Debug)]
pub(crate) struct FrameKey {
    pub(crate) path: String,
    pub(crate) modified: Option<SystemTime>,
    pub(crate) time_us: i64,
}

impl FrameKey {
    pub(crate) fn new(file_path: &str, time_us: i64) -> Self {
        Self {
            path: file_path.replace('/', "\\").to_lowercase(),
            modified: fs::metadata(file_path).and_then(|meta| meta.modified()).ok(),
            time_us,
        }
    }

    fn same_frame(&self, other: &FrameKey) -> bool {
        self.path == other.path
            && self.modified == other.modified
            && self.time_us.abs_diff(other.time_us) < SAME_FRAME_US as u64
    }
}

struct FrameEntry {
    label: String,
    key: FrameKey,
    /// The player window it was popped out of; it closes with that window.
    owner: String,
    picture: FramePicture,
    /// The PNG its window shows, once written.
    path: Option<PathBuf>,
    /// Where it is about to appear, between being built and being shown.
    opening_at: Option<Rect>,
    /// The size this module last gave it and the screen it was on then (see `settle`).
    settled: Option<Settled>,
}

#[derive(Clone, Copy)]
struct Settled {
    /// In logical pixels, which is what stays the same when Windows moves a window to a
    /// screen of another scale.
    size: (f64, f64),
    /// The screen's top-left corner, to tell screens apart.
    screen: (f64, f64),
}

/// What the player says about a frame when claiming its slot.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FramePicture {
    /// "F 225 · 0:07.500"
    name: String,
    file_name: String,
    width: u32,
    height: u32,
    /// The video it was taken from, spelled as on disk (`FrameKey::path` is folded for
    /// comparing). Filled in by `frame_claim`.
    #[serde(skip)]
    source: PathBuf,
}

#[derive(Default)]
pub(crate) struct FrameBook {
    entries: Vec<FrameEntry>,
    counter: u64,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Claim {
    New(String),
    AlreadyOut(String),
    Full,
}

impl FrameBook {
    /// A duplicate is reported before the limit: pointing at the window that already shows
    /// this frame is useful even when nothing more fits.
    pub(crate) fn claim(&mut self, key: FrameKey, owner: &str, picture: FramePicture) -> Claim {
        if let Some(entry) = self.entries.iter().find(|entry| entry.key.same_frame(&key)) {
            return Claim::AlreadyOut(entry.label.clone());
        }
        if self.entries.len() >= MAX_FRAMES {
            return Claim::Full;
        }
        self.counter += 1;
        let label = format!("{LABEL_PREFIX}{}", self.counter);
        self.entries.push(FrameEntry {
            label: label.clone(),
            key,
            owner: owner.to_string(),
            picture,
            path: None,
            opening_at: None,
            settled: None,
        });
        Claim::New(label)
    }

    pub(crate) fn remove(&mut self, label: &str) -> Option<PathBuf> {
        let index = self.entries.iter().position(|entry| entry.label == label)?;
        self.entries.remove(index).path
    }

    fn picture(&self, label: &str) -> Option<FramePicture> {
        self.entry(label).map(|entry| entry.picture.clone())
    }

    fn entry(&self, label: &str) -> Option<&FrameEntry> {
        self.entries.iter().find(|entry| entry.label == label)
    }

    /// False when the slot no longer exists.
    fn set_path(&mut self, label: &str, path: &Path) -> bool {
        let entry = self.entries.iter_mut().find(|entry| entry.label == label);
        entry.map(|entry| entry.path = Some(path.to_path_buf())).is_some()
    }

    fn labels(&self, owner: Option<&str>) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| owner.is_none_or(|owner| entry.owner == owner))
            .map(|entry| entry.label.clone())
            .collect()
    }
}

// ==============================
// State the player's buttons show
// ==============================

#[derive(Clone, Serialize)]
pub(crate) struct FramesState {
    count: usize,
    /// How many are on screen, i.e. not minimized.
    visible: usize,
    max: usize,
}

fn current_state(app: &AppHandle) -> FramesState {
    let labels = all_labels(app, None);
    // One still being built has no window to ask yet; it is about to be on screen.
    let minimized = labels
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter(|window| window_is_minimized(window) == Some(true))
        .count();
    FramesState { count: labels.len(), visible: labels.len() - minimized, max: MAX_FRAMES }
}

/// The video a frame window's still came from, and its time in it in seconds.
pub(crate) fn source_of(app: &AppHandle, label: &str) -> Option<(PathBuf, f64)> {
    let state = app.state::<AppState>();
    let book = state.frames.lock().ok()?;
    let entry = book.entry(label)?;
    Some((entry.picture.source.clone(), entry.key.time_us as f64 / 1e6))
}

fn all_labels(app: &AppHandle, owner: Option<&str>) -> Vec<String> {
    app.state::<AppState>()
        .frames
        .lock()
        .map(|book| book.labels(owner))
        .unwrap_or_default()
}

/// Tell every player window how many frames are out. Main thread only (see `APP`).
pub(crate) fn broadcast(app: &AppHandle) {
    let current = current_state(app);
    for label in app.webview_windows().into_keys() {
        if !is_frame_label(&label) {
            let _ = app.emit_to(label.as_str(), "frames-changed", current.clone());
        }
    }
}

#[tauri::command]
pub(crate) fn frames_state(app: AppHandle) -> FramesState {
    current_state(&app)
}

// ==============================
// Popping a frame out
// ==============================

#[derive(Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub(crate) enum ClaimReply {
    New { label: String },
    AlreadyOut,
    Full { max: usize },
}

#[tauri::command]
pub(crate) fn frame_claim(
    app: AppHandle,
    window: WebviewWindow,
    file_path: String,
    time_us: i64,
    mut picture: FramePicture,
) -> Result<ClaimReply, String> {
    picture.source = PathBuf::from(file_path.replace('/', "\\"));
    let key = FrameKey::new(&file_path, time_us);
    let claim = app
        .state::<AppState>()
        .frames
        .lock()
        .map_err(|_| "Failed to lock frame state".to_string())?
        .claim(key, window.label(), picture);
    Ok(match claim {
        Claim::New(label) => {
            broadcast(&app);
            ClaimReply::New { label }
        }
        Claim::AlreadyOut(label) => {
            // None while it is still being built; it is about to appear by itself.
            if let Some(frame) = app.get_webview_window(&label) {
                raise_without_focus(&frame);
                let _ = app.emit_to(label.as_str(), "frame-flash", ());
                broadcast(&app);
            }
            ClaimReply::AlreadyOut
        }
        Claim::Full => ClaimReply::Full { max: MAX_FRAMES },
    })
}

/// Give back a claimed slot whose picture could not be made.
#[tauri::command]
pub(crate) fn frame_release(app: AppHandle, label: String) {
    if app.get_webview_window(&label).is_none() {
        discard(&app, &label);
        broadcast(&app);
    }
}

/// The pixels for a claimed slot: tightly packed RGBA as the raw request body, the label in
/// an `x-frame-label` header. Encoded here because the webview's own PNG encoder takes about
/// a second for a 4K frame (measured in ref-board), and off the main thread so no window's
/// buttons wait for it.
///
/// Takes no `AppHandle` or window — those must not be dropped off the main thread (`APP`).
#[tauri::command]
pub(crate) async fn frame_open(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(pixels) = request.body() else {
        return Err("frame_open takes the pixels as a raw body".into());
    };
    let pixels = pixels.clone();
    let label = request
        .headers()
        .get("x-frame-label")
        .and_then(|value| value.to_str().ok())
        .ok_or("frame_open needs the frame's label")?
        .to_string();
    tauri::async_runtime::spawn_blocking(move || store_and_queue(&label, &pixels))
        .await
        .map_err(|error| format!("Frame task failed: {error}"))?
}

fn store_and_queue(label: &str, pixels: &[u8]) -> Result<(), String> {
    let app = APP.get().ok_or("The app is still starting")?;
    let state = app.state::<AppState>();
    let lock = || state.frames.lock().map_err(|_| "Failed to lock frame state".to_string());

    // The claim may be gone by now — its player closed, or "close all" was pressed — both
    // before and after the encode. Nothing is wrong then; there is just nothing to open.
    let Some(picture) = lock()?.picture(label) else {
        return Ok(());
    };
    let path = frames_dir().join(format!("{label}.png"));
    let written = encode_png(picture.width, picture.height, pixels).and_then(|png| {
        fs::create_dir_all(frames_dir())
            .and_then(|_| fs::write(&path, png))
            .map_err(|error| format!("Failed to write the frame: {error}"))
    });
    let claimed = written.is_ok() && lock()?.set_path(label, &path);
    if !claimed {
        let _ = fs::remove_file(&path);
        return written;
    }
    if let Ok(mut requests) = state.open_requests.lock() {
        requests.push_back(WindowRequest::Frame(label.to_string()));
    }
    on_main_thread(drain_open_requests);
    Ok(())
}

/// Lossless, and tuned for speed over size: the file lives as long as its window.
pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
        return Err(format!("Got {} bytes of pixels for a {width}x{height} frame", rgba.len()));
    }
    let failed = |error: png::EncodingError| format!("Failed to encode the frame: {error}");
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(failed)?;
    writer.write_image_data(rgba).map_err(failed)?;
    writer.finish().map_err(failed)?;
    Ok(out)
}

/// Drop a frame's slot and its picture file.
fn discard(app: &AppHandle, label: &str) {
    let path = app
        .state::<AppState>()
        .frames
        .lock()
        .ok()
        .and_then(|mut book| book.remove(label));
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

fn frames_dir() -> PathBuf {
    std::env::temp_dir().join("video-player-frames")
}

/// Pictures left by a run that ended without closing its windows. Only the first instance
/// gets as far as `setup`, so nothing here can still be in use.
pub(crate) fn sweep_leftovers() {
    let _ = fs::remove_dir_all(frames_dir());
}

// ==============================
// The window
// ==============================

/// Main thread only, from `drain_open_requests`.
pub(crate) fn create_frame_window(app: &AppHandle, label: &str) {
    if let Err(error) = build_frame_window(app, label) {
        eprintln!("[video-player] {error}");
        discard(app, label);
    }
    broadcast(app);
}

fn build_frame_window(app: &AppHandle, label: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let (picture, owner, others, opening) = {
        let book = state.frames.lock().map_err(|_| "Failed to lock frame state")?;
        // Closed again while it waited in the queue.
        let Some(entry) = book.entry(label) else {
            return Ok(());
        };
        let opening: Vec<Rect> = book.entries.iter().filter_map(|other| other.opening_at).collect();
        let others: Vec<String> = book
            .entries
            .iter()
            .filter(|other| other.opening_at.is_none())
            .map(|other| other.label.clone())
            .collect();
        (entry.picture.clone(), entry.owner.clone(), others, opening)
    };
    let owner = app
        .get_webview_window(&owner)
        .ok_or("The player window of this frame is gone")?;

    let taken: Vec<Rect> = others
        .iter()
        .filter_map(|other| app.get_webview_window(other))
        .filter_map(|window| visible_rect(&window))
        .chain(opening)
        .collect();
    let target = place_frame(
        visible_rect(&owner),
        &screens(&owner),
        &taken,
        (f64::from(picture.width.max(1)), f64::from(picture.height.max(1))),
    )
    .ok_or("No monitor to open the frame on")?;

    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App("frame-view.html".into()))
        .title(format!("{} \u{2014} {}", picture.name, picture.file_name))
        .decorations(false)
        .resizable(true)
        .shadow(true)
        .always_on_top(load_settings(app).frames_pinned.unwrap_or(false))
        .background_color(tauri::utils::config::Color(11, 11, 11, 255))
        // Hidden until it is where it belongs, and shown without activating it.
        .visible(false)
        .focused(false)
        .build()
        .map_err(|error| format!("Failed to create the frame window: {error}"))?;
    settle_after_drags(&window);
    set_visible_rect(&window, &target);
    // Building runs a nested message loop, so "close all" or closing the player can happen
    // inside it — when this window could not be found to be closed, only its slot dropped.
    // Without a slot nothing would ever show or close it (measured: hidden orphans).
    let still_wanted = state
        .frames
        .lock()
        .map(|mut book| {
            let entry = book.entries.iter_mut().find(|entry| entry.label == label);
            entry.map(|entry| entry.opening_at = Some(target)).is_some()
        })
        .unwrap_or(false);
    if !still_wanted {
        let _ = window.close();
        return Ok(());
    }
    // Shown one event-loop turn later. A window that was just moved to a monitor of another
    // scale has a rescale pending: tao delivers it after this returns and applies its own
    // idea of the size then (measured: 1.25x too large). By the next turn that is over, and
    // the rect set again is final. Via a thread because `on_main_thread` runs inline here.
    let label = label.to_string();
    thread::spawn(move || on_main_thread(move |app| show_frame_window(app, &label)));
    Ok(())
}

fn show_frame_window(app: &AppHandle, label: &str) {
    let target = app.state::<AppState>().frames.lock().ok().and_then(|mut book| {
        book.entries.iter_mut().find(|entry| entry.label == label)?.opening_at.take()
    });
    if let (Some(target), Some(window)) = (target, app.get_webview_window(label)) {
        set_visible_rect(&window, &target);
        let _ = window.show();
        raise_without_focus(&window);
        remember_settled(app, label, &window);
    }
}

fn remember_settled(app: &AppHandle, label: &str, window: &WebviewWindow) {
    let settled = visible_rect(window).and_then(|rect| {
        let screens = screens(window);
        let screen = screen_of(&screens, &rect)?;
        let scale = window.scale_factor().unwrap_or(screen.scale);
        Some(Settled {
            size: (rect.w / scale, rect.h / scale),
            screen: (screen.work.x, screen.work.y),
        })
    });
    if let Ok(mut book) = app.state::<AppState>().frames.lock() {
        if let Some(entry) = book.entries.iter_mut().find(|entry| entry.label == label) {
            entry.settled = settled;
        }
    }
}

/// A drag of this frame has ended. On another screen than before, it takes the size of the
/// frames already there: Windows only rescales it by the difference in scale, and one that
/// was opened smaller for lack of room would stay the odd one out. A frame whose size the
/// user has set by hand keeps it.
fn settle(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else { return };
    let Some(rect) = visible_rect(&window) else { return };
    let screens = screens(&window);
    let Some(screen) = screen_of(&screens, &rect) else { return };
    let (before, others) = {
        let state = app.state::<AppState>();
        let Ok(book) = state.frames.lock() else { return };
        let before = book.entry(label).and_then(|entry| entry.settled);
        let others = book.labels(None).into_iter().filter(|other| other != label);
        (before, others.collect::<Vec<_>>())
    };
    let Some(before) = before else { return };
    let scale = window.scale_factor().unwrap_or(screen.scale);
    let size = (rect.w / scale, rect.h / scale);
    if !same_size(size, before.size) || before.screen == (screen.work.x, screen.work.y) {
        return;
    }
    let neighbours: Vec<Rect> = others
        .iter()
        .filter_map(|other| app.get_webview_window(other))
        .filter_map(|other| visible_rect(&other))
        .collect();
    if let Some(size) = size_among(&screens, screen, &neighbours, &rect) {
        set_visible_rect(&window, &resized_under(&rect, size, cursor_position()));
    }
    remember_settled(app, label, &window);
}

/// Within what rounding to whole pixels, there and back between scales, can add up to.
fn same_size(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() <= 3.0 && (a.1 - b.1).abs() <= 3.0
}

/// The size of the newest frame on `screen` with the shape of `rect`, unless `rect` has it.
pub(crate) fn size_among(
    screens: &[Screen],
    screen: &Screen,
    others: &[Rect],
    rect: &Rect,
) -> Option<(f64, f64)> {
    let peer = others.iter().rev().find(|other| {
        same_shape(other, rect.w / rect.h)
            && screen_of(screens, other).is_some_and(|its| its.work == screen.work)
    })?;
    let size = (peer.w, peer.h);
    ((size.0 - rect.w).abs() > 1.0 || (size.1 - rect.h).abs() > 1.0).then_some(size)
}

/// `rect` at another size, with the same point of it still under the pointer.
pub(crate) fn resized_under(rect: &Rect, (w, h): (f64, f64), pointer: (f64, f64)) -> Rect {
    let at_x = ((pointer.0 - rect.x) / rect.w).clamp(0.0, 1.0);
    let at_y = ((pointer.1 - rect.y) / rect.h).clamp(0.0, 1.0);
    Rect { x: rect.x + at_x * (rect.w - w), y: rect.y + at_y * (rect.h - h), w, h }
}

#[cfg(windows)]
fn cursor_position() -> (f64, f64) {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point) };
    (f64::from(point.x), f64::from(point.y))
}

#[cfg(not(windows))]
fn cursor_position() -> (f64, f64) {
    (0.0, 0.0)
}

/// Calls `settle` each time the user lets go of this frame. Windows says so with
/// WM_EXITSIZEMOVE, which tao does not pass on.
#[cfg(windows)]
fn settle_after_drags(window: &WebviewWindow) {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{WM_EXITSIZEMOVE, WM_NCDESTROY},
        },
    };
    const ID: usize = 0x5650_4652;

    unsafe extern "system" fn hear(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        label: usize,
    ) -> LRESULT {
        let result = DefSubclassProc(hwnd, message, wparam, lparam);
        match message {
            WM_EXITSIZEMOVE => {
                let label = (*(label as *const String)).clone();
                // On a later turn of the event loop: a rescale from the drag may be pending.
                thread::spawn(move || on_main_thread(move |app| settle(app, &label)));
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(hear), id);
                drop(Box::from_raw(label as *mut String));
            }
            _ => {}
        }
        result
    }

    if let Ok(hwnd) = window.hwnd() {
        let label = Box::into_raw(Box::new(window.label().to_string()));
        unsafe {
            if SetWindowSubclass(hwnd.0 as HWND, Some(hear), ID, label as usize) == 0 {
                drop(Box::from_raw(label));
            }
        }
    }
}

#[cfg(not(windows))]
fn settle_after_drags(_window: &WebviewWindow) {}

/// What the window visibly covers, in physical screen pixels. The outer rect is larger: an
/// undecorated window keeps an invisible resize border. None while minimized.
fn visible_rect(window: &WebviewWindow) -> Option<Rect> {
    if window_is_minimized(window) != Some(false) {
        return None;
    }
    let position = window.inner_position().ok()?;
    let size = window.inner_size().ok()?;
    Some(Rect {
        x: f64::from(position.x),
        y: f64::from(position.y),
        w: f64::from(size.width),
        h: f64::from(size.height),
    })
}

/// Position first, so a move onto a monitor of another scale (which rescales the window) is
/// over before the size is set; then position again, corrected for the invisible border.
fn set_visible_rect(window: &WebviewWindow, target: &Rect) {
    let place = |x: f64, y: f64| {
        let _ = window.set_position(Position::Physical(PhysicalPosition {
            x: x.round() as i32,
            y: y.round() as i32,
        }));
    };
    place(target.x, target.y);
    let _ = window.set_size(Size::Physical(PhysicalSize {
        width: target.w.round() as u32,
        height: target.h.round() as u32,
    }));
    if let (Ok(inner), Ok(outer)) = (window.inner_position(), window.outer_position()) {
        place(
            target.x - f64::from(inner.x - outer.x),
            target.y - f64::from(inner.y - outer.y),
        );
    }
}

/// Every monitor, the window's own first, then by distance from it.
fn screens(window: &WebviewWindow) -> Vec<Screen> {
    let to_screen = |monitor: &tauri::Monitor| {
        let work = monitor.work_area();
        Screen {
            work: Rect {
                x: f64::from(work.position.x),
                y: f64::from(work.position.y),
                w: f64::from(work.size.width),
                h: f64::from(work.size.height),
            },
            scale: monitor.scale_factor(),
        }
    };
    let mut screens: Vec<Screen> =
        window.available_monitors().unwrap_or_default().iter().map(to_screen).collect();
    if let Ok(Some(home)) = window.current_monitor() {
        let home = to_screen(&home);
        screens.sort_by(|a, b| a.work.gap_to(&home.work).total_cmp(&b.work.gap_to(&home.work)));
        screens.retain(|screen| *screen != home);
        screens.insert(0, home);
    }
    screens
}

/// The screen most of `rect` is on.
pub(crate) fn screen_of<'a>(screens: &'a [Screen], rect: &Rect) -> Option<&'a Screen> {
    screens.iter().max_by(|a, b| a.work.overlap(rect).total_cmp(&b.work.overlap(rect)))
}

fn same_shape(rect: &Rect, aspect: f64) -> bool {
    rect.h > 0.0 && ((rect.w / rect.h) / aspect - 1.0).abs() < 0.03
}

/// A monitor's work area and its display scale (1.25 = 125%).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Screen {
    pub(crate) work: Rect,
    pub(crate) scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

impl Rect {
    pub(crate) fn right(&self) -> f64 {
        self.x + self.w
    }

    pub(crate) fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub(crate) fn overlap(&self, other: &Rect) -> f64 {
        let w = self.right().min(other.right()) - self.x.max(other.x);
        let h = self.bottom().min(other.bottom()) - self.y.max(other.y);
        w.max(0.0) * h.max(0.0)
    }

    /// Distance between the nearest edges; 0 when they touch or overlap.
    fn gap_to(&self, other: &Rect) -> f64 {
        let dx = (other.x - self.right()).max(self.x - other.right()).max(0.0);
        let dy = (other.y - self.bottom()).max(self.y - other.bottom()).max(0.0);
        dx.hypot(dy)
    }
}

/// Where a new frame opens: beside the player and beside the frames already out, covering
/// neither, so frames land next to each other ready to compare.
///
/// A frame of the same shape as the last one takes that one's size — two stills are only
/// comparable at the same size — even if that means another monitor. Same size is meant as
/// Windows scales it: a 125% screen's 1250 px are 1000 on a 100% one, and dragging a frame
/// from one to the other then makes it match. (At equal pixels it grew 1.25x on the way
/// back, larger than the frames it had been sized after.) Otherwise it opens at up to a
/// third of the screen, shrinking to stay on the player's monitor. With no free spot
/// anywhere it goes where it covers least.
pub(crate) fn place_frame(
    player: Option<Rect>,
    screens: &[Screen],
    taken: &[Rect],
    natural: (f64, f64),
) -> Option<Rect> {
    const SCREEN_SHARE: f64 = 0.34;
    const SHRINK: [f64; 4] = [1.0, 0.85, 0.7, 0.55];

    let home = &screens.first()?.work;
    let aspect = natural.0 / natural.1;
    let default_size = |work: &Rect| {
        let fit = (work.w * SCREEN_SHARE / natural.0)
            .min(work.h * SCREEN_SHARE / natural.1)
            .min(1.0);
        (natural.0 * fit, natural.1 * fit)
    };
    let last = taken.last().filter(|last| same_shape(last, aspect));
    let last_size = |screen: &Screen| {
        let last = last?;
        let by = screen.scale / screen_of(screens, last)?.scale;
        Some((last.w * by, last.h * by))
    };

    let mut obstacles = taken.to_vec();
    obstacles.extend(player);
    let anchor = player.unwrap_or(*home);

    for screen in screens {
        let Some(size) = last_size(screen) else { break };
        if let Some((covered, rect)) = best_spot(&screen.work, &obstacles, &anchor, size) {
            if covered <= 0.0 {
                return Some(rect);
            }
        }
    }
    for Screen { work, .. } in screens {
        let (w, h) = default_size(work);
        for shrink in SHRINK {
            if let Some((covered, rect)) =
                best_spot(work, &obstacles, &anchor, (w * shrink, h * shrink))
            {
                if covered <= 0.0 {
                    return Some(rect);
                }
            }
        }
    }
    screens
        .iter()
        .filter_map(|screen| {
            let size = last_size(screen).unwrap_or_else(|| default_size(&screen.work));
            best_spot(&screen.work, &obstacles, &anchor, size)
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, rect)| rect)
}

/// The spot in `work` that covers the obstacles least, nearest `anchor` among equals, with
/// the area it covers. Only spots flush with something — the work area's edges or an
/// obstacle's — are tried, which is what makes the frames line up. None if it cannot fit.
fn best_spot(
    work: &Rect,
    obstacles: &[Rect],
    anchor: &Rect,
    (w, h): (f64, f64),
) -> Option<(f64, Rect)> {
    const GAP: f64 = 8.0;
    /// So frames that must overlap still show their edges.
    const CASCADE: f64 = 36.0;

    let (max_x, max_y) = (work.right() - w, work.bottom() - h);
    if max_x < work.x || max_y < work.y {
        return None;
    }
    let mut xs = vec![work.x + GAP, max_x - GAP];
    let mut ys = vec![work.y + GAP, max_y - GAP];
    for other in obstacles {
        xs.extend([other.right() + GAP, other.x - GAP - w, other.x, other.x + CASCADE]);
        ys.extend([other.bottom() + GAP, other.y - GAP - h, other.y, other.y + CASCADE]);
    }
    let mut best: Option<(f64, f64, Rect)> = None;
    for &x in &xs {
        for &y in &ys {
            let rect = Rect { x, y, w, h };
            if x < work.x || x > max_x || y < work.y || y > max_y {
                continue;
            }
            // Never squarely on another window's corner, where one would hide the other.
            let hides = |other: &Rect| {
                (x - other.x).abs() < CASCADE / 2.0 && (y - other.y).abs() < CASCADE / 2.0
            };
            if obstacles.iter().any(hides) {
                continue;
            }
            let covered: f64 = obstacles.iter().map(|other| rect.overlap(other)).sum();
            // Nearest the player; then right of it before left, and level with its top.
            let distance = rect.gap_to(anchor)
                + 0.01 * ((x - anchor.right()).abs() + (y - anchor.y).abs());
            let better = best.as_ref().is_none_or(|(best_covered, best_distance, _)| {
                covered < best_covered - 1.0
                    || ((covered - best_covered).abs() <= 1.0 && distance < *best_distance)
            });
            if better {
                best = Some((covered, distance, rect));
            }
        }
    }
    // Under a pixel's worth of overlap is float noise.
    best.map(|(covered, _, rect)| (if covered < 1.0 { 0.0 } else { covered }, rect))
}

// ==============================
// What a frame window asks for
// ==============================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrameInfo {
    path: String,
    name: String,
    file_name: String,
    /// The video it came from, and the player window it was popped out of.
    source: String,
    owner: String,
}

#[tauri::command]
pub(crate) fn frame_info(
    state: tauri::State<'_, AppState>,
    window: WebviewWindow,
) -> Option<FrameInfo> {
    let book = state.frames.lock().ok()?;
    let entry = book.entry(window.label())?;
    Some(FrameInfo {
        path: entry.path.as_ref()?.to_string_lossy().to_string(),
        name: entry.picture.name.clone(),
        file_name: entry.picture.file_name.clone(),
        source: entry.picture.source.to_string_lossy().to_string(),
        owner: entry.owner.clone(),
    })
}

/// The handle of the window labelled `label`, for a background thread: only the main thread
/// may look a window up (see `APP`), and it must not be the one waiting here.
#[cfg(windows)]
fn native_handle(label: String) -> Option<isize> {
    let (answer, answered) = std::sync::mpsc::channel();
    on_main_thread(move |app| {
        let window = app.get_webview_window(&label);
        let _ = answer.send(window.and_then(|window| Some(window.hwnd().ok()?.0 as isize)));
    });
    answered.recv().ok()?
}

#[cfg(not(windows))]
fn native_handle(_label: String) -> Option<isize> {
    Some(0)
}

/// Copy this frame, full size. The file is read by label, so a page can only copy its own.
#[tauri::command]
pub(crate) async fn frame_copy(label: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = APP.get().ok_or("The app is still starting")?;
        let path = app
            .state::<AppState>()
            .frames
            .lock()
            .ok()
            .and_then(|book| book.entry(&label)?.path.clone())
            .ok_or("This frame is gone")?;
        let png = fs::read(path).map_err(|error| format!("Failed to read the frame: {error}"))?;
        clipboard::copy_png(native_handle(label).ok_or("This frame is gone")?, &png)
    })
    .await
    .map_err(|error| format!("Copy did not finish: {error}"))?
}

#[tauri::command]
pub(crate) fn frames_on_top(app: AppHandle) -> bool {
    load_settings(&app).frames_pinned.unwrap_or(false)
}

/// One choice for all frames, remembered — as in clipboard-manager-tauri.
#[tauri::command]
pub(crate) fn frames_toggle_on_top(app: AppHandle, window: WebviewWindow) -> Result<bool, String> {
    let on_top = update_settings(&app, |settings| {
        let on_top = !settings.frames_pinned.unwrap_or(false);
        settings.frames_pinned = Some(on_top);
        Ok(on_top)
    })?;
    // tao activates a window whose flags change, so the one that was clicked goes last.
    for label in all_labels(&app, None) {
        if label != window.label() {
            if let Some(frame) = app.get_webview_window(&label) {
                let _ = frame.set_always_on_top(on_top);
            }
        }
    }
    let _ = window.set_always_on_top(on_top);
    Ok(on_top)
}

// ==============================
// Minimize / restore / close
// ==============================

/// Minimize this one frame.
#[tauri::command]
pub(crate) fn frame_minimize(app: AppHandle, window: WebviewWindow) {
    show_window(&window, SW_MINIMIZE);
    broadcast(&app);
}

/// Put every frame away, or — once none is on screen — bring them all back.
#[tauri::command]
pub(crate) fn frames_toggle_minimized(app: AppHandle) {
    let frames: Vec<WebviewWindow> = all_labels(&app, None)
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .collect();
    let any_visible = frames.iter().any(|frame| window_is_minimized(frame) == Some(false));
    for frame in &frames {
        if !any_visible {
            raise_without_focus(frame);
        } else if window_is_minimized(frame) == Some(false) {
            show_window(frame, SW_SHOWMINNOACTIVE);
        }
    }
    broadcast(&app);
}

#[tauri::command]
pub(crate) fn frames_close_all(app: AppHandle) {
    close_frames(&app, None);
    broadcast(&app);
}

fn close_frames(app: &AppHandle, owner: Option<&str>) {
    for label in all_labels(app, owner) {
        match app.get_webview_window(&label) {
            // `forget` clears its slot once the window is really gone.
            Some(frame) => {
                let _ = frame.close();
            }
            // Claimed but not built yet: with no slot, it never will be.
            None => discard(app, &label),
        }
    }
}

/// A window of the app is gone. A frame gives up its slot and file; a player window takes
/// the frames popped out of it along.
pub(crate) fn forget(app: &AppHandle, label: &str) {
    if is_frame_label(label) {
        discard(app, label);
    } else {
        close_frames(app, Some(label));
    }
    broadcast(app);
}

const SW_SHOWNOACTIVATE: i32 = 4;
const SW_MINIMIZE: i32 = 6;
const SW_SHOWMINNOACTIVE: i32 = 7;

/// Straight to Windows, not through tao, for two reasons: tao's minimize and restore always
/// move the focus, and its cached minimized flag goes stale after a taskbar restore, which
/// would turn the next `minimize()` into a no-op.
#[cfg(windows)]
fn show_window(window: &WebviewWindow, command: i32) {
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(hwnd: isize, command: i32) -> i32;
    }
    if let Ok(hwnd) = window.hwnd() {
        unsafe { ShowWindow(hwnd.0 as isize, command) };
    }
}

#[cfg(not(windows))]
fn show_window(window: &WebviewWindow, command: i32) {
    let _ = if command == SW_SHOWNOACTIVATE { window.unminimize() } else { window.minimize() };
}

/// The player window `owner` got the focus: its frames come forward with it, the way they
/// lay over each other. Minimized ones stay away.
pub(crate) fn raise_with_player(app: &AppHandle, owner: &str) {
    let Some(player) = app.get_webview_window(owner) else { return };
    let frames: Vec<WebviewWindow> = all_labels(app, Some(owner))
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter(|frame| window_is_minimized(frame) == Some(false) && frame.is_visible().unwrap_or(false))
        .collect();
    if frames.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetTopWindow, GetWindow, GW_HWNDNEXT,
        };
        let handle = |window: &WebviewWindow| window.hwnd().map(|hwnd| hwnd.0 as isize).unwrap_or(0);
        // The focus may have moved on since, and Windows raises nothing for a background app.
        if unsafe { GetForegroundWindow() } as isize != handle(&player) {
            return;
        }
        // Front to back, then raised from the back, so that they keep their order.
        let mut order: Vec<&WebviewWindow> = Vec::new();
        let mut next = unsafe { GetTopWindow(std::ptr::null_mut()) };
        while !next.is_null() && order.len() < frames.len() {
            order.extend(frames.iter().find(|frame| handle(frame) == next as isize));
            next = unsafe { GetWindow(next, GW_HWNDNEXT) };
        }
        for frame in order.iter().rev() {
            raise_without_focus(frame);
        }
    }
    #[cfg(not(windows))]
    let _ = player;
}

/// Restore a frame if it is minimized and bring it above its neighbours, leaving the focus
/// where it is.
fn raise_without_focus(window: &WebviewWindow) {
    if window_is_minimized(window) == Some(true) {
        show_window(window, SW_SHOWNOACTIVATE);
    }
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn SetWindowPos(
                hwnd: isize,
                after: isize,
                x: i32,
                y: i32,
                w: i32,
                h: i32,
                flags: u32,
            ) -> i32;
        }
        const HWND_TOP: isize = 0;
        const NOSIZE_NOMOVE_NOACTIVATE: u32 = 0x0001 | 0x0002 | 0x0010;
        if let Ok(hwnd) = window.hwnd() {
            unsafe {
                SetWindowPos(hwnd.0 as isize, HWND_TOP, 0, 0, 0, 0, NOSIZE_NOMOVE_NOACTIVATE)
            };
        }
    }
}
