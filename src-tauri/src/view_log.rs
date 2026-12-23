// How long each picture or video was really VISIBLE on screen, written as one JSON line per
// uninterrupted stretch of viewing.
//
//   %USERPROFILE%\media-views\views-<app>-YYYY-MM.jsonl     (contract: README.md there)
//
// Visible means: not minimized, not cloaked, on a monitor, and not completely behind
// other windows. It is deliberately NOT a measure of attention. The user covers or
// minimizes a viewer to stop the clock, so covering has to be measured, not guessed
// from "is it minimized": the first live probe (2026-12-22) found this app open,
// un-minimized and 0 % visible.
//
// The rules, as the user set them on 2026-12-22:
//   - An image stops counting IDLE_LIMIT (30 min) after the last input anywhere on the
//     PC. No input is normal while looking at pictures, so the 30 minutes are kept.
//   - A playing video has no idle limit. A paused one is a still picture: IDLE_LIMIT after
//     the last input or the pause, whichever is later.
//   - Counted time with more than HANDS_OFF_AFTER (5 min) since the last input is also
//     reported as `hands_off_s`. That is a label, never a cut-off.
//   - A locked or sleeping PC stops the clock at once.
//   - So does window-control's keep-monitors-off mode, also for a playing video.
//   - Only files saved on this machine. The caller passes no path for a temporary one.
//
// No Tauri handle ever enters this module, only raw HWND values: cloning an AppHandle or
// WebviewWindow on a background thread races a non-atomic Rc in tao and kills the app
// (tauri-appHandle-clone-off-main-thread-crash). One thread owns all state and all disk
// work, so nothing here can hold up the UI.
//
// Copied unchanged into every viewer, each of which uses only its part. It needs `chrono` (clock, std),
// `serde`, `serde_json`, and windows-sys with Win32_Foundation, Win32_Graphics_Dwm,
// Win32_Graphics_Gdi, Win32_System_Diagnostics_ToolHelp, Win32_System_StationsAndDesktops,
// Win32_System_SystemInformation, Win32_System_Threading, Win32_UI_Input_KeyboardAndMouse and
// Win32_UI_WindowsAndMessaging.

#![allow(dead_code)]

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    hash::{Hash, Hasher},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        OnceLock,
    },
    time::{Duration, Instant},
};

/// One look costs about 0.2 ms, and each hide or show is off by up to one tick.
const TICK: Duration = Duration::from_millis(500);
/// More than this between two looks means the PC slept or the process was frozen.
/// Nothing was observed in between, so nothing is counted.
const GAP: f64 = 10.0;
const IDLE_LIMIT: f64 = 30.0 * 60.0;
const HANDS_OFF_AFTER: f64 = 5.0 * 60.0;
/// A picture covered for less than this and then visible again is still one stretch.
const HIDDEN_GRACE: f64 = 5.0;
/// Long stretches are written in pieces, so a row never spans more than about an hour.
const MAX_ROW: f64 = 3600.0;
/// Pictures flicked past faster than this are not views.
const MIN_ROW: f64 = 0.3;
/// Every covering window is treated as this many pixels larger on each side, so a sliver
/// along an edge, or the seam between two tiled windows, does not count as visible.
const EDGE_TOLERANCE: i32 = 8;
const BEACON_EVERY: Duration = Duration::from_secs(10);
/// Same sample as image-categorizer-tauri and video-categorizer-tauri. Changing it would
/// break the join to their labels.
const HASH_SAMPLE_BYTES: u64 = 65536;
/// How finely "which parts of this video were seen" is remembered.
const VIDEO_SLICES: usize = 1000;

// ---------------------------------------------------------------- public API

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Image,
    Video,
    /// A still popped out of a video, and its time in that video in seconds.
    Frame(f64),
}

/// What a video is doing from now on, until the next report.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Playback {
    pub playing: bool,
    pub position: f64,
    pub rate: f64,
    pub duration: Option<f64>,
}

enum Message {
    Show {
        window: String,
        hwnd: isize,
        kind: Kind,
        path: Option<PathBuf>,
        how: String,
        at: Instant,
    },
    Playback {
        window: String,
        playback: Playback,
        at: Instant,
    },
    Zoomed {
        window: String,
    },
    Finish(Sender<()>),
}

static LOG: OnceLock<Sender<Message>> = OnceLock::new();

/// Start the logger. `app` names the file and is stored in every row.
pub fn start(app: &'static str) {
    let Some(dir) = log_dir() else { return };
    let (sender, receiver) = mpsc::channel();
    if LOG.set(sender).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("view-log".into())
        .spawn(move || Logger::new(app, dir).run(receiver));
}

/// `window` now displays `path`, or nothing worth logging when `path` is None.
pub fn show(window: &str, hwnd: isize, path: Option<PathBuf>, how: &str) {
    show_since(window, hwnd, path, how, Instant::now());
}

/// The same, for a caller that needed a moment to find out which file it is. `at` is when
/// the picture appeared.
pub fn show_since(window: &str, hwnd: isize, path: Option<PathBuf>, how: &str, at: Instant) {
    send_show(window, hwnd, Kind::Image, path, how, at);
}

/// `window` now displays the video `path`. Follow up with `playback` on every play, pause,
/// seek and speed change.
pub fn show_video(window: &str, hwnd: isize, path: Option<PathBuf>, how: &str) {
    send_show(window, hwnd, Kind::Video, path, how, Instant::now());
}

/// `window` holds a still of the video `path`, taken `seconds` into it.
pub fn show_frame(window: &str, hwnd: isize, path: PathBuf, seconds: f64) {
    send_show(
        window,
        hwnd,
        Kind::Frame(seconds),
        Some(path),
        "open",
        Instant::now(),
    );
}

pub fn playback(window: &str, playback: Playback) {
    send(Message::Playback {
        window: window.to_string(),
        playback,
        at: Instant::now(),
    });
}

fn send_show(window: &str, hwnd: isize, kind: Kind, path: Option<PathBuf>, how: &str, at: Instant) {
    send(Message::Show {
        window: window.to_string(),
        hwnd,
        kind,
        path,
        how: how.to_string(),
        at,
    });
}

