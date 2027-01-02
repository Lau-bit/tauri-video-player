use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, WebviewWindowBuilder};

mod clipboard;
mod frames;
mod media_list;
mod recent;
mod settings_file;
mod shared_style;
mod view_log;
#[cfg(test)]
mod tests;

const VIDEO_EXTS: &[&str] = &[
    "mp4", "webm", "mov", "mkv", "avi", "flv", "m4v", "wmv", "ts", "mpg", "mpeg", "3gp",
];
const FOLDER_CACHE_TTL: Duration = Duration::from_secs(60);
/// A shell-driven double-click (`cmd /C start` from another app) arrives as two launches
/// ~40 ms apart. Windows' own double-click threshold is 500 ms; the rest is margin for the
/// shell's per-process spawn latency. Without this, one double-click opened two windows.
const EXTERNAL_OPEN_DEDUPE_WINDOW: Duration = Duration::from_millis(750);
const MINIMIZE_POLL_INTERVAL: Duration = Duration::from_millis(400);

/// The app handle, for threads of our own. **A background thread must never clone or
/// drop an `AppHandle`, `WebviewWindow` or `Webview`** — not even via
/// `get_webview_window`, `webview_windows` or `emit_to`, which clone them internally.
///
/// Every one of those holds tauri-runtime-wry's `Context`, which holds tao's
/// `EventLoopWindowTarget`, whose `runner_shared` is an **`Rc`** (non-atomic refcount;
/// still `Rc` in tao 0.37.1). `Context` is `unsafe impl Send + Sync`, so the compiler lets
/// it cross threads, and a clone or drop off the main thread races the main thread's own.
/// A lost update either wraps the count — Rc's overflow check is `ud2`, i.e.
/// STATUS_ILLEGAL_INSTRUCTION (c000001d) — or frees the event-loop runner early, i.e. an
/// access violation (c0000005) inside tao's event loop. Both are in the crash dumps of
/// 2026-11-02, 12-05 and 12-07: the window just vanished, usually with several windows
/// open and being minimized/maximized (each WM_SIZE makes the main thread clone it too).
/// The clones came from a per-window minimize poller calling `get_webview_window` at
/// 2.5 Hz for the window's whole life.
///
/// So: set once, on the main thread; a background thread only ever *borrows* it to call
/// `run_on_main_thread` (which merely posts to the event-loop proxy) and does every
/// window/webview operation inside the closure it posts.
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Post `f` to the main thread with the app handle. Safe to call from any thread. Before
/// `setup` has run there is no handle yet, and `f` is dropped.
fn on_main_thread(f: impl FnOnce(&AppHandle) + Send + 'static) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || {
            if let Some(app) = APP.get() {
                f(app);
            }
        });
    }
}

#[derive(Clone)]
struct FolderCacheEntry {
    created_at: Instant,
    modified: Option<SystemTime>,
    files: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    auto_switch: Option<bool>,
    autoplay_switched: Option<bool>,
    /// Popped-out frames stay above other windows. Off unless turned on. It was on by default
    /// under the name `framesOnTop`; that old value is left unread on purpose.
    frames_pinned: Option<bool>,
}

/// A window waiting to be built by `drain_open_requests`.
enum WindowRequest {
    /// An external open: a second launch, with the file it was given.
    Player(Option<String>),
    /// A popped-out frame, by the label of its claimed slot.
    Frame(String),
}

/// Everything below that is per-window is keyed by window label. Every player window runs
/// in this one process, so anything held app-wide is shared by all of them: one transcode
/// slot meant starting a transcode in one window killed another's, and closing any window
/// deleted every window's temp files.
#[derive(Default)]
struct AppState {
    folder_cache: Mutex<HashMap<PathBuf, FolderCacheEntry>>,
    /// The running ffmpeg transcode of each window.
    transcodes: Mutex<HashMap<String, TranscodeJob>>,
    transcode_counter: AtomicU64,
    /// Transcoded temp files of each window, deleted when that window goes away.
    temp_files: Mutex<HashMap<String, HashSet<PathBuf>>>,
    /// Which windows can take an external open, and what each is waiting to open.
    windows: Mutex<WindowBook>,
    /// External opens and popped-out frames not yet turned into a window.
    open_requests: Mutex<VecDeque<WindowRequest>>,
    /// The popped-out frame windows (see `frames`).
    frames: Mutex<frames::FrameBook>,
    /// Set at the end of `setup`. Until then the main window's own webview may still be
    /// under construction, and a build now would nest inside it (see `request_open`).
    ready_for_windows: AtomicBool,
    /// Held while the drain builds windows, so a drain dispatched from inside a build's
    /// nested message pump bounces instead of starting a second build inside the first.
    building_window: AtomicBool,
    window_counter: AtomicUsize,
    /// The last external open and when, to collapse a double launch of one file.
    last_external_open: Mutex<Option<(String, Instant)>>,
    /// Last maximized state broadcast to each window, so a drag-resize does not emit on
    /// every frame.
    last_maximized: Mutex<HashMap<String, bool>>,
    /// Last minimized state broadcast to each window. Touched only on the main thread.
    last_minimized: Mutex<HashMap<String, bool>>,
    /// Windows that were maximized when they went fullscreen, to re-maximize on the way out
    /// (see `window_toggle_fullscreen`).
    fullscreen_from_maximized: Mutex<HashSet<String>>,
    /// The running ffprobe frame-table probe of each window (see `probe_frames`).
    frame_probes: Mutex<HashMap<String, FrameProbeJob>>,
    frame_probe_counter: AtomicU64,
}

struct FrameProbeJob {
    id: u64,
    child: Child,
}

struct TranscodeJob {
    /// Tells a transcode whether the job in its window's slot is still its own, or was
    /// cancelled and possibly replaced by a newer one.
    id: u64,
    child: Child,
}

#[derive(Default)]
struct WindowBook {
    /// A file a window should open that its page has not taken yet.
    pending: HashMap<String, String>,
    /// Windows whose page has registered its `video-open-file` listener. Before that a
    /// file can only be parked in `pending`; emitting would go nowhere.
    ready: HashSet<String>,
    /// Windows that have, or are about to get, a video. An external open never lands in
    /// one of these — replacing what a window shows is what it used to do, and what
    /// opening a second file must not do.
    occupied: HashSet<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscodeResult {
    success: bool,
    output_path: Option<String>,
    cancelled: bool,
    error: Option<String>,
}

/// Whether the window is minimized, asked of Windows rather than of Tauri.
///
/// `WebviewWindow::is_minimized()` reports tao's own cached flag, and an external restore
/// does not update it: measured with the window genuinely restored and visible
/// (`IsIconic` false, `IsWindowVisible` true), Tauri still answered `true` indefinitely.
/// Anything minimized by the app and restored from the taskbar or Alt-Tab therefore
/// looked minimized forever. `IsIconic` is the state Windows itself keeps.
#[cfg(windows)]
fn window_is_minimized(window: &WebviewWindow) -> Option<bool> {
    #[link(name = "user32")]
    extern "system" {
        fn IsIconic(hwnd: isize) -> i32;
    }
    let hwnd = window.hwnd().ok()?;
    Some(unsafe { IsIconic(hwnd.0 as isize) } != 0)
}

#[cfg(not(windows))]
fn window_is_minimized(window: &WebviewWindow) -> Option<bool> {
    window.is_minimized().ok()
}

fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| VIDEO_EXTS.iter().any(|candidate| candidate.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
}

fn first_video_arg<I>(args: I, cwd: Option<&Path>) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    args.into_iter()
        .map(|arg| {
            let arg = arg.trim_matches('"');
            let path = arg
                .strip_prefix("file:///")
                .map(|path| path.replace('/', "\\"))
                .or_else(|| arg.strip_prefix("file://").map(|path| path.replace('/', "\\")))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(arg));
            if path.is_relative() {
                cwd.map(|cwd| cwd.join(&path)).unwrap_or(path)
            } else {
                path
            }
        })
        .find(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('-'))
                && path.exists()
                && is_video_path(path)
        })
}

fn initial_file_arg() -> Option<PathBuf> {
    first_video_arg(std::env::args().skip(1), None)
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Failed to resolve app data directory: {error}"))?
        .join("settings.json"))
}

fn load_settings(app: &AppHandle) -> Settings {
    settings_path(app).map(|path| settings_file::load(&path)).unwrap_or_default()
}

fn update_settings<R>(
    app: &AppHandle,
    change: impl FnOnce(&mut Settings) -> Result<R, String>,
) -> Result<R, String> {
    settings_file::update(&settings_path(app)?, change)
}

