# Video Player

Minimalist desktop video player built with Tauri 2 and vanilla HTML/CSS/JS. Dark theme, no native chrome, custom title bar.

## Features

- Drag-and-drop to open, or use the file picker
- Folder navigation — cycle through videos in the same directory (sorted by date)
- A-B section loop — drag markers on the seekbar to set a region, loop it, or export it via ffmpeg
  - **Crop** — drag the on-video box to frame the exported clip (re-encoded; no crop = lossless stream-copy)
  - **No Audio** — strip the audio track from the exported clip (session-only toggle, resets to off on restart)
- Auto-transcode — unsupported codecs (e.g. HEVC, AV1) trigger an automatic ffmpeg re-encode to H.264
- Playback speed control (0.25×–4×) with a drag-reset marker
- Frame-by-frame stepping (`,` / `.`), with the frame duration measured from the stream
- **Precision seek** — a second, frame-exact seek layer just above the main seekbar
  (the main bar, arrows and `,` / `.` are unchanged; this sits beside them). It shows
  while paused or while the main seekbar is dragged — during playback only the main bar
  is visible. The **Frame** button (or `P`) turns it off altogether:
  - a frame ruler centred on the frame on screen — click or drag to pick a frame, hold
    at either end to scroll, wheel = ±1 frame (Shift ×10), Ctrl+wheel zooms; keyframes
    are marked in amber and the A-B section is shaded
  - frame number + millisecond time readout; click it (or `G`) to jump to a frame
    (`123`), a relative step (`+10` / `-10`) or a time (`1:23.456`, `83.5s`)
  - every frame's real timestamp comes from `ffprobe`, so frame N is exact — including
    variable-frame-rate recordings — and each landing is checked against the frame
    actually presented. Without ffprobe it falls back to a rate grid and says `~`
- **Recently opened** — `R`, the clock button, or *Open recent…* in an empty player. No title
  is shown before the list is opened. A video passed with `N` / `B` or autoplay counts once it
  has been stayed with for 5 s; one that is not on disk just now is left out
- **A file that stops being readable** is opened again at the same place by itself. If that
  does not work, the player says why, and play or a seek tries again. Each case is noted in
  `%APPDATA%\com.slaur.video-player\source-failures.log`
- **Popped-out frames** — `E` or the pop-out button opens the frame on screen in its own
  floating window, for a closer look or side-by-side comparison. Frames line up beside the
  player, leave the focus on it, and open at full resolution. Focusing the player brings its
  frames forward with it; to keep them above everything, right-click one → Always on top. A
  frame dragged to another monitor takes the size of the frames already there. A frame already out is raised
  instead of opened twice; at most 16 at once (all player windows together). The counter
  button (`Shift+E`) minimizes them all / brings them back, `✕` closes them all, and they
  close with the player window they came from
- Sidecar subtitles — a `.srt` / `.vtt` beside the video (`Clip.srt`, `Clip.en.vtt`), toggled with `S`
- Zoom and pan — `Ctrl`+wheel zooms toward the cursor (up to 20×), drag to pan, `C` resets
- Zoom-to-fill mode with mouse panning
- Mute, volume, loop, autoplay settings
- Settings and a searchable list of every key — the cog in the title bar, or `?` / `F1` straight to the keys
- Themes — cog → Theme: Onyx +2 and others, plus a highlight colour, shared with the other daily apps or kept for this one
- Single instance — opening a video while the player is running gives it a window of its
  own in the same process (or uses a window that is still empty)
- Windows file association registration script

## Prerequisites