/// The user zoomed into /// The user zoomed into what `window` is displaying.
pub fn zoomed(window: &str) {
    send(Message::Zoomed {
        window: window.to_string(),
    });
}

/// Write everything still open. Call before the process exits; waits at most a second.
pub fn finish() {
    let (done, wait) = mpsc::channel();
    send(Message::Finish(done));
    let _ = wait.recv_timeout(Duration::from_secs(1));
}

fn send(message: Message) {
    if let Some(sender) = LOG.get() {
        let _ = sender.send(message);
    }
}

/// `MEDIA_VIEW_LOG_DIR` redirects a test run away from the real log.
fn log_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MEDIA_VIEW_LOG_DIR") {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("USERPROFILE").map(|home| Path::new(&home).join("media-views"))
}

// ---------------------------------------------------------------- rows

fn is_false(value: &bool) -> bool {
    !*value
}

fn image_kind() -> String {
    "image".into()
}

fn is_image(kind: &str) -> bool {
    kind == "image"
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Row {
    v: u32,
    /// "video" or "frame". Left out for an image.
    #[serde(default = "image_kind", skip_serializing_if = "is_image")]
    kind: String,
    start: String,
    end: String,
    app: String,
    /// One picture shown once in one window. Stretches of the same view share it.
    view: String,
    part: u32,
    id: Option<String>,
    path: String,
    how: String,
    visible_s: f64,
    hands_off_s: f64,
    idle_s: f64,
    visible_pct: f64,
    /// Video: the part of `visible_s` during which it was playing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playing_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_s: Option<f64>,
    /// Video: how much of it has played while visible, over the whole view so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watched_pct: Option<f64>,
    /// Frame: where in the video it was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frame_s: Option<f64>,
    /// The window was the active one at some point during the stretch.
    focused: bool,
    zoomed: bool,
    /// The app was started by a coding agent, so this may be a test.
    #[serde(default, skip_serializing_if = "is_false")]
    agent: bool,
    /// Rebuilt after the app died without closing it; up to about 10 s short.
    #[serde(default, skip_serializing_if = "is_false")]
    recovered: bool,
}

/// What one look at the desktop said about a window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Seen {
    /// Uncovered share of the window, 0 to 1. Zero is hidden.
    fraction: f64,
    focused: bool,
    /// Seconds since the last input anywhere.
    idle: f64,
}

#[derive(Debug, Clone)]
struct Stretch {
    start: DateTime<Local>,
    end: DateTime<Local>,
    visible: f64,
    hands_off: f64,
    idle: f64,
    weighted: f64,
    playing: f64,
    focused: bool,
    hidden_for: f64,
}

impl Stretch {
    fn worth_a_row(&self) -> bool {
        self.visible >= MIN_ROW || self.idle >= MIN_ROW
    }
}

/// A video's state between reports, moved along by the clock.
#[derive(Debug, Clone)]
struct Video {
    playing: bool,
    position: f64,
    rate: f64,
    duration: Option<f64>,
    paused_for: f64,
    slices: Vec<bool>,
}

impl Video {
    fn new() -> Self {
        Self {
            playing: false,
            position: 0.0,
            rate: 1.0,
            duration: None,
            paused_for: 0.0,
            slices: vec![false; VIDEO_SLICES],
        }
    }

    fn report(&mut self, now: Playback) {
        if self.playing && !now.playing {
            self.paused_for = 0.0;
        }
        self.playing = now.playing;
        self.position = now.position;
        self.rate = now.rate;
        self.duration = now.duration.filter(|d| d.is_finite() && *d > 0.0);
    }

    /// Let `elapsed` seconds pass, remembering what was shown when `visible`.
    fn advance(&mut self, elapsed: f64, visible: bool) {
        if !self.playing {
            self.paused_for += elapsed;
            return;
        }
        let from = self.position;
        self.position += elapsed * self.rate;
        let Some(duration) = self.duration.filter(|_| visible) else {
            return;
        };
        let slice = |at: f64| {
            ((at / duration * VIDEO_SLICES as f64).max(0.0) as usize).min(VIDEO_SLICES - 1)
        };
        for seen in &mut self.slices[slice(from)..=slice(self.position).max(slice(from))] {
            *seen = true;
        }
    }

    fn watched_pct(&self) -> Option<f64> {
        self.duration?;
        let seen = self.slices.iter().filter(|seen| **seen).count();
        Some(round(100.0 * seen as f64 / VIDEO_SLICES as f64, 1))
    }
}

struct View {
    hwnd: isize,
    kind: Kind,
    video: Option<Video>,
    view: String,
    id: Option<String>,
    identified: bool,
    path: PathBuf,
    how: String,
    zoomed: bool,
    part: u32,
    last: Instant,
    /// The latest look, taken to hold until the next one.
    seen: Seen,
    stretch: Option<Stretch>,
}

fn round(value: f64, places: i32) -> f64 {
    let factor = 10f64.powi(places);
    (value * factor).round() / factor
}

impl View {
    /// Reads the file, so only for a picture that stayed long enough to be logged, and early,
    /// while the file is still the one that was displayed.
    fn identify(&mut self) {
        if !self.identified {
            self.identified = true;
            self.id = content_id(&self.path);
        }
    }