fn fourcc_name(code: &str) -> &str {
    match code {
        "avc1" | "avc2" | "avc3" | "avc4" => "H.264",
        "hev1" | "hvc1" => "H.265/HEVC",
        "dvhe" | "dvh1" => "Dolby Vision (HEVC)",
        "dav1" => "Dolby Vision (AV1)",
        "av01" => "AV1",
        "vp08" => "VP8",
        "vp09" => "VP9",
        "mp4v" => "MPEG-4 Part 2",
        "vc-1" | "ovc1" => "VC-1 (WMV)",
        "mjp2" | "mjpg" => "Motion JPEG",
        "mp4a" => "AAC",
        "ac-3" | "ac3 " => "AC-3 (Dolby Digital)",
        "ec-3" => "E-AC-3 (Dolby Digital Plus)",
        "dtsc" => "DTS",
        "dtse" => "DTS Express",
        "dtsh" => "DTS-HD MA",
        "dtsl" => "DTS-HD",
        "alac" => "Apple Lossless (ALAC)",
        "Opus" | "opus" => "Opus",
        "fLaC" | "flac" => "FLAC",
        ".mp3" | "mp3 " => "MP3",
        "lpcm" | "sowt" | "twos" => "PCM",
        "samr" => "AMR",
        other => other,
    }
}

fn read_u32_be(data: &[u8], offset: usize) -> Option<u64> {
    Some(u32::from_be_bytes(data.get(offset..offset + 4)?.try_into().ok()?) as u64)
}

fn read_u64_be(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(offset..offset + 8)?.try_into().ok()?))
}

/// Walks the MP4/MOV box tree collecting sample-entry fourccs.
///
/// Every offset step here is saturating on purpose. Box sizes are attacker-shaped data
/// read straight off disk: a 64-bit extended size of `u64::MAX` used to make
/// `offset + size` overflow, which is a **panic** under the debug profile's overflow
/// checks. This runs on the main thread across a non-unwinding FFI boundary, so that
/// panic aborted the whole process — opening one corrupt file killed the player
/// (`STATUS_STACK_BUFFER_OVERRUN`). Saturating instead clamps the walk to `end` and the
/// loop terminates normally with whatever it managed to parse.
fn walk_boxes(data: &[u8], start: usize, end: usize, fourccs: &mut HashSet<String>) {
    let mut offset = start;
    while offset.saturating_add(8) <= end {
        let mut size = match read_u32_be(data, offset) {
            Some(size) => size,
            None => break,
        };
        let box_type = match data.get(offset + 4..offset + 8) {
            Some(value) => String::from_utf8_lossy(value).to_string(),
            None => break,
        };
        let mut header_len = 8usize;
        if size == 1 {
            if offset.saturating_add(16) > end {
                break;
            }
            size = match read_u64_be(data, offset + 8) {
                Some(size) => size,
                None => break,
            };
            header_len = 16;
        } else if size == 0 {
            size = (end - offset) as u64;
        }
        if size < 8 {
            break;
        }
        let step = usize::try_from(size).unwrap_or(usize::MAX);
        let box_end = offset.saturating_add(step).min(end);
        if matches!(box_type.as_str(), "moov" | "trak" | "mdia" | "minf" | "stbl") {
            walk_boxes(data, offset.saturating_add(header_len), box_end, fourccs);
        } else if box_type == "stsd" {
            let mut entry_offset = offset.saturating_add(header_len).saturating_add(8);
            while entry_offset.saturating_add(8) <= box_end {
                let entry_size = match read_u32_be(data, entry_offset) {
                    Some(size) if size >= 8 => size as usize,
                    _ => break,
                };
                if let Some(bytes) = data.get(entry_offset + 4..entry_offset + 8) {
                    if bytes.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
                        fourccs.insert(String::from_utf8_lossy(bytes).to_string());
                    }
                }
                entry_offset = entry_offset.saturating_add(entry_size);
            }
        }
        // A size of 0 after saturation would spin forever; every path above guarantees
        // size >= 8, so this always advances.
        offset = offset.saturating_add(step);
    }
}

fn mp4_codec_info(file_path: &Path) -> Option<Vec<String>> {
    let mut file = fs::File::open(file_path).ok()?;
    let file_size = file.metadata().ok()?.len();
    if file_size < 8 {
        return None;
    }

    let mut probe = [0u8; 12];
    file.read_exact(&mut probe[..(file_size.min(12) as usize)]).ok()?;
    let first_type = std::str::from_utf8(probe.get(4..8)?).ok()?;
    if !matches!(first_type, "ftyp" | "moov" | "mdat" | "free" | "skip" | "wide" | "pnot") {
        return None;
    }

    let mut pos = 0u64;
    let mut moov_offset = None;
    let mut moov_size = 0u64;
    while pos < file_size {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut header = [0u8; 16];
        let read = file.read(&mut header).ok()?;
        if read < 8 {
            break;
        }
        let mut box_size = u32::from_be_bytes(header[0..4].try_into().ok()?) as u64;
        let box_type = std::str::from_utf8(&header[4..8]).ok()?;
        if box_size == 1 {
            if read < 16 {
                break;
            }
            box_size = u64::from_be_bytes(header[8..16].try_into().ok()?);
        } else if box_size == 0 {
            box_size = file_size - pos;
        }
        if box_size < 8 {
            break;
        }
        if box_type == "moov" {
            moov_offset = Some(pos);
            moov_size = box_size;
            break;
        }
        // Saturating for the same reason as walk_boxes: a corrupt 64-bit box size
        // overflowed this and aborted the process. Saturating just ends the scan.
        pos = pos.saturating_add(box_size);
    }

    // Clamp to what the file actually holds as well as to the 8 MB ceiling — a corrupt
    // box can claim far more than it has, and read_exact on a short read fails outright.
    let moov_offset = moov_offset?;
    let available = file_size.saturating_sub(moov_offset);
    let read_size = moov_size.min(8 * 1024 * 1024).min(available) as usize;
    if read_size < 8 {
        return None;
    }
    let mut moov = vec![0u8; read_size];
    file.seek(SeekFrom::Start(moov_offset)).ok()?;
    file.read_exact(&mut moov).ok()?;

    let mut fourccs = HashSet::new();
    walk_boxes(&moov, 0, moov.len(), &mut fourccs);
    if fourccs.is_empty() {
        return None;
    }

    Some(
        fourccs
            .into_iter()
            .map(|code| fourcc_name(&code).to_string())
            .collect(),
    )
}

/// Stop ffmpeg's console window from flashing up on Windows. The app is a GUI
/// (`windows` subsystem) binary, so any spawned console process pops its own window
/// unless we ask Windows to create it without one.
#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window(_cmd: &mut Command) {}

/// Stops `label`'s transcode, if it has one. Kills and reaps under the lock: the
/// transcode notices its job is gone only once ffmpeg has really exited and let go of the
/// half-written output, so it can delete it — TerminateProcess returns before that.
fn kill_transcode(state: &AppState, label: &str) {
    let Ok(mut jobs) = state.transcodes.lock() else {
        return;
    };
    if let Some(mut job) = jobs.remove(label) {
        let _ = job.child.kill();
        let _ = job.child.wait();
    }
}

fn parse_timestamp(value: &str) -> Option<f64> {
    let mut parts = value.split(':');
    let hours = parts.next()?.parse::<f64>().ok()?;
    let minutes = parts.next()?.parse::<f64>().ok()?;
    let seconds = parts.next()?.parse::<f64>().ok()?;
    Some((hours * 3600.0) + (minutes * 60.0) + seconds)
}

fn parse_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let start = text.find(marker)? + marker.len();
    text.get(start..)?.split_whitespace().next()
}

// ==============================
// Frame table (precision seek)
// ==============================
// HTML5 media has no notion of frames: no frame rate, no frame count, no list of where
// frames sit. The precision seek layer needs all three, so ffprobe reads the video
// stream's packet timestamps — demux only, no decode (measured: 1,530 frames of a 219 MB
// screen recording in 0.25 s). Packets arrive in decode order, so B-frame streams come
// out shuffled; the table is sorted here. Packets ffprobe flags `D` (dropped by an edit
// list) are never presented and are left out.

/// More than this many frames (~18 h at 30 fps) and the table is not worth shipping to
/// the page; it falls back to a rate-based grid.
const MAX_FRAME_TABLE: usize = 2_000_000;

#[derive(Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
struct FrameTable {
    /// Presentation time of every frame in seconds, ascending, in ffprobe's timeline.
    pts: Vec<f64>,
    /// Indices into `pts` of the keyframes.
    keyframes: Vec<u32>,
    /// The stream's nominal rate (`r_frame_rate`), when ffprobe reports a sane one.
    nominal_fps: Option<f64>,
    /// `avg_frame_rate`, which differs from the nominal rate on variable-rate material.
    avg_fps: Option<f64>,
    cancelled: bool,
    error: Option<String>,
}

