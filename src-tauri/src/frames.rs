//! Popped-out frames: single stills of a playing video, each in its own floating window,
//! for looking at one closely or holding several side by side.
//!
//! The windows are shaped after the floating image windows of clipboard-manager-tauri and
//! super-image-viewer (undecorated, on top, edge-drag, wheel zoom, close with their owner),
//! with one deliberate difference: a frame window never takes the focus when it opens.
//! Picking frames is step, pop, step, pop — the keys have to stay with the player.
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
        &work_areas(&owner),
        &taken,
        (f64::from(picture.width.max(1)), f64::from(picture.height.max(1))),
    )
    .ok_or("No monitor to open the frame on")?;

    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App("frame-view.html".into()))
        .title(format!("{} \u{2014} {}", picture.name, picture.file_name))
        .decorations(false)
        .resizable(true)
        .shadow(true)
        .always_on_top(load_settings(app).frames_on_top.unwrap_or(true))
        .background_color(tauri::utils::config::Color(11, 11, 11, 255))
        // Hidden until it is where it belongs, and shown without activating it.
        .visible(false)
        .focused(false)
        .build()
        .map_err(|error| format!("Failed to create the frame window: {error}"))?;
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
    }
}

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

/// Every monitor's work area, the player's own monitor first, then by distance from it.
fn work_areas(owner: &WebviewWindow) -> Vec<Rect> {
    let to_rect = |monitor: &tauri::Monitor| {
        let work = monitor.work_area();
        Rect {
            x: f64::from(work.position.x),
            y: f64::from(work.position.y),
            w: f64::from(work.size.width),
            h: f64::from(work.size.height),
        }
    };
    let mut areas: Vec<Rect> =
        owner.available_monitors().unwrap_or_default().iter().map(to_rect).collect();
    if let Ok(Some(home)) = owner.current_monitor() {
        let home = to_rect(&home);
        areas.sort_by(|a, b| a.gap_to(&home).total_cmp(&b.gap_to(&home)));
        areas.retain(|area| *area != home);
        areas.insert(0, home);
    }
    areas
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
/// comparable at the same size — even if that means another monitor. Otherwise it opens at
/// up to a third of the screen, shrinking to stay on the player's monitor. With no free spot
/// anywhere it goes where it covers least.
pub(crate) fn place_frame(
    player: Option<Rect>,
    works: &[Rect],
    taken: &[Rect],
    natural: (f64, f64),
) -> Option<Rect> {
    const SCREEN_SHARE: f64 = 0.34;
    const SHRINK: [f64; 4] = [1.0, 0.85, 0.7, 0.55];

    let home = works.first()?;
    let aspect = natural.0 / natural.1;
    let default_size = |work: &Rect| {
        let fit = (work.w * SCREEN_SHARE / natural.0)
            .min(work.h * SCREEN_SHARE / natural.1)
            .min(1.0);
        (natural.0 * fit, natural.1 * fit)
    };
    let last_size = taken
        .last()
        .filter(|last| last.h > 0.0 && ((last.w / last.h) / aspect - 1.0).abs() < 0.03)
        .map(|last| (last.w, last.h));

    let mut obstacles = taken.to_vec();
    obstacles.extend(player);
    let anchor = player.unwrap_or(*home);

    if let Some(size) = last_size {
        for work in works {
            if let Some((covered, rect)) = best_spot(work, &obstacles, &anchor, size) {
                if covered <= 0.0 {
                    return Some(rect);
                }
            }
        }
    }
    for work in works {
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
    works
        .iter()
        .filter_map(|work| {
            best_spot(work, &obstacles, &anchor, last_size.unwrap_or_else(|| default_size(work)))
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
    })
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
        clipboard::copy_png(&png)
    })
    .await
    .map_err(|error| format!("Copy did not finish: {error}"))?
}

#[tauri::command]
pub(crate) fn frames_on_top(app: AppHandle) -> bool {
    load_settings(&app).frames_on_top.unwrap_or(true)
}

/// One choice for all frames, remembered — as in clipboard-manager-tauri.
#[tauri::command]
pub(crate) fn frames_toggle_on_top(app: AppHandle, window: WebviewWindow) -> Result<bool, String> {
    let mut settings = load_settings(&app);
    let on_top = !settings.frames_on_top.unwrap_or(true);
    settings.frames_on_top = Some(on_top);
    save_settings(&app, &settings)?;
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
            show_window(frame, SW_SHOWNOACTIVATE);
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