    /// Add the time since the previous look, using what that look saw. Returns a stretch
    /// that is over.
    fn credit(&mut self, at: Instant, now: DateTime<Local>) -> Option<Stretch> {
        let elapsed = at.saturating_duration_since(self.last).as_secs_f64();
        self.last = self.last.max(at);
        if elapsed > GAP {
            return self.stretch.take();
        }
        if let Some(video) = self.video.as_mut() {
            video.advance(elapsed, self.seen.fraction > 0.0);
        }

        if self.seen.fraction <= 0.0 {
            let stretch = self.stretch.as_mut()?;
            stretch.hidden_for += elapsed;
            return if stretch.hidden_for >= HIDDEN_GRACE {
                self.stretch.take()
            } else {
                None
            };
        }

        let seen = self.seen;
        let stretch = self.stretch.get_or_insert_with(|| {
            let start = now - chrono::Duration::milliseconds((elapsed * 1000.0) as i64);
            Stretch {
                start,
                end: start,
                visible: 0.0,
                hands_off: 0.0,
                idle: 0.0,
                weighted: 0.0,
                playing: 0.0,
                focused: false,
                hidden_for: 0.0,
            }
        });
        stretch.hidden_for = 0.0;
        stretch.focused |= seen.focused;
        let playing = self.video.as_ref().is_some_and(|video| video.playing);
        let idle = match &self.video {
            Some(video) if video.playing => 0.0,
            // `advance` has already added this interval to the pause.
            Some(video) => seen.idle.min(video.paused_for - elapsed),
            None => seen.idle,
        };
        if idle >= IDLE_LIMIT {
            stretch.idle += elapsed;
            return None;
        }
        stretch.visible += elapsed;
        stretch.weighted += elapsed * seen.fraction;
        if playing {
            stretch.playing += elapsed;
        }
        if seen.idle >= HANDS_OFF_AFTER {
            stretch.hands_off += elapsed;
        }
        stretch.end = now;
        if stretch.visible >= MAX_ROW {
            return self.stretch.take();
        }
        None
    }

    fn row(&self, app: &str, agent: bool, stretch: &Stretch) -> Row {
        Row {
            v: 1,
            kind: match self.kind {
                Kind::Image => "image",
                Kind::Video => "video",
                Kind::Frame(_) => "frame",
            }
            .into(),
            start: stretch
                .start
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
            end: stretch
                .end
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
            app: app.to_string(),
            view: self.view.clone(),
            part: self.part,
            id: self.id.clone(),
            path: self.path.to_string_lossy().into_owned(),
            how: self.how.clone(),
            visible_s: round(stretch.visible, 1),
            hands_off_s: round(stretch.hands_off, 1),
            idle_s: round(stretch.idle, 1),
            visible_pct: if stretch.visible > 0.0 {
                round(100.0 * stretch.weighted / stretch.visible, 0)
            } else {
                0.0
            },
            playing_s: self.video.as_ref().map(|_| round(stretch.playing, 1)),
            duration_s: self
                .video
                .as_ref()
                .and_then(|video| video.duration)
                .map(|duration| round(duration, 1)),
            watched_pct: self.video.as_ref().and_then(Video::watched_pct),
            frame_s: match self.kind {
                Kind::Frame(seconds) => Some(round(seconds, 3)),
                _ => None,
            },
            focused: stretch.focused,
            zoomed: self.zoomed,
            agent,
            recovered: false,
        }
    }
}

// ---------------------------------------------------------------- the logger thread

struct Logger {
    app: &'static str,
    dir: PathBuf,
    agent: bool,
    run: String,
    count: u64,
    views: HashMap<String, View>,
    beacon: Option<fs::File>,
    beacon_at: Instant,
}

impl Logger {
    fn new(app: &'static str, dir: PathBuf) -> Self {
        Self {
            app,
            dir,
            agent: std::env::var_os("CLAUDECODE").is_some(),
            run: format!(
                "{:x}-{:x}",
                Local::now().timestamp_millis(),
                std::process::id()
            ),
            count: 0,
            views: HashMap::new(),
            beacon: None,
            beacon_at: Instant::now(),
        }
    }

    fn run(mut self, receiver: Receiver<Message>) {
        self.adopt_orphans();
        // A deadline rather than a plain timeout: flicking through pictures in one window
        // must not put off the look at the others.
        let mut next = Instant::now() + TICK;
        loop {
            // Nothing on display: sleep until there is.
            let message = if self.views.is_empty() {
                let message = receiver.recv().map_err(|_| RecvTimeoutError::Disconnected);
                next = Instant::now() + TICK;
                message
            } else {
                receiver.recv_timeout(next.saturating_duration_since(Instant::now()))
            };
            match message {
                Ok(Message::Show {
                    window,
                    hwnd,
                    kind,
                    path,
                    how,
                    at,
                }) => self.on_show(window, hwnd, kind, path, how, at),
                Ok(Message::Playback {
                    window,
                    playback,
                    at,
                }) => self.on_playback(&window, playback, at),
                Ok(Message::Zoomed { window }) => {
                    if let Some(view) = self.views.get_mut(&window) {
                        view.zoomed = true;
                    }
                }
                Ok(Message::Finish(done)) => {
                    self.close_all();
                    let _ = done.send(());
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tick();
                    next = Instant::now() + TICK;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.close_all();
                    return;
                }
            }
        }
    }

    fn on_show(
        &mut self,
        window: String,
        hwnd: isize,
        kind: Kind,
        path: Option<PathBuf>,
        how: String,
        at: Instant,
    ) {
        if let (Some(view), Some(path)) = (self.views.get(&window), &path) {
            if &view.path == path {
                return;
            }
        }
        if let Some(view) = self.views.remove(&window) {
            self.close(view, at);
        }
        // Saved files only: whatever is not on disk is not logged.
        if let Some(path) = path.filter(|path| path.is_file()) {
            self.count += 1;
            let mut view = View {
                hwnd,
                kind,
                video: (kind == Kind::Video).then(Video::new),
                view: format!("{}-{}", self.run, self.count),
                id: None,
                identified: false,
                path,
                how,
                zoomed: false,
                part: 1,
                last: at,
                seen: Seen::default(),
                stretch: None,
            };
            view.seen = desktop::look(&[hwnd])[0];
            self.views.insert(window, view);
        }
        self.write_beacon(false);
    }

    fn on_playback(&mut self, window: &str, playback: Playback, at: Instant) {
        let Some(view) = self.views.get_mut(window) else {
            return;
        };
        // The time up to now belongs to what the video was doing until now.
        let ended = view.credit(at, Local::now());
        if let Some(video) = view.video.as_mut() {
            video.report(playback);
        }
        if let Some(stretch) = ended {
            view.identify();
            let row = view.row(self.app, self.agent, &stretch);
            view.part += 1;
            self.append(&[row]);
        }
    }