fn parse_rate(value: &str) -> Option<f64> {
    let (num, den) = value.split_once('/').unwrap_or((value, "1"));
    let num = num.trim().parse::<f64>().ok()?;
    let den = den.trim().parse::<f64>().ok()?;
    let rate = num / den;
    // ffprobe reports 0/0 or absurd values (90000/1 for some timebases) when it does not know.
    (rate.is_finite() && rate > 0.5 && rate <= 1000.0).then_some(rate)
}

/// Parses ffprobe's `-of compact` output: `packet|pts_time=…|flags=K__` and
/// `stream|r_frame_rate=…|avg_frame_rate=…` lines, in any order.
fn parse_frame_probe<I: Iterator<Item = String>>(lines: I) -> FrameTable {
    let mut frames: Vec<(f64, bool)> = Vec::new();
    let mut table = FrameTable::default();
    let mut too_many = false;
    for line in lines {
        let mut fields = line.trim().split('|');
        let section = fields.next().unwrap_or("");
        let mut pts = None;
        let mut flags = "";
        for field in fields {
            let Some((key, value)) = field.split_once('=') else { continue };
            match key {
                "pts_time" => pts = value.parse::<f64>().ok().filter(|t| t.is_finite()),
                "flags" => flags = value,
                "r_frame_rate" => table.nominal_fps = parse_rate(value),
                "avg_frame_rate" => table.avg_fps = parse_rate(value),
                _ => {}
            }
        }
        if section != "packet" || too_many || flags.contains('D') {
            continue;
        }
        if let Some(pts) = pts {
            if frames.len() >= MAX_FRAME_TABLE {
                too_many = true;
                frames = Vec::new();
                continue;
            }
            frames.push((pts, flags.contains('K')));
        }
    }
    frames.sort_by(|a, b| a.0.total_cmp(&b.0));
    // A duplicated timestamp is not a second frame the element can ever show.
    frames.dedup_by(|later, earlier| (later.0 - earlier.0).abs() < 1e-6);
    for (index, (pts, key)) in frames.into_iter().enumerate() {
        if key {
            table.keyframes.push(index as u32);
        }
        table.pts.push(pts);
    }
    table
}

/// Stops `label`'s frame probe, if it has one.
fn kill_frame_probe(state: &AppState, label: &str) {
    let Ok(mut probes) = state.frame_probes.lock() else {
        return;
    };
    if let Some(mut job) = probes.remove(label) {
        let _ = job.child.kill();
        let _ = job.child.wait();
    }
}

/// Async + spawn_blocking for the same reason as `transcode_file`: a long file takes
/// seconds to demux, and a sync command would hold every window's invoke queue meanwhile.
/// A newer probe from the same window (the next file) kills this one.
#[tauri::command]
async fn probe_frames(app: AppHandle, window: WebviewWindow, file_path: String) -> FrameTable {
    let label = window.label().to_string();
    tauri::async_runtime::spawn_blocking(move || probe_frames_blocking(&app, &label, &file_path))
        .await
        .unwrap_or_else(|error| FrameTable {
            error: Some(format!("Frame probe task failed: {error}")),
            ..FrameTable::default()
        })
}

fn probe_frames_blocking(app: &AppHandle, label: &str, file_path: &str) -> FrameTable {
    let state = app.state::<AppState>();
    kill_frame_probe(&state, label);
    let id = state.frame_probe_counter.fetch_add(1, Ordering::Relaxed) + 1;

    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=r_frame_rate,avg_frame_rate:packet=pts_time,flags",
            "-of",
            "compact",
            file_path,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    no_window(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return FrameTable {
                error: Some(format!("ffprobe unavailable: {error}")),
                ..FrameTable::default()
            }
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return FrameTable { error: Some("ffprobe gave no output".into()), ..FrameTable::default() };
    };
    match state.frame_probes.lock() {
        Ok(mut probes) => {
            probes.insert(label.to_string(), FrameProbeJob { id, child });
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return FrameTable { error: Some("Failed to lock probe state".into()), ..FrameTable::default() };
        }
    }

    // Reads until ffprobe exits — or is killed by a newer probe, which closes the pipe.
    let table = parse_frame_probe(BufReader::new(stdout).lines().map_while(Result::ok));

    let still_ours = match state.frame_probes.lock() {
        Ok(mut probes) => match probes.get(label) {
            Some(job) if job.id == id => {
                let mut job = probes.remove(label).expect("present");
                drop(probes);
                let _ = job.child.wait();
                true
            }
            _ => false,
        },
        Err(_) => false,
    };
    if !still_ours {
        return FrameTable { cancelled: true, ..FrameTable::default() };
    }
    if table.pts.is_empty() && table.nominal_fps.is_none() {
        return FrameTable { error: Some("ffprobe found no video frames".into()), ..table };
    }
    table
}

#[tauri::command]
fn get_folder_files(
    state: tauri::State<'_, AppState>,
    file_path: String,
) -> Result<Vec<String>, String> {
    let path = PathBuf::from(&file_path);
    let Some(dir) = path.parent().map(Path::to_path_buf) else {
        return Ok(vec![file_path]);
    };

    let modified = fs::metadata(&dir).and_then(|meta| meta.modified()).ok();
    if let Ok(cache) = state.folder_cache.lock() {
        if let Some(entry) = cache.get(&dir) {
            if entry.modified == modified && entry.created_at.elapsed() < FOLDER_CACHE_TTL {
                return Ok(entry.files.clone());
            }
        }
    }

    let mut files = fs::read_dir(&dir)
        .map_err(|error| format!("Failed to read folder: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_video_path(path))
        .filter_map(|path| {
            let modified = fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
            Some((path, modified))
        })
        .collect::<Vec<_>>();

    files.sort_by(|a, b| b.1.cmp(&a.1));
    let files = files
        .into_iter()
        .map(|(path, _)| path.to_string_lossy().to_string())
        .collect::<Vec<_>>();
    let files = if files.is_empty() { vec![file_path] } else { files };

    if let Ok(mut cache) = state.folder_cache.lock() {
        cache.insert(
            dir,
            FolderCacheEntry {
                created_at: Instant::now(),
                modified,
                files: files.clone(),
            },
        );
    }

    Ok(files)
}

#[tauri::command]
fn get_codec_info(file_path: String) -> Option<Vec<String>> {
    mp4_codec_info(Path::new(&file_path))
}

/// One discovered subtitle file: WebVTT text ready for a blob URL, plus a label.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SubtitleTrack {
    label: String,
    vtt: String,
}

/// `Clip.mp4` -> `Clip.srt`, `Clip.vtt`, `Clip.en.srt`, `Clip.forced.vtt`, …
///
/// Chromium demuxes no embedded subtitle track this player can reach: MKV subtitle
/// streams and MP4 `mov_text` both come back as zero `textTracks` (measured on both).
/// A sidecar file is the only subtitle source that can actually be rendered, so it is
/// the one we look for.
fn find_sidecar_subtitles(video_path: &Path) -> Vec<SubtitleTrack> {
    let Some(dir) = video_path.parent() else {
        return Vec::new();
    };
    let Some(stem) = video_path.file_stem().and_then(|stem| stem.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_lowercase();

    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let ext = path.extension()?.to_str()?.to_lowercase();
            if ext != "srt" && ext != "vtt" {
                return None;
            }
            let name = path.file_stem()?.to_str()?.to_lowercase();
            // Either exactly the video's name, or the video's name plus a language-ish
            // suffix (`Clip.en`, `Clip.forced`). Never a different video's subtitles.
            let suffix = if name == stem_lower {
                String::new()
            } else if let Some(rest) = name.strip_prefix(&format!("{stem_lower}.")) {
                rest.to_string()
            } else {
                return None;
            };
            Some((suffix, path))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));

    found
        .into_iter()
        .filter_map(|(suffix, path)| {
            let raw = fs::read_to_string(&path).ok().or_else(|| {
                // Subtitle files are frequently Latin-1; salvage them rather than
                // dropping the track entirely.
                fs::read(&path)
                    .ok()
                    .map(|bytes| bytes.iter().map(|&b| b as char).collect())
            })?;
            let is_vtt = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("vtt"));
            let vtt = if is_vtt { raw } else { srt_to_vtt(&raw) };
            let label = if suffix.is_empty() {
                "Subtitles".to_string()
            } else {
                suffix
            };
            Some(SubtitleTrack { label, vtt })
        })
        .collect()
}

/// SRT -> WebVTT. The two formats differ, for our purposes, in the header and in the
/// `,` vs `.` decimal separator on cue timings.
fn srt_to_vtt(srt: &str) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for line in srt.lines() {
        let trimmed = line.trim_start_matches('\u{feff}');
        if trimmed.contains("-->") {
            out.push_str(&trimmed.replace(',', "."));
        } else {
            out.push_str(trimmed);
        }
        out.push('\n');
    }
    out
}

#[tauri::command]
fn get_subtitles(file_path: String) -> Vec<SubtitleTrack> {
    find_sidecar_subtitles(Path::new(&file_path))
}