- [Rust](https://rustup.rs/) (stable)
- [Node.js](https://nodejs.org/) 18+
- [Tauri v2 prerequisites](https://tauri.app/start/prerequisites/) (WebView2 on Windows)
- **Optional:** `ffmpeg` / `ffprobe` on PATH — required for transcoding and A-B section export; `ffprobe` makes precision seek frame-exact

## Development

```sh
npm install
npm run dev        # tauri dev (hot-reload frontend, recompiles Rust on change)
npm run build      # tauri build — produces installer in src-tauri/target/release/bundle
npm run check      # syntax-check the JS files
```

## Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `Space` | Play / Pause |
| `←` / `→` | Seek ±5 s × speed (1.25 s at 0.25×, 10 s at 2×) |
| `,` / `.` | Step one frame back / forward (pauses) |
| `Shift+←` / `Shift+→` | Precision: exactly one frame back / forward (pauses) |
| `Ctrl+Shift+←` / `Ctrl+Shift+→` | Precision: 10 frames back / forward |
| `G` | Precision: go to a frame or time |
| `P` | Precision seek bar on / off — same as the Frame button (remembered) |
| `R` | Recently opened videos |
| `E` | Pop out the frame on screen |
| `Shift+E` | Minimize all popped-out frames / bring them back |
| `S` | Toggle subtitles (when a sidecar file exists) |
| `Ctrl`+wheel / drag | Zoom toward the cursor / pan while zoomed |
| `C` | Reset zoom and pan |
| `↑` / `↓` | Volume ±10% |
| `Ctrl+↑` / `Ctrl+↓` | Speed ±0.25× (snaps to 0.25× steps) |
| `[` / `]` | Speed −/+ 0.05× |
| `0` or `Ctrl+0` | Normal speed (1×) |
| `F` | Toggle fullscreen |
| `L` | Toggle loop |
| `A` | Toggle auto-switch to next video |
| `Shift+A` | Toggle autoplay on switch |
| `N` / `B` | Next / Previous in folder |
| `M` | Toggle mute |
| `Z` | Toggle zoom-to-fill |
| `X` | Re-center pan (zoom mode) |
| `Shift+Q` | Hide all UI |
| `Esc` | Exit fullscreen / zoom / no-UI mode |

## Project Structure

```
src/
  index.html      # Single-page shell, all UI markup
  styles.css      # All styling — dark theme, layout, controls
  api.js          # window.videoAPI — thin wrapper over Tauri invoke/listen calls
  renderer.js     # All UI logic — playback, seek, drag-drop, keyboard shortcuts
  frame-view.*    # The page of a popped-out frame window
  themes.js/.css  # Themes and their picker — COPIES from ../app-styles, see Themes below

src-tauri/
  src/
    lib.rs        # All Tauri commands — folder listing, ffmpeg transcode,
                  # codec detection (MP4 box parser), settings, window ops
    frames.rs     # Popped-out frame windows — claiming, placement, minimize/close all
    recent.rs     # The recently opened videos (recent.json)
    clipboard.rs  # Copying a frame as an image
    shared_style.rs # Keeps the theme in step with the other apps — a copy from ../app-styles
    main.rs       # Tauri entry point (calls lib::run)
  tauri.conf.json # App config — window size, CSP, asset protocol
  Cargo.toml      # Rust dependencies
  capabilities/   # Tauri permission manifests
  icons/          # App icons for all platforms

register-windows-default-app.cmd   # Run once after building to register
                                    # the app as a selectable Windows default
                                    # for video file types
```

## Architecture Notes

- **No bundler.** The frontend is plain HTML/CSS/JS loaded directly from `src/`. Script tags in `index.html` load `api.js` then `renderer.js`.
- **IPC pattern.** `api.js` exposes `window.videoAPI` — a thin façade over `tauri.core.invoke` and `tauri.event.listen`. `renderer.js` only talks to Tauri through this object.
- **Folder cache.** The Rust backend caches directory listings for 60 s with mtime validation so rapid folder navigation doesn't hammer the filesystem.
- **Transcoding.** When the browser reports a codec error (MediaError code 3 or 4), the frontend calls `transcode_file`. Rust spawns ffmpeg, streams progress events via `video-transcode-progress`, and returns the temp output path when done. The temp file is cleaned up on close or when a new video loads.
- **Settings** are stored as JSON in the OS app-data directory (`AppHandle::path().app_data_dir()`).

## Themes

The themes live in the sibling project `app-styles`. To add one, add a line to
`app-styles/src/themes.js` (its README, "Adding a style", has the format), run `node sync.mjs`
there and rebuild. The picker lists it by itself. An edit to `src/themes.js` here is lost at the next sync.

In this app's CSS a themable colour is written `var(--token, #original)`; "Original" sets no
tokens. The frame ruler is a canvas, so it asks `appStyle.colour()` and redraws on `stylechange`.

## Playback-state notes

Behaviours below were measured on this app's WebView2, and several look like bugs if you
do not know them:

- **`visibilitychange` never fires for a minimize or restore.** The page stays "visible"
  and video plays straight through a taskbar minimize. Minimized state is watched by a
  poll in `setup` instead.
- **`WebviewWindow::is_minimized()` goes stale.** After an external restore it keeps
  answering `true` indefinitely, so minimized state is read from `IsIconic` on Windows.
- **`WindowEvent::Resized` does not fire on minimize** (tao filters `SIZE_MINIMIZED`), but
  it does fire for maximize/restore, which is what keeps the titlebar button honest.
- **Positions are relative to an observed time origin, not to zero.** A stream whose
  timestamps start late cannot seek to 0 — the element clamps to where content actually
  begins — so the transport is drawn against that origin.
- **Duration may be `Infinity`** (e.g. a WebM muxed to a pipe). The total then reads
  `--:--` and the seekbar is disabled rather than showing a false `0:00`.
- **Embedded subtitle tracks are unreachable.** MKV subtitle streams and MP4 `mov_text`
  both surface as zero `textTracks`, which is why subtitle support is sidecar-only.
- **`Get-Process().MainWindowHandle` may return the single-instance plugin's hidden
  `<identifier>-sic` message window**, not the real one — worth knowing when scripting
  against the app. Match on the `Tauri Window` class instead.

## Viewing log

How long each video and popped-out frame was visible on screen is appended to
`%USERPROFILE%\media-views\views-video-player-YYYY-MM.jsonl` (rules: `src-tauri/src/view_log.rs`,
fields: `README.md` in that folder). Set `MEDIA_VIEW_LOG_DIR` to log somewhere else in tests.