    fn tick(&mut self) {
        let keys: Vec<String> = self.views.keys().cloned().collect();
        let handles: Vec<isize> = keys.iter().map(|key| self.views[key].hwnd).collect();
        let seen = desktop::look(&handles);
        let (at, now) = (Instant::now(), Local::now());
        let mut rows = Vec::new();
        for (key, seen) in keys.iter().zip(seen) {
            let view = self.views.get_mut(key).expect("key comes from the map");
            let ended = view.credit(at, now);
            if ended.is_some() || view.stretch.is_some() {
                view.identify();
            }
            if let Some(stretch) = ended {
                let row = view.row(self.app, self.agent, &stretch);
                rows.push(row);
                view.part += 1;
            }
            view.seen = seen;
        }
        self.append(&rows);

        let gone: Vec<String> = keys
            .into_iter()
            .filter(|key| !desktop::exists(self.views[key].hwnd))
            .collect();
        for key in gone {
            if let Some(view) = self.views.remove(&key) {
                self.close(view, at);
            }
        }
        self.write_beacon(false);
    }

    fn close(&mut self, mut view: View, at: Instant) {
        let now = Local::now() - chrono::Duration::from_std(at.elapsed()).unwrap_or_default();
        let ended = view.credit(at, now).or_else(|| view.stretch.take());
        if let Some(stretch) = ended.filter(Stretch::worth_a_row) {
            view.identify();
            let row = view.row(self.app, self.agent, &stretch);
            self.append(&[row]);
        }
    }

    fn close_all(&mut self) {
        let at = Instant::now();
        for (_, view) in std::mem::take(&mut self.views) {
            self.close(view, at);
        }
        self.write_beacon(true);
    }

    fn append(&mut self, rows: &[Row]) {
        if rows.is_empty() {
            return;
        }
        append_rows(&self.dir, self.app, rows);
        // The beacon must not keep a stretch that is now in the log, or a crash before its
        // next refresh would log it twice. Without a beacon there is nothing to correct.
        if self.beacon.is_some() {
            self.write_beacon(true);
        }
    }

    // The beacon: a copy of the stretches still open, refreshed every 10 s, so a crash or a
    // killed process costs seconds rather than the whole stretch. The file is held open and
    // not shared for writing, which makes the handle itself the proof of life: Windows lets
    // go of it when the process dies, however it dies.

    fn beacon_path(&self) -> PathBuf {
        self.dir
            .join("open")
            .join(format!("{}-{}.jsonl", self.app, std::process::id()))
    }

    fn write_beacon(&mut self, force: bool) {
        if !force && self.beacon_at.elapsed() < BEACON_EVERY {
            return;
        }
        self.beacon_at = Instant::now();
        let rows: Vec<Row> = self
            .views
            .values()
            .filter_map(|view| {
                let stretch = view.stretch.as_ref()?;
                Some(view.row(self.app, self.agent, stretch))
            })
            .collect();
        if rows.is_empty() {
            if self.beacon.take().is_some() {
                let _ = fs::remove_file(self.beacon_path());
            }
            return;
        }
        if self.beacon.is_none() {
            let path = self.beacon_path();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            self.beacon = open_exclusive(&path, true);
        }
        if let Some(file) = self.beacon.as_mut() {
            let _ = file
                .set_len(0)
                .and_then(|_| file.seek(SeekFrom::Start(0)))
                .and_then(|_| file.write_all(lines(&rows).as_bytes()));
        }
    }

    /// Finish what an earlier process of this app left open when it died.
    fn adopt_orphans(&self) {
        let Ok(entries) = fs::read_dir(self.dir.join("open")) else {
            return;
        };
        let prefix = format!("{}-", self.app);
        for path in entries.flatten().map(|entry| entry.path()) {
            let ours = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix));
            if !ours {
                continue;
            }
            // Refused while the process that owns it is alive.
            let Some(mut file) = open_exclusive(&path, false) else {
                continue;
            };
            let mut text = String::new();
            let _ = file.read_to_string(&mut text);
            let rows: Vec<Row> = text
                .lines()
                .filter_map(|line| serde_json::from_str::<Row>(line).ok())
                .map(|row| Row {
                    recovered: true,
                    ..row
                })
                .collect();
            append_rows(&self.dir, self.app, &rows);
            // Emptied before the handle goes, so nobody can adopt the same rows twice.
            let _ = file.set_len(0);
            drop(file);
            let _ = fs::remove_file(&path);
        }
    }
}

fn lines(rows: &[Row]) -> String {
    rows.iter()
        .filter_map(|row| serde_json::to_string(row).ok())
        .map(|line| line + "\n")
        .collect()
}

/// Rows go into the month they started in. One append per call: several processes of the
/// same app share the file.
fn append_rows(dir: &Path, app: &str, rows: &[Row]) {
    for row in rows {
        if row.visible_s < MIN_ROW && row.idle_s < MIN_ROW {
            continue;
        }
        let month = row.start.get(..7).unwrap_or("undated");
        let _ = fs::create_dir_all(dir);
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("views-{app}-{month}.jsonl")))
        {
            let _ = file.write_all(lines(std::slice::from_ref(row)).as_bytes());
        }
    }
}

fn open_exclusive(path: &Path, create: bool) -> Option<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(create);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // The owner lets others read along (FILE_SHARE_READ); an adopter shares nothing.
        options.share_mode(if create { 1 } else { 0 });
    }
    options.open(path).ok()
}

/// The categorizers' content identity: file size plus the first 64 KB. Survives a rename
/// or a move, and is the key their Explicit / Suggestive / other labels are stored under.
fn content_id(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut buffer = Vec::new();
    file.take(HASH_SAMPLE_BYTES).read_to_end(&mut buffer).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    size.hash(&mut hasher);
    buffer[..].hash(&mut hasher);
    Some(format!("{:016x}", hasher.finish()))
}