/// Queue an external open (a second launch, with or without a file) and schedule the drain
/// that places it. Building a window from here is the bug this exists to prevent.
///
/// The single-instance callback runs inside the plugin's WM_COPYDATA window procedure — on
/// the main thread, while the launching process sits blocked in a cross-process
/// SendMessageW — and `run_on_main_thread` runs its closure *inline* when the caller
/// already is the main thread. Building a webview there starts wry's nested message pump
/// inside whichever pump is already running (the main window's own creation during
/// startup, or the previous build), and the nested CreateCoreWebView2Controller never
/// completes: the app hangs for good (AppHangB1). Explorer opening several selected files
/// at once is exactly that burst. See memory note `tauri-single-instance-window-hang`.
fn request_open(app: &AppHandle, file: Option<String>) {
    let state = app.state::<AppState>();

    if let Some(path) = file.as_deref() {
        let Ok(mut last) = state.last_external_open.lock() else {
            return;
        };
        let repeat = last.as_ref().is_some_and(|(previous, at)| {
            previous == path && at.elapsed() < EXTERNAL_OPEN_DEDUPE_WINDOW
        });
        if repeat {
            return;
        }
        *last = Some((path.to_string(), Instant::now()));
    }

    match state.open_requests.lock() {
        Ok(mut requests) => requests.push_back(WindowRequest::Player(file)),
        Err(_) => return,
    }

    // Hop off this thread before reaching for the main one: from the window procedure
    // `run_on_main_thread` would run inline, and the launcher must be released promptly.
    // Through `APP`, not a cloned handle — see there. Before `setup` it is unset and this
    // does nothing, which is fine: `setup` drains the queue itself once it is ready.
    thread::spawn(|| on_main_thread(drain_open_requests));
}

/// Turn queued opens into windows on the main thread, strictly one build at a time.
/// Re-entrancy is the normal case: while a build is in flight its nested message pump
/// dispatches the drain posted for the next request, which has to bounce off the guard.
/// The loop picks that request up once the outer build has returned.
fn drain_open_requests(app: &AppHandle) {
    let state = app.state::<AppState>();
    if !state.ready_for_windows.load(Ordering::SeqCst) {
        return;
    }

    loop {
        if state.building_window.swap(true, Ordering::SeqCst) {
            return;
        }
        while let Some(request) = state
            .open_requests
            .lock()
            .ok()
            .and_then(|mut requests| requests.pop_front())
        {
            match request {
                WindowRequest::Player(file) => open_in_player_window(app, file),
                WindowRequest::Frame(label) => frames::create_frame_window(app, &label),
            }
        }
        state.building_window.store(false, Ordering::SeqCst);

        // A request queued between the last pop and releasing the guard was bounced by a
        // drain that still saw the guard set, and nothing else would come back for it.
        let drained = state
            .open_requests
            .lock()
            .map(|requests| requests.is_empty())
            .unwrap_or(true);
        if drained {
            return;
        }
    }
}

/// An external open goes to a window that is still empty (the app was started without a
/// file) if there is one, otherwise to a new window. Never to a window that already has a
/// video.
fn open_in_player_window(app: &AppHandle, file: Option<String>) {
    if let Some(label) = claim_empty_window(app, file.as_deref()) {
        surface_window(app, &label);
        return;
    }
    let _ = create_player_window(app, file);
}

fn claim_empty_window(app: &AppHandle, file: Option<&str>) -> Option<String> {
    let mut labels: Vec<String> = app
        .webview_windows()
        .into_keys()
        .filter(|label| !frames::is_frame_label(label))
        .collect();
    labels.sort();

    let state = app.state::<AppState>();
    let (label, emit_now) = {
        let mut book = state.windows.lock().ok()?;
        let label = labels
            .into_iter()
            .find(|label| !book.occupied.contains(label))?;
        let Some(path) = file else {
            return Some(label);
        };
        book.occupied.insert(label.clone());
        if book.ready.contains(&label) {
            (label, Some(path.to_string()))
        } else {
            book.pending.insert(label.clone(), path.to_string());
            (label, None)
        }
    };
    if let Some(path) = emit_now {
        let _ = app.emit_to(label.as_str(), "video-open-file", path);
    }
    Some(label)
}

fn surface_window(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.unminimize();
        let _ = window.show();
        bring_to_front(&window);
    }
}

/// Raise a window with a plain SetForegroundWindow — deliberately not tao's `set_focus`.
/// When Windows refuses the request, `set_focus` falls back to synthesizing a real Alt
/// keystroke, which lands in whatever app the user is actually typing in. Refused here
/// just means the taskbar button flashes. `let_running_instance_take_foreground` is what
/// makes the request succeed for a file opened from Explorer.
#[cfg(windows)]
fn bring_to_front(window: &WebviewWindow) {
    #[link(name = "user32")]
    extern "system" {
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }
    if let Ok(hwnd) = window.hwnd() {
        unsafe { SetForegroundWindow(hwnd.0 as isize) };
    }
}

#[cfg(not(windows))]
fn bring_to_front(window: &WebviewWindow) {
    let _ = window.set_focus();
}

/// A second launch is the process allowed to take the foreground — Explorer started it
/// from the user's double-click — but all it does is hand its file over and exit. The
/// window then appears in the running instance, which Windows refuses to raise. So pass
/// the right on before the handover. The single-instance plugin finds the running
/// instance by this same hidden window; in the first instance there is none, and this is
/// a no-op.
#[cfg(windows)]
fn let_running_instance_take_foreground(identifier: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
    }
    let wide = |text: String| {
        text.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let class_name = wide(format!("{identifier}-sic"));
    let window_name = wide(format!("{identifier}-siw"));
    unsafe {
        let hwnd = FindWindowW(class_name.as_ptr(), window_name.as_ptr());
        if hwnd == 0 {
            return;
        }
        let mut process_id = 0u32;
        GetWindowThreadProcessId(hwnd, &mut process_id);
        if process_id != 0 {
            AllowSetForegroundWindow(process_id);
        }
    }
}

#[cfg(not(windows))]
fn let_running_instance_take_foreground(_identifier: &str) {}

/// A new player window, built from the configured main window so every window looks and
/// behaves the same. It has no position, so Windows cascades it off the previous one.
fn create_player_window(app: &AppHandle, file: Option<String>) -> Result<(), String> {
    let state = app.state::<AppState>();
    let id = state.window_counter.fetch_add(1, Ordering::Relaxed) + 1;
    let label = format!("player-{id}");

    if let Some(path) = file {
        let mut book = state
            .windows
            .lock()
            .map_err(|_| "Failed to lock window state".to_string())?;
        book.occupied.insert(label.clone());
        book.pending.insert(label.clone(), path);
    }

    let mut config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or_else(|| "No window configuration found".to_string())?;
    config.label = label.clone();

    let built = WebviewWindowBuilder::from_config(app, &config)
        .and_then(|builder| builder.build())
        .map_err(|error| format!("Failed to create player window: {error}"));
    let window = match built {
        Ok(window) => window,
        Err(error) => {
            forget_window(app, &label);
            return Err(error);
        }
    };
    bring_to_front(&window);
    Ok(())
}

/// Drop everything held for a window that has gone away: its transcode, its temp files
/// and its bookkeeping.
fn forget_window(app: &AppHandle, label: &str) {
    let state = app.state::<AppState>();
    kill_transcode(&state, label);
    kill_frame_probe(&state, label);
    frames::forget(app, label);
    let paths = state
        .temp_files
        .lock()
        .ok()
        .and_then(|mut temp_files| temp_files.remove(label))
        .unwrap_or_default();
    for path in paths {
        let _ = fs::remove_file(path);
    }
    if let Ok(mut book) = state.windows.lock() {
        book.pending.remove(label);
        book.ready.remove(label);
        book.occupied.remove(label);
    }
    if let Ok(mut last_maximized) = state.last_maximized.lock() {
        last_maximized.remove(label);
    };
    if let Ok(mut last_minimized) = state.last_minimized.lock() {
        last_minimized.remove(label);
    };
    if let Ok(mut from_maximized) = state.fullscreen_from_maximized.lock() {
        from_maximized.remove(label);
    };
}

/// Minimized state has no event to hang off: WebView2 does not fire `visibilitychange`
/// for a minimize, and tao swallows the WM_SIZE that carries SIZE_MINIMIZED so
/// `WindowEvent::Resized` never arrives either (both measured — a taskbar minimize
/// produced no event of any kind). Without a signal, a window minimized by the app's own
/// button and restored from the taskbar stayed paused forever. So: poll it, cheaply, and
/// emit only on a change — to that window alone, since each one pauses on its own.
///
/// One ticker for the whole app. The thread only keeps time; the polling itself runs on
/// the main thread, because touching a window from here is what crashed the app (see
/// `APP`). It used to be a thread per window calling `get_webview_window` directly.
fn spawn_minimize_watcher() {
    thread::spawn(|| loop {
        thread::sleep(MINIMIZE_POLL_INTERVAL);
        on_main_thread(poll_minimized_windows);
    });
}

/// Main thread only.
fn poll_minimized_windows(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut frames_changed = false;
    for (label, window) in app.webview_windows() {
        let Some(is_minimized) = window_is_minimized(&window) else {
            continue;
        };
        let changed = state
            .last_minimized
            .lock()
            .map(|mut last| {
                last.insert(label.clone(), is_minimized).unwrap_or(false) != is_minimized
            })
            .unwrap_or(false);
        if changed && frames::is_frame_label(&label) {
            frames_changed = true;
        } else if changed {
            let _ = app.emit_to(label.as_str(), "window-minimize-changed", is_minimized);
        }
    }
    // A frame minimized or restored from the taskbar flips the player's minimize-all button.
    if frames_changed {
        frames::broadcast(app);
    }
}

/// The page announcing that its event listeners are attached. Returns the file this
/// window should open: one handed to it before its page existed, or — for the main
/// window only — this process's own command line.
///
/// This exists because the two are genuinely racy — `initialize_plugins` runs before
/// `setup` creates the window, so a second launch can land before the page exists at all.
#[tauri::command]
fn frontend_ready(state: tauri::State<'_, AppState>, window: WebviewWindow) -> Option<String> {
    let label = window.label();
    let pending = state.windows.lock().ok().and_then(|mut book| {
        book.ready.insert(label.to_string());
        book.pending.remove(label)
    });
    if pending.is_some() {
        return pending;
    }
    if label == "main" {
        initial_file_arg().map(|path| path.to_string_lossy().to_string())
    } else {
        None
    }
}

/// The page loaded a video by its own means (Open dialog, drag-drop), so the next file
/// opened from Explorer must get a window of its own rather than replace this one.
#[tauri::command]
fn mark_window_occupied(state: tauri::State<'_, AppState>, window: WebviewWindow) {
    if let Ok(mut book) = state.windows.lock() {
        book.occupied.insert(window.label().to_string());
    }
}

/// Where the Open dialog starts: the newest `Recordings MM-YYYY` folder under the user's
/// Videos\Recordings, else Recordings itself, else None (the dialog's own default).
/// Both the Videos known folder AND %USERPROFILE%\Videos are tried: on this machine the
/// known folder is redirected to D:\ while the recorder writes under C:\Users\<me>\Videos.
#[tauri::command]
fn default_open_dir(app: AppHandle) -> Option<String> {
    let path = app.path();
    let root = [path.video_dir().ok(), path.home_dir().ok().map(|home| home.join("Videos"))]
        .into_iter()
        .flatten()
        .map(|videos| videos.join("Recordings"))
        .find(|root| root.is_dir())?;
    newest_month_folder(&root)
        .or(Some(root))
        .map(|path| path.to_string_lossy().into_owned())
}

/// Newest by the month in the NAME, not by mtime: an old month's folder is touched
/// whenever a file is moved into it (measured: 06-2026 last written in September).
fn newest_month_folder(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (month, year) = name.strip_prefix("Recordings ")?.split_once('-')?;
            let month: u32 = month.parse().ok()?;
            let year: u32 = year.parse().ok()?;
            (1..=12).contains(&month).then(|| ((year, month), entry.path()))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, path)| path)
}

#[tauri::command]
fn get_autoplay_switched(app: AppHandle) -> Option<bool> {
    load_settings(&app).autoplay_switched
}

#[tauri::command]
fn set_autoplay_switched(app: AppHandle, autoplay_switched: bool) -> Result<bool, String> {
    update_settings(&app, |settings| {
        settings.autoplay_switched = Some(autoplay_switched);
        Ok(autoplay_switched)
    })
}

fn transcode_failed(error: String) -> TranscodeResult {
    TranscodeResult {
        success: false,
        output_path: None,
        cancelled: false,
        error: Some(error),
    }
}

/// Async and off the main thread on purpose. A sync command runs on the main thread and
/// holds the whole invoke queue for its full duration: Cancel could not be delivered until
/// the transcode it was meant to stop had finished, and — with every window in one
/// process — every other window's buttons and file loads waited on it too.
#[tauri::command]
async fn transcode_file(app: AppHandle, window: WebviewWindow, file_path: String) -> TranscodeResult {
    let label = window.label().to_string();
    tauri::async_runtime::spawn_blocking(move || transcode_blocking(&app, &label, &file_path))
        .await
        .unwrap_or_else(|error| transcode_failed(format!("Transcode task failed: {error}")))
}

/// Reports each new whole percentage found in ffmpeg's log.
fn read_transcode_progress(log: impl BufRead, mut report: impl FnMut(u8)) {
    let mut last = None;
    let mut duration = None;
    // ffmpeg redraws its progress line with a bare \r. Splitting on \n alone delivered every
    // update at once, at the very end, and the percentage never moved.
    for chunk in log.split(b'\r').map_while(Result::ok) {
        let text = String::from_utf8_lossy(&chunk);
        // "Duration: 00:00:08.00, start: ..."
        if duration.is_none() {
            duration = parse_after(&text, "Duration:")
                .and_then(|value| parse_timestamp(value.trim_end_matches(',')));
        }
        let current = parse_after(&text, "time=").and_then(parse_timestamp);
        if let (Some(duration), Some(current)) = (duration.filter(|d| *d > 0.0), current) {
            let pct = ((current / duration) * 100.0).round().clamp(0.0, 99.0) as u8;
            if last.replace(pct) != Some(pct) {
                report(pct);
            }
        }
    }
}

/// H.264 needs even sizes in 4:2:0, and ffmpeg refuses an odd one outright: such a video
/// could not be converted at all. Drops at most one pixel column and row.
const EVEN_SIZE: &str = "crop=trunc(iw/2)*2:trunc(ih/2)*2:0:0";