// ---------------------------------------------------------------- geometry

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn area(&self) -> i64 {
        i64::from((self.right - self.left).max(0)) * i64::from((self.bottom - self.top).max(0))
    }

    fn grown(&self, by: i32) -> Rect {
        Rect {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    fn overlap(&self, other: &Rect) -> Rect {
        Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    /// What is left of this rectangle once `cover` lies on top of it.
    fn minus(&self, cover: &Rect) -> Vec<Rect> {
        let hit = self.overlap(cover);
        if hit.area() == 0 {
            return vec![*self];
        }
        [
            Rect {
                bottom: hit.top,
                ..*self
            },
            Rect {
                top: hit.bottom,
                ..*self
            },
            Rect {
                top: hit.top,
                bottom: hit.bottom,
                right: hit.left,
                ..*self
            },
            Rect {
                top: hit.top,
                bottom: hit.bottom,
                left: hit.right,
                ..*self
            },
        ]
        .into_iter()
        .filter(|rect| rect.area() > 0)
        .collect()
    }
}

/// Uncovered share of `window`, given the monitors and the windows in front of it.
fn visible_fraction(window: &Rect, monitors: &[Rect], covers: &[Rect]) -> f64 {
    if window.area() == 0 {
        return 0.0;
    }
    let mut left: Vec<Rect> = monitors
        .iter()
        .map(|monitor| window.overlap(monitor))
        .filter(|rect| rect.area() > 0)
        .collect();
    for cover in covers {
        let cover = cover.grown(EDGE_TOLERANCE);
        left = left.iter().flat_map(|rect| rect.minus(&cover)).collect();
    }
    left.iter().map(Rect::area).sum::<i64>() as f64 / window.area() as f64
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod desktop {
    use super::{guard_armed_at, visible_fraction, Rect, Seen, HANDS_OFF_AFTER};
    use std::{
        fs,
        io::{Read, Seek, SeekFrom},
        path::Path,
        sync::Mutex,
        time::{Duration, Instant, SystemTime},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT},
        Graphics::{
            Dwm::DwmGetWindowAttribute,
            Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            StationsAndDesktops::{
                CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
            },
            SystemInformation::GetTickCount,
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::{
            Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
            WindowsAndMessaging::{
                EnumWindows, GetForegroundWindow, GetLayeredWindowAttributes, GetWindowLongW,
                IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE, LWA_COLORKEY, WS_EX_LAYERED,
                WS_EX_TRANSPARENT,
            },
        },
    };

    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    const DWMWA_CLOAKED: u32 = 14;
    const DESKTOP_READOBJECTS: u32 = 1;
    /// Below this opacity a window is see-through enough not to hide what is behind it.
    const OPAQUE_ALPHA: u8 = 200;

    pub fn exists(hwnd: isize) -> bool {
        unsafe { IsWindow(hwnd as HWND) != 0 }
    }

    /// One look at the desktop for each of `targets`, in the same order.
    pub fn look(targets: &[isize]) -> Vec<Seen> {
        let mut seen = vec![Seen::default(); targets.len()];
        // Viewers often sit minimized for hours: then there is nothing to measure.
        let on_screen = |hwnd: isize| unsafe {
            IsWindowVisible(hwnd as HWND) != 0 && IsIconic(hwnd as HWND) == 0
        };
        if !targets.iter().any(|&hwnd| on_screen(hwnd)) || locked() || monitors_off() {
            return seen;
        }
        let idle = seconds_since_input();
        let front = unsafe { GetForegroundWindow() } as isize;
        let monitors = monitors();
        let mut scan = Scan {
            targets,
            found: vec![None; targets.len()],
            covers: Vec::new(),
        };
        // EnumWindows walks front to back, so everything collected before a target is what
        // lies on top of it. The walk stops once every target has been met.
        unsafe { EnumWindows(Some(each_window), &mut scan as *mut Scan as LPARAM) };
        for (index, found) in scan.found.iter().enumerate() {
            if let Some((rect, above)) = found {
                seen[index] = Seen {
                    fraction: visible_fraction(rect, &monitors, &scan.covers[..*above]),
                    focused: targets[index] == front,
                    idle,
                };
            }
        }
        seen
    }

    struct Scan<'a> {
        targets: &'a [isize],
        /// A visible target's frame, and how many covers lie in front of it.
        found: Vec<Option<(Rect, usize)>>,
        covers: Vec<Rect>,
    }

    unsafe extern "system" fn each_window(hwnd: HWND, context: LPARAM) -> i32 {
        let scan = &mut *(context as *mut Scan);
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || cloaked(hwnd) {
            return 1;
        }
        let Some(rect) = frame(hwnd) else { return 1 };
        if let Some(index) = scan
            .targets
            .iter()
            .position(|&target| target == hwnd as isize)
        {
            scan.found[index] = Some((rect, scan.covers.len()));
            if scan.found.iter().all(Option::is_some) {
                return 0;
            }
        }
        if rect.area() > 0 && opaque(hwnd) {
            scan.covers.push(rect);
        }
        1
    }

    unsafe fn cloaked(hwnd: HWND) -> bool {
        let mut value = 0u32;
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut value as *mut u32 as _, 4) == 0
            && value != 0
    }

    /// The frame as drawn, without the invisible resize border GetWindowRect includes.
    unsafe fn frame(hwnd: HWND) -> Option<Rect> {
        let mut rect: RECT = std::mem::zeroed();
        let size = std::mem::size_of::<RECT>() as u32;
        let result = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as _,
            size,
        );
        (result == 0).then(|| from_win(&rect))
    }

    /// Overlays that are click-through, faded, colour-keyed or drawn with per-pixel alpha
    /// do not hide what is behind them.
    unsafe fn opaque(hwnd: HWND) -> bool {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_TRANSPARENT != 0 {
            return false;
        }
        if style & WS_EX_LAYERED == 0 {
            return true;
        }
        let (mut alpha, mut flags) = (255u8, 0u32);
        GetLayeredWindowAttributes(hwnd, std::ptr::null_mut(), &mut alpha, &mut flags) != 0
            && flags & LWA_COLORKEY == 0
            && alpha >= OPAQUE_ALPHA
    }

    fn from_win(rect: &RECT) -> Rect {
        Rect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }

    fn monitors() -> Vec<Rect> {
        unsafe extern "system" fn each(
            _: HMONITOR,
            _: HDC,
            rect: *mut RECT,
            context: LPARAM,
        ) -> i32 {
            (*(context as *mut Vec<Rect>)).push(from_win(&*rect));
            1
        }
        let mut found: Vec<Rect> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(each),
                &mut found as *mut Vec<Rect> as LPARAM,
            )
        };
        found
    }

    /// While the PC is locked, input goes to the Winlogon desktop: it either cannot be
    /// opened from here or is not called "Default".
    fn locked() -> bool {
        unsafe {
            let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if desktop.is_null() {
                return true;
            }
            let mut name = [0u16; 64];
            let mut needed = 0u32;
            let read = GetUserObjectInformationW(
                desktop as _,
                UOI_NAME,
                name.as_mut_ptr() as _,
                std::mem::size_of_val(&name) as u32,
                &mut needed,
            );
            CloseDesktop(desktop);
            let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            read != 0 && !String::from_utf16_lossy(&name[..length]).eq_ignore_ascii_case("default")
        }
    }

    /// What the last read of window-control's log said, kept until the file changes.
    struct Guard {
        stamp: (u64, Option<SystemTime>),
        armed_at: Option<i64>,
        checked: Option<(Instant, bool)>,
    }

    /// True while window-control is keeping the monitors off. The windows are still laid out
    /// as if on screen then, so nothing else here would notice.
    fn monitors_off() -> bool {
        static LAST: Mutex<Option<Guard>> = Mutex::new(None);
        let Some(appdata) = std::env::var_os("APPDATA") else {
            return false;
        };
        let path = Path::new(&appdata).join("com.slaur.window-control/monitor-events.jsonl");
        let Ok(meta) = fs::metadata(&path) else {
            return false;
        };
        let stamp = (meta.len(), meta.modified().ok());
        let Ok(mut last) = LAST.lock() else {
            return false;
        };
        if last.as_ref().is_none_or(|guard| guard.stamp != stamp) {
            // Unreadable right now: leave the old answer and try again at the next look.
            let Some(text) = tail(&path, meta.len()) else {
                return last
                    .as_ref()
                    .is_some_and(|guard| guard.checked.is_some_and(|c| c.1));
            };
            *last = Some(Guard {
                stamp,
                armed_at: guard_armed_at(&text),
                checked: None,
            });
        }
        let Some(guard) = last.as_mut() else {
            return false;
        };
        let Some(armed_at) = guard.armed_at else {
            return false;
        };
        match guard.checked {
            Some((asked, answer)) if asked.elapsed() < Duration::from_secs(5) => answer,
            _ => {
                let answer = window_control_ran_at(armed_at);
                guard.checked = Some((Instant::now(), answer));
                answer
            }
        }
    }

    /// The end of the log. A whole monitors-off session is about 5 KB.
    fn tail(path: &Path, len: u64) -> Option<String> {
        let mut file = fs::File::open(path).ok()?;
        file.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)))
            .ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Is a window-control running that was already running at `at` (Unix ms)? One that was
    /// killed while armed never logs the end, and that must not stop the clock for good, not
    /// even after it is started again.
    fn window_control_ran_at(at: i64) -> bool {
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found = false;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more && !found {
                let name = &entry.szExeFile;
                let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                found = String::from_utf16_lossy(&name[..length])
                    .eq_ignore_ascii_case("window-control.exe")
                    && started_at(entry.th32ProcessID).is_some_and(|started| started <= at);
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            found
        }
    }

    /// When a process started, in Unix ms.
    unsafe fn started_at(pid: u32) -> Option<i64> {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        let read = GetProcessTimes(process, created, exited, kernel, user);
        CloseHandle(process);
        // 100 ns steps since 1601.
        let ticks = (i64::from(times[0].dwHighDateTime) << 32) | i64::from(times[0].dwLowDateTime);
        (read != 0).then_some(ticks / 10_000 - 11_644_473_600_000)
    }

    fn seconds_since_input() -> f64 {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return 0.0;
        }
        // Both count milliseconds in 32 bits and wrap together after 49.7 days.
        let idle = f64::from(unsafe { GetTickCount() }.wrapping_sub(info.dwTime)) / 1000.0;
        // The Hermes activity collector also watches devices Windows does not count as
        // input (wheel, pedals). Only worth asking once this clock says "nothing lately".
        if idle >= HANDS_OFF_AFTER && collector_says_active() {
            return HANDS_OFF_AFTER - 1.0;
        }
        idle
    }

    /// Asked at most every 10 s: the collector writes every 30.
    fn collector_says_active() -> bool {
        static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
        let Ok(mut last) = LAST.lock() else {
            return false;
        };
        match *last {
            Some((asked, answer)) if asked.elapsed() < Duration::from_secs(10) => answer,
            _ => {
                let answer = ask_collector();
                *last = Some((Instant::now(), answer));
                answer
            }
        }
    }

    fn ask_collector() -> bool {
        let Some(home) = std::env::var_os("USERPROFILE") else {
            return false;
        };
        let path = Path::new(&home).join("hermes-status/collector-heartbeat.json");
        std::fs::read_to_string(path)
            .ok()
            .is_some_and(|text| super::heartbeat_is_active(&text, chrono::Local::now()))
    }
}