/// A conversion's temp file, `vp-<pid>-<ms>-<job>.mp4`, and nothing else.
fn is_transcode_temp(name: &str) -> bool {
    name.strip_prefix("vp-")
        .and_then(|rest| rest.strip_suffix(".mp4"))
        .is_some_and(|rest| {
            let parts: Vec<&str> = rest.split('-').collect();
            parts.len() == 3
                && parts.iter().all(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
}

/// Conversions left behind by a run that was killed; they are as large as the videos. Only
/// the first instance gets as far as `setup`, so none of them is still in use — except one
/// this run has already started for the file it was opened with.
fn sweep_transcodes() {
    let own = format!("vp-{}-", std::process::id());
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| is_transcode_temp(name) && !name.starts_with(&own)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn transcode_blocking(app: &AppHandle, label: &str, file_path: &str) -> TranscodeResult {
    let state = app.state::<AppState>();
    kill_transcode(&state, label);

    let id = state.transcode_counter.fetch_add(1, Ordering::Relaxed) + 1;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    // The job id keeps two windows that start in the same millisecond off one file.
    let output_path =
        std::env::temp_dir().join(format!("vp-{}-{stamp}-{id}.mp4", std::process::id()));

    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-i",
            file_path,
            "-vf",
            EVEN_SIZE,
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "18",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
            "-y",
        ])
        .arg(&output_path)
        .stderr(Stdio::piped())
        .stdout(Stdio::null());
    no_window(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return transcode_failed(error.to_string()),
    };

    if let Some(stderr) = child.stderr.take() {
        // No `app.clone()` and no `emit_to` from here: both clone the runtime context off
        // the main thread (see `APP`). This runs on a blocking-pool thread already.
        let label = label.to_string();
        thread::spawn(move || {
            read_transcode_progress(BufReader::new(stderr), |pct| {
                let label = label.clone();
                on_main_thread(move |app| {
                    let _ = app.emit_to(label.as_str(), "video-transcode-progress", pct);
                });
            });
        });
    }

    match state.transcodes.lock() {
        Ok(mut jobs) => {
            jobs.insert(label.to_string(), TranscodeJob { id, child });
        }
        Err(_) => {
            let _ = child.kill();
            return transcode_failed("Failed to lock transcode state".to_string());
        }
    }

    loop {
        let status = {
            let Ok(mut jobs) = state.transcodes.lock() else {
                return transcode_failed("Failed to lock transcode state".to_string());
            };
            // Gone, or replaced by a newer job for this window: this one was cancelled,
            // and `kill_transcode` has already waited for its ffmpeg to exit.
            let Some(job) = jobs.get_mut(label).filter(|job| job.id == id) else {
                drop(jobs);
                let _ = fs::remove_file(&output_path);
                return TranscodeResult {
                    success: false,
                    output_path: None,
                    cancelled: true,
                    error: None,
                };
            };
            match job.child.try_wait() {
                Ok(Some(status)) => {
                    jobs.remove(label);
                    Some(Ok(status))
                }
                Ok(None) => None,
                Err(error) => {
                    jobs.remove(label);
                    Some(Err(error))
                }
            }
        };

        if let Some(status) = status {
            return match status {
                Ok(status) if status.success() => {
                    // The window closed while ffmpeg finished: nobody will play this or
                    // ever clean it up. Asked of our own book, not `get_webview_window`,
                    // which would clone a webview on this thread (see `APP`).
                    let window_alive = state
                        .windows
                        .lock()
                        .map(|book| book.ready.contains(label))
                        .unwrap_or(false);
                    if !window_alive {
                        let _ = fs::remove_file(&output_path);
                        return TranscodeResult {
                            success: false,
                            output_path: None,
                            cancelled: true,
                            error: None,
                        };
                    }
                    if let Ok(mut temp_files) = state.temp_files.lock() {
                        temp_files
                            .entry(label.to_string())
                            .or_default()
                            .insert(output_path.clone());
                    }
                    TranscodeResult {
                        success: true,
                        output_path: Some(output_path.to_string_lossy().to_string()),
                        cancelled: false,
                        error: None,
                    }
                }
                Ok(status) => {
                    let _ = fs::remove_file(&output_path);
                    transcode_failed(format!("ffmpeg exited with code {:?}", status.code()))
                }
                Err(error) => {
                    let _ = fs::remove_file(&output_path);
                    transcode_failed(error.to_string())
                }
            };
        }

        thread::sleep(Duration::from_millis(100));
    }
}

#[tauri::command]
fn cancel_transcode(state: tauri::State<'_, AppState>, window: WebviewWindow) {
    kill_transcode(&state, window.label());
}

/// A-B crop rectangle, as fractions (0.0–1.0) of the displayed video frame. Kept as
/// fractions rather than pixels so ffmpeg can evaluate them against the coded frame
/// (`iw`/`ih`); that stays correct for anamorphic / non-square-pixel sources, where
/// the browser's `videoWidth` (display pixels) differs from the coded width.
#[derive(Debug, Deserialize)]
struct CropRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// A scratch path beside `target`, so a finished save can be moved into place with a
/// same-volume rename. Keeps the destination's extension — ffmpeg picks the muxer from it.
fn scratch_path_for(target: &Path) -> PathBuf {
    let ext = target
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .unwrap_or("mp4");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let name = format!(".vp-save-{}-{stamp}.{ext}", std::process::id());
    match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(name),
        _ => PathBuf::from(name),
    }
}

/// First free `stem (n).ext` beside `target`. Used only to park a finished cut when the
/// destination itself can't be replaced, so the encode is never thrown away.
fn unique_sibling(target: &Path) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new(""));
    let stem = target
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("cut");
    let ext = target.extension().and_then(|ext| ext.to_str()).unwrap_or("mp4");
    for n in 1..1000 {
        let candidate = dir.join(format!("{stem} ({n}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} (cut).{ext}"))
}

/// True when two paths name the same file on disk. A string compare is not enough: on
/// Windows `C:\a\Clip.mp4`, `C:/a/clip.mp4` and the 8.3 short form are all one file.
/// Canonicalize resolves the real on-disk casing; a path that doesn't exist can't be a
/// match, so a failed lookup is a clean `false`.
fn is_same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Why this file cannot be read right now, in words for the user, or None when it can. The
/// page asks after a video has failed: the element only ever says that a read went wrong.
#[tauri::command]
async fn video_file_problem(file_path: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || file_problem(Path::new(&file_path)))
        .await
        .unwrap_or(None)
}

fn file_problem(path: &Path) -> Option<String> {
    use std::io::ErrorKind;
    let read = fs::File::open(path).and_then(|mut file| file.read(&mut [0u8; 1]));
    match read {
        Ok(0) => Some("the file is empty".into()),
        Ok(_) => None,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Some("the file has been moved, renamed or deleted".into())
        }
        // 32 and 33: another program has it open and shares it with nobody.
        Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
            Some("another program is using the file".into())
        }
        Err(error) => Some(format!("the file cannot be read ({error})")),
    }
}

/// Note a video that stopped being readable in `source-failures.log`, beside the settings.
/// The page recovers by itself, so without this nothing would tell that it had to.
#[tauri::command]
async fn log_source_failure(file_path: String, detail: String) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        const FULL: u64 = 256 * 1024;
        let log = settings_path(APP.get()?).ok()?.with_file_name("source-failures.log");
        if fs::metadata(&log).is_ok_and(|meta| meta.len() > FULL) {
            let _ = fs::rename(&log, log.with_extension("old.log"));
        }
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let state = file_problem(Path::new(&file_path)).unwrap_or_else(|| "readable".into());
        fs::create_dir_all(log.parent()?).ok()?;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&log).ok()?;
        // One write for the whole line, so that two windows' lines cannot mix.
        file.write_all(format!("{now}\t{detail}\t{state}\t{file_path}\n").as_bytes()).ok()
    })
    .await;
}

/// Reports whether the save target is the file currently open, so the frontend can let
/// go of the media element before its file is replaced underneath it.
#[tauri::command]
fn is_same_video_file(a: String, b: String) -> bool {
    is_same_file(Path::new(&a), Path::new(&b))
}

/// What ffprobe can say about a media file: when it starts, its container duration and
/// whether it holds a video stream. `None` when ffprobe can't read the file at all.
struct ProbedMedia {
    /// Rarely more than a few ms, but a stream recorded from the middle of something keeps
    /// its timestamps. The page's times are the file's own, so they count from here.
    start: f64,
    duration: f64,
    has_video: bool,
}

fn probe_media(path: &Path) -> Option<ProbedMedia> {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=start_time,duration:stream=codec_type",
        "-of",
        "default=noprint_wrappers=1",
    ])
    .arg(path);
    no_window(&mut cmd);
    let out = cmd.stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut start = 0.0;
    let mut duration = None;
    let mut has_video = false;
    for line in text.lines() {
        if let Some(value) = line.trim().strip_prefix("duration=") {
            duration = value.parse::<f64>().ok().filter(|d| d.is_finite() && *d > 0.0);
        } else if let Some(value) = line.trim().strip_prefix("start_time=") {
            start = value.parse::<f64>().ok().filter(|s| s.is_finite()).unwrap_or(0.0);
        } else if line.trim() == "codec_type=video" {
            has_video = true;
        }
    }
    Some(ProbedMedia { start, duration: duration?, has_video })
}

/// Checks the finished scratch cut BEFORE it is allowed to replace anything. ffmpeg
/// exiting 0 is not proof of a good file, and once the swap happens the old file is gone
/// from its path — so a cut that ffprobe can't read, that lost the video, or that is far
/// shorter than the section asked for is refused. Longer is fine: a stream copy starts on
/// the keyframe before A.
fn verify_cut(cut: &Path, expected: f64, source_had_video: bool) -> Result<(), String> {
    let size = fs::metadata(cut).map(|meta| meta.len()).unwrap_or(0);
    if size == 0 {
        return Err("the cut came out empty".to_string());
    }
    let probed = probe_media(cut).ok_or_else(|| "the cut can't be read back".to_string())?;
    if source_had_video && !probed.has_video {
        return Err("the cut has no video stream".to_string());
    }
    let minimum = expected * 0.9 - 0.5;
    if probed.duration < minimum {
        return Err(format!(
            "the cut is {:.1}s long, the section is {:.1}s",
            probed.duration, expected
        ));
    }
    Ok(())
}

/// Sends a file that is about to be replaced to the Recycle Bin, under its own name and
/// folder, so Restore puts it back exactly where it was. `trash` (5.4+) only ever
/// recycles: where it can't (a share with no Recycle Bin, a file too big for it, a file
/// still held open) it fails and leaves the file alone — it never deletes outright.
fn recycle_file(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|error| error.to_string())
}

/// Async for the same reason as `transcode_file`: a cropped cut is a full re-encode, and
/// as a sync command it held every window's invoke queue until it finished.
///
/// Ok carries a short note for the status line ("" when there is nothing to add).
#[tauri::command]
async fn save_section(
    file_path: String,
    start: f64,
    end: f64,
    output_path: String,
    strip_audio: bool,
    crop: Option<CropRect>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        save_section_blocking(file_path, start, end, output_path, strip_audio, crop, &recycle_file)
    })
    .await
    .map_err(|error| format!("Save task failed: {error}"))?
}

fn save_section_blocking(
    file_path: String,
    start: f64,
    end: f64,
    output_path: String,
    strip_audio: bool,
    crop: Option<CropRect>,
    recycle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    if !Path::new(&file_path).exists() {
        return Err(format!("Source file no longer exists: {file_path}"));
    }
    // Read the source before anything runs: it may be the very file this save replaces.
    let source = probe_media(Path::new(&file_path));
    // A of 0 means "from the beginning", wherever this file's timestamps begin.
    let file_start = source.as_ref().map_or(0.0, |media| media.start);
    let start = start.max(file_start);
    let duration = end - start;
    if duration <= 0.0 {
        return Err("Invalid section: end must be after start".to_string());
    }
    // A section running past the end can only yield what the file holds.
    let expected = match &source {
        Some(media) => (end.min(media.start + media.duration) - start).max(0.0),
        None => duration,
    };
    let source_had_video = source.as_ref().map_or(true, |media| media.has_video);

    // Never point ffmpeg at the destination. It truncates its output as soon as it opens
    // it, so writing there directly destroys whatever was in that path the moment
    // anything goes wrong — and when the destination IS the source (trim the head, keep
    // the name) it eats the file it is still reading. ffmpeg's own in-place guard is a
    // plain strcmp on the two path strings, so `Clip.mp4` -> `clip.mp4` sails past it and
    // silently truncates the original mid-read, exiting 0 as if it had worked.
    //
    // So: encode to a scratch file beside the destination, and only once ffmpeg has
    // exited cleanly move it into place. Until that rename the original is untouched, and
    // nothing that existed before this call is ever deleted.
    let final_path = PathBuf::from(&output_path);
    let scratch = scratch_path_for(&final_path);

    // The streams are copied as they are. Not every codec fits every container though (VP8
    // from a .webm has no place in an .mp4), so a refused copy is encoded instead.
    let seek = (start > file_start + 0.01).then_some(start);
    let mut encoded = false;
    let mut status = run_cut(&file_path, seek, duration, &scratch, strip_audio, crop.as_ref(), false)?;
    if !status.success() {
        encoded = true;
        status = run_cut(&file_path, seek, duration, &scratch, strip_audio, crop.as_ref(), true)?;
    }
    if !status.success() {
        let _ = fs::remove_file(&scratch);
        return Err(format!("ffmpeg exited with code {:?}", status.code()));
    }

    // Nothing is replaced, and nothing is thrown away, unless the cut is sound. A bad cut
    // is kept under a free name so the user can look at it; the destination is untouched.
    if let Err(reason) = verify_cut(&scratch, expected, source_had_video) {
        return Err(park_cut(
            &scratch,
            &final_path,
            &format!("The cut looks wrong ({reason}), so {} was left untouched.", final_path.display()),
        ));
    }

    // A file already at the destination — the source itself, or an older cut — goes to the
    // Recycle Bin rather than being overwritten, so the replace can always be undone. If it
    // can't be recycled it stays exactly where it is and the cut is parked beside it.
    let replaced = fs::symlink_metadata(&final_path).is_ok();
    if replaced {
        if let Err(error) = recycle(&final_path) {
            return Err(park_cut(
                &scratch,
                &final_path,
                &format!(
                    "Could not move {} to the Recycle Bin ({error}), so it was left untouched.",
                    final_path.display()
                ),
            ));
        }
    }

    if fs::rename(&scratch, &final_path).is_ok() {
        let mut notes = Vec::new();
        if encoded {
            notes.push("converted, its format does not fit this file type");
        }
        if replaced {
            notes.push("previous file is in the Recycle Bin");
        }
        return Ok(notes.join("; "));
    }

    // The name is free but the move still failed. The cut is finished and valid, so park
    // it under a free name rather than discard it.
    let why = if replaced {
        format!("Could not write {} (the previous file is in the Recycle Bin).", final_path.display())
    } else {
        format!("Could not write {}.", final_path.display())
    };
    Err(park_cut(&scratch, &final_path, &why))
}

/// One ffmpeg run of a section save, into `scratch`. `encode` converts to H.264/AAC what
/// would otherwise be copied.
fn run_cut(
    file_path: &str,
    seek: Option<f64>,
    duration: f64,
    scratch: &Path,
    strip_audio: bool,
    crop: Option<&CropRect>,
    encode: bool,
) -> Result<std::process::ExitStatus, String> {
    let mut cmd = Command::new("ffmpeg");
    if let Some(seek) = seek {
        // The file's own timestamp, as the page has it. By default ffmpeg counts from the
        // file's start, and landed past the end of one whose timestamps begin late.
        cmd.args(["-seek_timestamp", "1", "-ss", &format!("{seek:.3}")]);
    }
    cmd.args(["-i", file_path, "-t", &format!("{duration:.3}")]);

    if let Some(crop) = crop {
        // A crop needs a filter, which forces a video re-encode. Evaluate the crop
        // against the coded frame (iw/ih) so it stays correct for anamorphic sources,
        // and trunc(…/2)*2 forces even sizes/offsets for yuv420p. Map only the primary
        // video (+ optional audio) so a subtitle/data stream can't derail the encode.
        let filter = format!(
            "crop=trunc(iw*{:.6}/2)*2:trunc(ih*{:.6}/2)*2:trunc(iw*{:.6}/2)*2:trunc(ih*{:.6}/2)*2",
            crop.w, crop.h, crop.x, crop.y
        );
        cmd.args([
            "-map",
            "0:v:0",
            "-vf",
            &filter,
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
        ]);
        if strip_audio {
            cmd.arg("-an");
        } else {
            cmd.args(["-map", "0:a?", "-c:a", if encode { "aac" } else { "copy" }]);
        }
    } else if encode {
        cmd.args([
            "-map", "0:v:0?", "-vf", EVEN_SIZE, "-c:v", "libx264", "-preset", "fast", "-crf", "18",
            "-pix_fmt", "yuv420p",
        ]);
        if strip_audio {
            cmd.arg("-an");
        } else {
            cmd.args(["-map", "0:a?", "-c:a", "aac", "-b:a", "192k"]);
        }
    } else {
        // No crop: stream-copy every track losslessly (as before), dropping only
        // the audio when the strip toggle is on.
        cmd.args(["-c", "copy"]);
        if strip_audio {
            cmd.arg("-an");
        }
    }

    cmd.arg("-y").arg(scratch);
    no_window(&mut cmd);
    cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|error| {
        let _ = fs::remove_file(scratch);
        format!("Failed to run ffmpeg: {error}")
    })
}

/// Moves a finished cut that may not go to `final_path` to a free `stem (n).ext` beside
/// it, and builds the error message that says where it went.
fn park_cut(scratch: &Path, final_path: &Path, why: &str) -> String {
    let parked = unique_sibling(final_path);
    match fs::rename(scratch, &parked) {
        Ok(()) => format!("{why} The cut was saved as {}.", parked.display()),
        Err(error) => format!("{why} The cut is at {} ({error}).", scratch.display()),
    }
}

/// Deletes one of this window's own transcoded temp files — never a path it didn't get
/// from `transcode_file`, and never another window's.
#[tauri::command]
fn cleanup_temp(state: tauri::State<'_, AppState>, window: WebviewWindow, file_path: String) {
    let path = PathBuf::from(file_path);
    let owned = state
        .temp_files
        .lock()
        .ok()
        .and_then(|mut temp_files| {
            temp_files
                .get_mut(window.label())
                .map(|paths| paths.remove(&path))
        })
        .unwrap_or(false);
    if owned {
        let _ = fs::remove_file(&path);
    }
}

#[tauri::command]
fn window_toggle_fullscreen(
    state: tauri::State<'_, AppState>,
    window: WebviewWindow,
) -> Result<bool, String> {
    let next = !window.is_fullscreen().map_err(|error| error.to_string())?;
    let label = window.label().to_string();
    if next {
        // Never go fullscreen straight from maximized. tao sizes the window to the monitor
        // while it keeps WS_MAXIMIZE, and Windows files that monitor rect as the RESTORE
        // rect; tao's SetWindowPlacement on the way out cannot undo it, because Windows
        // ignores the restore rect of a window that is still maximized (measured
        // 2026-12-19 — an external SetWindowPlacement fails the same way). Restore then did
        // nothing visible and left a monitor-sized window that would not snap. So leave
        // maximized first, and maximize again on the way out.
        let maximized = window.is_maximized().map_err(|error| error.to_string())?;
        if maximized {
            window.unmaximize().map_err(|error| error.to_string())?;
        }
        if let Ok(mut from_maximized) = state.fullscreen_from_maximized.lock() {
            if maximized {
                from_maximized.insert(label);
            } else {
                from_maximized.remove(&label);
            }
        }
        window.set_fullscreen(true).map_err(|error| error.to_string())?;
    } else {
        window.set_fullscreen(false).map_err(|error| error.to_string())?;
        let was_maximized = state
            .fullscreen_from_maximized
            .lock()
            .map(|mut from_maximized| from_maximized.remove(&label))
            .unwrap_or(false);
        if was_maximized {
            window.maximize().map_err(|error| error.to_string())?;
        }
    }
    Ok(next)
}

#[tauri::command]
fn window_is_fullscreen(window: WebviewWindow) -> Result<bool, String> {
    window.is_fullscreen().map_err(|error| error.to_string())
}