#[cfg(not(windows))]
mod desktop {
    use super::Seen;

    pub fn exists(_hwnd: isize) -> bool {
        true
    }

    pub fn look(targets: &[isize]) -> Vec<Seen> {
        vec![Seen::default(); targets.len()]
    }
}

/// When window-control's keep-monitors-off mode was switched on (Unix ms), if its log says it
/// still is. Every session opens with `armed` and closes with one of the other three, all of
/// which light the screens again.
#[cfg_attr(not(windows), allow(dead_code))]
fn guard_armed_at(log: &str) -> Option<i64> {
    log.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|event| match event["kind"].as_str()? {
            "armed" => Some(event["ts"].as_i64()),
            "wake_completed" | "disarmed" | "gaveup" => Some(None),
            _ => None,
        })
        .flatten()
}

/// True for a collector that is alive (it writes every 30 s) and reports the user active.
#[cfg_attr(not(windows), allow(dead_code))]
fn heartbeat_is_active(text: &str, now: DateTime<Local>) -> bool {
    let Ok(beat) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
    else {
        return false;
    };
    let fresh = beat["ts"]
        .as_str()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .is_some_and(|ts| (now.signed_duration_since(ts)).num_seconds().abs() < 90);
    fresh && beat["presence"] == "app_focus"
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: Seen = Seen {
        fraction: 1.0,
        focused: false,
        idle: 0.0,
    };
    const HIDDEN: Seen = Seen {
        fraction: 0.0,
        focused: false,
        idle: 0.0,
    };

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn view(seen: Seen) -> View {
        View {
            hwnd: 0,
            kind: Kind::Image,
            video: None,
            view: "run-1".into(),
            id: Some("00ff".into()),
            identified: true,
            path: PathBuf::from("C:\\pictures\\a.jpg"),
            how: "open".into(),
            zoomed: false,
            part: 1,
            last: Instant::now(),
            seen,
            stretch: None,
        }
    }

    /// Drives a view one simulated second at a time.
    struct Clock {
        at: Instant,
        now: DateTime<Local>,
    }

    impl Clock {
        fn new(view: &View) -> Self {
            Self {
                at: view.last,
                now: Local::now(),
            }
        }

        fn run(&mut self, view: &mut View, seconds: u32, seen: Seen) -> Vec<Stretch> {
            view.seen = seen;
            (0..seconds)
                .filter_map(|_| {
                    self.at += Duration::from_secs(1);
                    self.now += chrono::Duration::seconds(1);
                    view.credit(self.at, self.now)
                })
                .collect()
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("view-log-tests-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn covering_is_measured_with_a_few_pixels_of_tolerance() {
        let screen = [rect(0, 0, 1920, 1080)];
        let window = rect(100, 100, 1100, 900);
        assert_eq!(visible_fraction(&window, &screen, &[]), 1.0);
        // Exactly behind, and peeking out 8 px on every side: both hidden.
        assert_eq!(visible_fraction(&window, &screen, &[window]), 0.0);
        let smaller = window.grown(-8);
        assert_eq!(visible_fraction(&window, &screen, &[smaller]), 0.0);
        // 9 px peeking out is visible.
        assert!(visible_fraction(&window, &screen, &[window.grown(-9)]) > 0.0);
        // Two tiled windows with a seam between them hide it together.
        let tiles = [rect(0, 0, 600, 1080), rect(610, 0, 1920, 1080)];
        assert_eq!(visible_fraction(&window, &screen, &tiles), 0.0);
        // Half covered.
        let half = visible_fraction(&window, &screen, &[rect(0, 0, 592, 1080)]);
        assert!((half - 0.5).abs() < 0.001, "{half}");
    }

    #[test]
    fn a_window_off_every_monitor_is_not_visible() {
        let screens = [rect(0, 0, 1920, 1080), rect(1920, 0, 3840, 1080)];
        assert_eq!(
            visible_fraction(&rect(5000, 0, 6000, 900), &screens, &[]),
            0.0
        );
        // Spanning two monitors is one whole window.
        assert_eq!(
            visible_fraction(&rect(1000, 0, 3000, 900), &screens, &[]),
            1.0
        );
    }

    #[test]
    fn hidden_time_never_counts_and_ends_the_stretch() {
        let mut view = view(HIDDEN);
        let mut clock = Clock::new(&view);
        assert!(clock.run(&mut view, 600, HIDDEN).is_empty());
        assert!(view.stretch.is_none(), "a covered picture leaves no trace");

        clock.run(&mut view, 20, FULL);
        // A short cover is bridged, and is not counted.
        assert!(clock.run(&mut view, 3, HIDDEN).is_empty());
        clock.run(&mut view, 10, FULL);
        let ended = clock.run(&mut view, 60, HIDDEN);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].visible, 30.0);
        assert_eq!((ended[0].end - ended[0].start).num_seconds(), 33);
    }

    #[test]
    fn an_image_counts_for_thirty_minutes_without_input_and_no_longer() {
        let mut view = view(FULL);
        let mut clock = Clock::new(&view);
        for idle in 0..(45 * 60) {
            let seen = Seen {
                idle: f64::from(idle),
                ..FULL
            };
            assert!(clock.run(&mut view, 1, seen).is_empty());
        }
        let stretch = view.stretch.clone().unwrap();
        assert_eq!(stretch.visible, 30.0 * 60.0);
        assert_eq!(stretch.hands_off, 25.0 * 60.0, "labelled, still counted");
        assert_eq!(stretch.idle, 15.0 * 60.0, "kept apart, not lost");
        assert_eq!((stretch.end - stretch.start).num_minutes(), 30);
        // Input starts the clock again.
        clock.run(&mut view, 60, FULL);
        assert_eq!(view.stretch.unwrap().visible, 31.0 * 60.0);
    }

    fn video_view(playing: bool) -> View {
        let mut video = Video::new();
        video.report(Playback {
            playing,
            position: 0.0,
            rate: 1.0,
            duration: Some(100.0),
        });
        View {
            kind: Kind::Video,
            video: Some(video),
            ..view(FULL)
        }
    }

    const AWAY: Seen = Seen {
        fraction: 1.0,
        focused: false,
        idle: 7200.0,
    };

    #[test]
    fn a_playing_video_has_no_idle_limit() {
        let mut view = video_view(true);
        let mut clock = Clock::new(&view);
        clock.run(&mut view, 50 * 60, AWAY);
        let stretch = view.stretch.clone().unwrap();
        assert_eq!((stretch.visible, stretch.idle), (3000.0, 0.0));
        assert_eq!((stretch.playing, stretch.hands_off), (3000.0, 3000.0));
    }

    #[test]
    fn a_paused_video_counts_thirty_minutes_from_the_pause() {
        let mut view = video_view(true);
        let mut clock = Clock::new(&view);
        clock.run(&mut view, 60, AWAY);
        view.video.as_mut().unwrap().report(Playback {
            playing: false,
            position: 60.0,
            rate: 1.0,
            duration: Some(100.0),
        });
        clock.run(&mut view, 40 * 60, AWAY);
        let stretch = view.stretch.clone().unwrap();
        assert_eq!(stretch.playing, 60.0);
        assert_eq!(stretch.visible, 60.0 + 30.0 * 60.0);
        assert_eq!(stretch.idle, 10.0 * 60.0);
        // Input alone starts the clock again: stepping frames is not a new pause.
        clock.run(&mut view, 10, FULL);
        assert_eq!(view.stretch.unwrap().visible, 70.0 + 30.0 * 60.0);
    }

    #[test]
    fn only_parts_played_while_visible_count_as_watched_and_repeats_count_once() {
        let mut view = video_view(true);
        let mut clock = Clock::new(&view);
        let at = |position: f64| Playback {
            playing: true,
            position,
            rate: 1.0,
            duration: Some(100.0),
        };
        clock.run(&mut view, 20, FULL);
        view.video.as_mut().unwrap().report(at(0.0));
        clock.run(&mut view, 20, FULL);
        let watched = |view: &View| view.video.as_ref().unwrap().watched_pct().unwrap();
        assert!((watched(&view) - 20.0).abs() < 0.2, "{}", watched(&view));
        // Playing on behind another window.
        clock.run(&mut view, 30, HIDDEN);
        assert!((watched(&view) - 20.0).abs() < 0.2);
        // Double speed covers twice as much.
        view.video.as_mut().unwrap().report(Playback {
            rate: 2.0,
            ..at(80.0)
        });
        clock.run(&mut view, 5, FULL);
        assert!((watched(&view) - 30.0).abs() < 0.3, "{}", watched(&view));
        let row = view.row("video-player", false, view.stretch.as_ref().unwrap());
        assert_eq!((row.kind.as_str(), row.duration_s), ("video", Some(100.0)));
    }

    #[test]
    fn sleep_is_not_viewing() {
        let mut view = view(FULL);
        let mut clock = Clock::new(&view);
        clock.run(&mut view, 10, FULL);
        clock.at += Duration::from_secs(8 * 3600);
        clock.now += chrono::Duration::hours(8);
        let ended = view.credit(clock.at, clock.now).expect("the gap ends it");
        assert_eq!(ended.visible, 10.0);
        assert_eq!((ended.end - ended.start).num_seconds(), 10);
    }

    #[test]
    fn long_viewing_is_written_in_hourly_pieces() {
        let mut view = view(FULL);
        let mut clock = Clock::new(&view);
        let ended = clock.run(&mut view, 2 * 3600 + 60, FULL);
        assert_eq!(ended.len(), 2);
        assert_eq!(view.stretch.unwrap().visible, 60.0);
    }

    #[test]
    fn a_row_reads_back_and_flicked_past_pictures_are_left_out() {
        let dir = scratch("rows");
        let mut view = view(Seen {
            fraction: 0.5,
            focused: true,
            idle: 0.0,
        });
        let seen = view.seen;
        let mut clock = Clock::new(&view);
        clock.run(&mut view, 12, seen);
        let row = view.row("image-viewer", false, view.stretch.as_ref().unwrap());
        let brief = Row {
            visible_s: 0.1,
            ..row.clone()
        };
        append_rows(&dir, "image-viewer", &[row.clone(), brief]);

        let month = &row.start[..7];
        let text =
            fs::read_to_string(dir.join(format!("views-image-viewer-{month}.jsonl"))).unwrap();
        let back: Vec<Row> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back, vec![row]);
        assert_eq!(back[0].visible_pct, 50.0);
        assert!(back[0].focused);
        for absent in ["agent", "recovered", "kind", "playing_s", "frame_s"] {
            assert!(
                !text.contains(absent),
                "{absent} has no place in an image row"
            );
        }
    }

    #[test]
    fn an_orphaned_stretch_is_adopted_once_and_a_live_one_is_left_alone() {
        let dir = scratch("orphans");
        let mut view = view(FULL);
        let mut clock = Clock::new(&view);
        clock.run(&mut view, 40, FULL);
        let row = view.row("image-viewer", false, view.stretch.as_ref().unwrap());

        let beacon = dir.join("open").join("image-viewer-1.jsonl");
        fs::create_dir_all(beacon.parent().unwrap()).unwrap();
        let mut owner = open_exclusive(&beacon, true).unwrap();
        owner.write_all(lines(&[row.clone()]).as_bytes()).unwrap();

        let log = dir.join(format!("views-image-viewer-{}.jsonl", &row.start[..7]));
        let logger = Logger::new("image-viewer", dir.clone());
        logger.adopt_orphans();
        assert!(!log.exists(), "its owner is alive");

        drop(owner);
        logger.adopt_orphans();
        logger.adopt_orphans();
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(serde_json::from_str::<Row>(text.trim()).unwrap().recovered);
        assert!(!beacon.exists());
    }

    /// `cargo test look_cost -- --ignored --nocapture`: the price of one look, live.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn look_cost() {
        let started = Instant::now();
        for _ in 0..200 {
            desktop::look(&[1]);
        }
        println!("{:?} per look", started.elapsed() / 200);
    }

    #[test]
    fn monitors_count_as_off_from_arming_until_the_session_closes() {
        let armed = r#"{"kind":"wake_completed","ts":1}
{"kind":"armed","ts":5}
{"kind":"shutdown","ts":6}
{"kind":"wake","ts":7}
{"kind":"input_presence","ts":8}"#;
        assert_eq!(guard_armed_at(armed), Some(5));
        for close in ["wake_completed", "disarmed", "gaveup"] {
            let closed =
                format!("{armed}\n{{\"kind\":\"{close}\",\"ts\":9}}\n{{\"kind\":\"diagnostics\"}}");
            assert_eq!(guard_armed_at(&closed), None, "{close}");
        }
        // Nothing, a line cut off at the start of the tail, or one still being written.
        assert_eq!(guard_armed_at(""), None);
        assert_eq!(guard_armed_at("ed\",\"ts\":4}\n{\"kind\":\"arm"), None);
    }

    #[test]
    fn the_collector_only_vouches_while_it_is_alive() {
        let now = Local::now();
        let beat = |age: i64, presence: &str| {
            let ts = (now - chrono::Duration::seconds(age)).to_rfc3339();
            format!(r#"{{"ts":"{ts}","presence":"{presence}"}}"#)
        };
        assert!(heartbeat_is_active(&beat(10, "app_focus"), now));
        assert!(!heartbeat_is_active(&beat(10, "idle"), now));
        assert!(!heartbeat_is_active(&beat(600, "app_focus"), now));
        assert!(!heartbeat_is_active("not json", now));
    }
}