// The viewing log (view_log.rs): how long each video, and each popped-out frame, is really
// visible. Only plain values cross into it, never a Tauri handle (see `APP`).

/// A player window displays `path`, or nothing worth logging when it is None.
#[tauri::command]
fn view_log_video(window: WebviewWindow, path: Option<String>, how: String) {
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        let path = path.map(|path| PathBuf::from(path.replace('/', "\\")));
        view_log::show_video(window.label(), hwnd.0 as isize, path, &how);
    }
    #[cfg(not(windows))]
    let _ = (window, path, how);
}

#[tauri::command]
fn view_log_playback(window: WebviewWindow, playback: view_log::Playback) {
    view_log::playback(window.label(), playback);
}

/// A frame window's still has loaded. `covered`: it is hidden behind its cover, which is not viewing.
#[tauri::command]
fn view_log_frame(app: AppHandle, window: WebviewWindow, covered: bool) {
    #[cfg(windows)]
    if covered {
        if let Ok(hwnd) = window.hwnd() {
            view_log::show(window.label(), hwnd.0 as isize, None, "auto");
        }
        return;
    }
    #[cfg(windows)]
    if let (Ok(hwnd), Some((path, seconds))) =
        (window.hwnd(), frames::source_of(&app, window.label()))
    {
        view_log::show_frame(window.label(), hwnd.0 as isize, path, seconds);
    }
    #[cfg(not(windows))]
    let _ = (app, window, covered);
}

#[tauri::command]
fn view_log_zoomed(window: WebviewWindow) {
    view_log::zoomed(window.label());
}

#[tauri::command]
fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
fn window_toggle_maximize(window: WebviewWindow) -> Result<(), String> {
    // emit_to, not emit: `emit` reaches every window's listeners, whichever window it is
    // called on, so maximizing one would flip every window's titlebar glyph.
    let next = !window.is_maximized().map_err(|error| error.to_string())?;
    if next {
        window.maximize().map_err(|error| error.to_string())?;
    } else {
        window.unmaximize().map_err(|error| error.to_string())?;
    }
    window
        .emit_to(window.label(), "window-maximize-changed", next)
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[tauri::command]
fn window_is_maximized(window: WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|error| error.to_string())
}

#[tauri::command]
fn window_close(window: WebviewWindow) -> Result<(), String> {
    window.close().map_err(|error| error.to_string())
}

#[tauri::command]
fn window_start_drag(window: WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(|error| error.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    let_running_instance_take_foreground(&context.config().identifier);

    // Before the builder: a page can call in while windows are still being created.
    view_log::start("video-player");

    let state = AppState::default();

    // Seed the double-launch dedupe with this process's own file, and do it here rather
    // than in `setup`: the single-instance plugin can already accept a handover while the
    // main window is still being created, which is before `setup` runs. Without the seed
    // the second half of a double launch opens a duplicate window of that very file.
    media_list::offer(std::env::args().skip(1));
    if let Some(path) = initial_file_arg() {
        if let Ok(mut last) = state.last_external_open.lock() {
            *last = Some((path.to_string_lossy().to_string(), Instant::now()));
        }
    }

    tauri::Builder::default()
        .manage(state)
        // Registered first, per the plugin's own guidance. Every later launch — a file
        // double-clicked in Explorer, "Open with", the Start menu — lands here, and gets a
        // player window of its own rather than replacing the video in an existing one.
        // Queue only: `request_open` explains why a window cannot be built from here.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let cwd = PathBuf::from(cwd);
            media_list::offer(argv.clone());
            let file = first_video_arg(argv.into_iter().skip(1), Some(&cwd))
                .map(|path| path.to_string_lossy().to_string());
            request_open(app, file);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(shared_style::init())
        .setup(|app| {
            // Cloned here, on the main thread, and never dropped. Set before the drain
            // below, so a handover that found it unset is still picked up by that drain.
            let _ = APP.set(app.handle().clone());
            spawn_minimize_watcher();
            frames::sweep_leftovers();
            // Off the main thread: the temp folder can hold thousands of entries.
            thread::spawn(sweep_transcodes);

            if let Some(window) = app.get_webview_window("main") {
                // Launched with a file: that is the main window's video, so an external
                // open arriving before its page has loaded must not be handed to it.
                if initial_file_arg().is_some() {
                    if let Ok(mut book) = app.state::<AppState>().windows.lock() {
                        book.occupied.insert(window.label().to_string());
                    }
                }
            }

            // Only now can an external open safely build a window: the main window and
            // its webview are fully created, so a build cannot nest inside their message
            // pump. Anything that arrived during startup has been waiting for this.
            app.state::<AppState>()
                .ready_for_windows
                .store(true, Ordering::SeqCst);
            drain_open_requests(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            media_list::media_list,
            media_list::media_live,
            cancel_transcode,
            cleanup_temp,
            frontend_ready,
            get_autoplay_switched,
            get_codec_info,
            default_open_dir,
            frames::frame_claim,
            frames::frame_copy,
            frames::frame_info,
            frames::frame_minimize,
            frames::frame_open,
            frames::frame_release,
            frames::frames_close_all,
            frames::frames_on_top,
            frames::frames_state,
            frames::frames_toggle_minimized,
            frames::frames_toggle_on_top,
            get_folder_files,
            get_subtitles,
            log_source_failure,
            mark_window_occupied,
            probe_frames,
            recent::recent_add,
            recent::recent_clear,
            recent::recent_list,
            set_autoplay_switched,
            transcode_file,
            save_section,
            is_same_video_file,
            shared_style::shared_style_pick,
            video_file_problem,
            view_log_frame,
            view_log_playback,
            view_log_video,
            view_log_zoomed,
            window_close,
            window_is_fullscreen,
            window_is_maximized,
            window_minimize,
            window_start_drag,
            window_toggle_fullscreen,
            window_toggle_maximize
        ])
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Destroyed => {
                forget_window(window.app_handle(), window.label());
            }
            // The titlebar button used to track maximized state only when the app itself
            // did the maximizing. Win+Up, Aero Snap, a taskbar restore and the drag
            // strip's own double-click all go through Windows without touching our
            // command, leaving the button showing the wrong glyph and the wrong tooltip
            // — and "Maximize" would then restore. Resized covers every one of those.
            // Guarded on change so a drag-resize does not emit on every frame.
            tauri::WindowEvent::Resized(_) => {
                if let Ok(is_maximized) = window.is_maximized() {
                    let label = window.label();
                    let changed = window
                        .state::<AppState>()
                        .last_maximized
                        .lock()
                        .map(|mut last| {
                            last.insert(label.to_string(), is_maximized).unwrap_or(false)
                                != is_maximized
                        })
                        .unwrap_or(false);
                    if changed {
                        let _ = window.emit_to(label, "window-maximize-changed", is_maximized);
                    }
                }
                // Minimize/restore is watched by `spawn_minimize_watcher` instead: tao
                // filters out the WM_SIZE that carries SIZE_MINIMIZED, so Resized never
                // fires for it, and WebView2 fires no `visibilitychange` either (both
                // measured).
            }
            tauri::WindowEvent::Focused(true) if !frames::is_frame_label(window.label()) => {
                // Once the player itself has been brought to the front, i.e. not from inside
                // this event. `on_main_thread` runs inline here, hence the thread.
                let label = window.label().to_string();
                thread::spawn(move || {
                    on_main_thread(move |app| frames::raise_with_player(app, &label))
                });
            }
            tauri::WindowEvent::ScaleFactorChanged { new_inner_size, .. } => {
                // WebView2 loses its render surface when moved to a monitor with a
                // different DPI scale. Forcing set_size with the new size triggers
                // WebView2 to reinitialize the surface and clears the black screen.
                //
                // NEVER on a maximized (or fullscreen) window: tao's `set_inner_size`
                // clears its MAXIMIZED flag, which runs ShowWindow(SW_RESTORE) and drops
                // WS_MAXIMIZE. Win+Shift+Arrow onto a monitor of another scale then left a
                // window that LOOKED maximized but was a plain full-screen-sized window
                // whose restore size was that same rect — Restore did nothing and snapping
                // misbehaved (measured 2026-12-15 on the 125%/100% monitors). A maximized
                // window is resized to the new monitor by Windows anyway, which already
                // gives WebView2 the resize it needs.
                let maximized_or_fullscreen = window.is_maximized().unwrap_or(false)
                    || window.is_fullscreen().unwrap_or(false);
                if !maximized_or_fullscreen {
                    let _ = window.set_size(tauri::Size::Physical(*new_inner_size));
                }
            }
            _ => {}
        })
        .build(context)
        .expect("error while running tauri application")
        .run(|_app, event| {
            if let tauri::RunEvent::Exit = event {
                view_log::finish();
            }
        });
}
