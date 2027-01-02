'use strict';

// ==============================
// Per-instance ephemeral state
// ==============================
const state = {
  filePath: null,
  folderFiles: [],
  mediaList: null,   // the files Personal Media Viewer opened this window with
  folderIndex: -1,
  loop: false,
  autoSwitch: false,
  autoplaySwitched: true,
  noUI: false,
  zoomFill: false,
  panX: 50,
  panY: 50,
  zoomFillPrevNoUI: false,
  // Free zoom/pan (Ctrl+wheel, drag, C resets): a transform on the <video> element.
  // tx/ty are fractions of the element's own size (always <= 0, top-left origin), so the
  // framing survives a window resize without any recomputation.
  zoom: 1,
  zoomTx: 0,
  zoomTy: 0,
  uiHideTimer: null,
  playbackRate: 1,
  tempFile: null,           // path of current transcoded temp file
  transcodeCancel: null,    // cleanup fn for transcode-progress listener
  transcodeInterrupted: null, // loadSequence of the video whose conversion a minimize stopped
  pausedForHiddenWindow: false,
  closing: false,
  sectionLoop: false,
  sectionStart: 0,
  sectionEnd: 0,
  stripAudio: false,        // strip audio from saved A-B cut — resets on restart (never persisted)
  cropActive: false,        // A-B crop framing overlay shown
  crop: { x: 0.1, y: 0.1, w: 0.8, h: 0.8 }, // normalized (0-1) crop rect, relative to the video frame
  timeOrigin: 0,            // lowest currentTime seen for this media (see the time model)
  originSeen: false,
  transcodedFrom: null,     // guards against transcoding the same file twice in a row
  subtitleUrls: [],         // blob URLs for the current file's sidecar tracks
  subtitlesOn: false,
};

// A crop is (re)set to this centered 80% inset each time a new file loads.
function defaultCrop() {
  return { x: 0.1, y: 0.1, w: 0.8, h: 0.8 };
}

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

// Per-video section positions remembered within the session (filePath → {start, end})
const sectionPositions = new Map();
// filePath → revision stamp, for files rewritten in place this session (see loadFile).
const fileRevisions = new Map();

const UI_HIDE_DELAY = 350; // ms — how long after mouse leaves before controls hide
const MIN_PLAYBACK_RATE = 0.25;
const MAX_PLAYBACK_RATE = 4;
const PLAYBACK_RATE_STEP = 0.05;
let loadSequence = 0;

// ==============================
// DOM References
// ==============================
const video         = document.getElementById('video');
const seekbar       = document.getElementById('seekbar');
const volumeBar     = document.getElementById('volume-bar');
const speedBar      = document.getElementById('speed-bar');
const btnPlay       = document.getElementById('btn-play');
const btnLoop       = document.getElementById('btn-loop');
const btnAutoSwitch = document.getElementById('btn-auto-switch');
const btnAutoplaySwitched = document.getElementById('btn-autoplay-switched');
const btnSpeedDown  = document.getElementById('btn-speed-down');
const btnSpeedReset = document.getElementById('btn-speed-reset');
const btnSpeedUp    = document.getElementById('btn-speed-up');
const speedBarMarker = document.querySelector('.speed-bar-marker');
const btnPrev       = document.getElementById('btn-prev');
const btnNext       = document.getElementById('btn-next');
const btnOpen       = document.getElementById('btn-open');
const btnOpenEmpty  = document.getElementById('btn-open-empty');
const btnFullscreen = document.getElementById('btn-fullscreen');
const btnMute       = document.getElementById('btn-mute');
const btnMinimize   = document.getElementById('btn-minimize');
const btnMaximize   = document.getElementById('btn-maximize');
const btnClose      = document.getElementById('btn-close');
const timeDisplay   = document.getElementById('time-display');
const filenameDisplay = document.getElementById('filename-display');
const playerContainer = document.getElementById('player-container');
const controls      = document.getElementById('controls');
const transcodeMsg  = document.getElementById('transcode-msg');
const transcodeBar  = document.getElementById('transcode-bar');
const transcodePct  = document.getElementById('transcode-pct');
const btnCancelTranscode  = document.getElementById('btn-cancel-transcode');
const btnSectionLoop      = document.getElementById('btn-section-loop');
const btnCrop             = document.getElementById('btn-crop');
const btnStripAudio       = document.getElementById('btn-strip-audio');
const btnSaveSection      = document.getElementById('btn-save-section');
const cropOverlay         = document.getElementById('crop-overlay');
const cropBox             = document.getElementById('crop-box');
const saveMsg             = document.getElementById('save-msg');
const sectionMarkers      = document.getElementById('section-markers');
const sectionMarkerStart  = document.getElementById('section-marker-start');
const sectionMarkerEnd    = document.getElementById('section-marker-end');
const sectionRegion       = document.getElementById('section-region');
const sectionDragTooltip  = document.getElementById('section-drag-tooltip');

// ==============================
// Maximize Button State
// ==============================
async function updateMaximizeBtn(isMax) {
  // □ = maximize, ⧉ = restore
  btnMaximize.textContent = isMax ? '\u29C9' : '\u25A1';
  btnMaximize.title = isMax ? 'Restore' : 'Maximize';
  btnMaximize.classList.toggle('is-restore', isMax); // the two glyphs need different sizes
}

window.videoAPI.isMaximized().then(updateMaximizeBtn);
window.videoAPI.onMaximizeChange(updateMaximizeBtn);

const titlebarDrag = document.getElementById('titlebar-drag');
titlebarDrag.addEventListener('mousedown', (e) => {
  if (e.button === 0) window.videoAPI.startWindowDrag();
});

let autoplaySwitchedManualChanges = 0;

function applyAutoplaySwitched(value) {
  state.autoplaySwitched = value;
  btnAutoplaySwitched.classList.toggle('active', state.autoplaySwitched);
  document.getElementById('set-autoplay-switched').checked = value;
}

async function loadAutoplaySwitchedSetting() {
  const manualChangesAtLoadStart = autoplaySwitchedManualChanges;
  try {
    const savedValue = await window.videoAPI.getAutoplaySwitched();
    if (manualChangesAtLoadStart === autoplaySwitchedManualChanges) {
      applyAutoplaySwitched(savedValue ?? true);
    }
  } catch {
    if (manualChangesAtLoadStart === autoplaySwitchedManualChanges) {
      applyAutoplaySwitched(true);
    }
  }
}

applyAutoplaySwitched(state.autoplaySwitched);
loadAutoplaySwitchedSetting();

// ==============================
// Load File
// ==============================
// Windows paths for one file can differ in case and separator (`C:\a\Clip.mp4`,
// `c:/a/clip.mp4`), and the CLI, drag-drop and the folder listing do not agree on which
// they produce. A plain indexOf misses on any mismatch, which silently kills prev/next.
function samePath(a, b) {
  return typeof a === 'string' && typeof b === 'string' &&
    a.replace(/\//g, '\\').toLowerCase() === b.replace(/\//g, '\\').toLowerCase();
}

function fileNameOf(filePath) {
  return filePath.split(/[\\/]/).pop();
}

function indexInFolder(files, filePath) {
  const exact = files.indexOf(filePath);
  return exact !== -1 ? exact : files.findIndex((candidate) => samePath(candidate, filePath));
}

// ==============================
// A list from Personal Media Viewer (media-list.js)
// ==============================
// The window steps through the files that were on that app's page, in its order and under its names, and follows its
// NSFW view: a video it hides is paused and covered here within half a second, and so are frames popped out of it.
// The window stays open. A file opened from anywhere else ends the list.
let listRevealed = null;   // a blurred video the user asked to see, this once
const isCovered = () => document.body.classList.contains('is-covered') || document.body.classList.contains('is-veiled');

// `lift`: whether a cover may also go. While the next video loads, the pixels are still the last one's.
function syncListCover(lift = true) {
  const shown = !state.mediaList ? 'show' : listRevealed === state.filePath ? 'show' : state.mediaList.shownAs(state.filePath);
  for (const [name, on] of [['is-covered', shown === 'hide'], ['is-veiled', shown === 'blur']]) {
    if (on || lift) document.body.classList.toggle(name, on);
  }
  if (isCovered()) video.pause();
}

function titleOf(filePath) {
  if (document.body.classList.contains('is-covered')) return '';
  return state.mediaList?.nameOf(filePath) || fileNameOf(filePath);
}

function showTitle() {
  const name = titleOf(state.filePath);
  filenameDisplay.textContent = name;
  document.title = (name ? name + ' — ' : '') + 'Video Player';
}

function followMediaList() {
  const list = state.mediaList;
  if (!list || !state.filePath) return;
  const before = isCovered();
  if (list.shownAs(state.filePath) === 'hide') listRevealed = null;
  syncListCover();
  state.folderFiles = list.files(state.filePath);
  state.folderIndex = navTargetIndex = indexInFolder(state.folderFiles, state.filePath);
  showTitle();
  if (before !== isCovered()) window.videoAPI.viewLogVideo(isCovered() ? null : state.filePath, 'auto');
  coverFrames();
}

function coverFrames() {
  const all = state.mediaList ? state.mediaList.all() : [];
  const as = wanted => all.filter(path => state.mediaList.shownAs(path) === wanted);
  window.videoAPI.coverFrames({ hidden: as('hide'), blurred: as('blur').filter(path => path !== listRevealed) });
}

function leaveMediaList() {
  if (!state.mediaList) return;
  state.mediaList.stop();
  state.mediaList = null;
  listRevealed = null;
}

async function openFromOutside(filePath) {
  const handed = await window.videoAPI.mediaList(filePath).catch(() => null);
  leaveMediaList();
  if (handed?.items?.length) state.mediaList = mediaList.create(handed, { live: window.videoAPI.mediaLive, changed: followMediaList });
  await loadFile(filePath, true);
}

document.getElementById('btn-list-reveal').addEventListener('click', () => {
  listRevealed = state.filePath;
  followMediaList();
  playVideoWhenReady();
});
video.addEventListener('play', () => { if (isCovered()) video.pause(); });

// `how` is for the viewing log: 'open' / 'next' / 'prev' = the user chose this video,
// 'auto' = the player did (auto-switch, the reload after a save over the source).
async function loadFile(filePath, forcePlay = false, fromNavigation = false, how = 'open') {
  if (!filePath) return;
  window.videoAPI.markWindowOccupied().catch(() => {});
  const sequence = ++loadSequence;
  // Every `await` below is a chance for a newer load to start and finish first. Without
  // this check the slower-resolving EARLIER request wins the race and assigns video.src
  // last, so the player ends up playing one file while state.filePath, the title and
  // folderIndex all describe another — and A-B save, transcode and codec lookup then act
  // on the wrong file. Measured: a slow folder listing did exactly that.
  const superseded = () => sequence !== loadSequence;

  // Cancel any running transcode and clean up its temp file
  if (state.transcodeCancel) { state.transcodeCancel(); state.transcodeCancel = null; }
  await window.videoAPI.cancelTranscode();
  if (superseded()) return;
  document.body.classList.remove('transcoding');

  // Save section positions for the video we're leaving
  if (state.sectionLoop && state.filePath) {
    sectionPositions.set(state.filePath, { start: state.sectionStart, end: state.sectionEnd });
  }

  const previousTemp = state.tempFile;
  state.tempFile = null;
  state.filePath = filePath;
  if (state.mediaList && !state.mediaList.has(filePath)) leaveMediaList();
  listRevealed = null;
  syncListCover(false);
  state.transcodedFrom = null;

  // Crop rect is resolution/framing-specific — start every new video fresh.
  state.crop = defaultCrop();
  if (state.cropActive) exitCrop();
  resetZoomPan();

  // Restore or reset section positions for the incoming video
  if (state.sectionLoop) {
    const saved = sectionPositions.get(filePath);
    state.sectionStart = saved ? saved.start : 0;
    state.sectionEnd   = saved ? saved.end   : 0; // 0 = unknown until loadedmetadata
  }

  // Convert to safe file:// URL (handles Windows backslashes, spaces, Unicode)
  let fileUrl = await window.videoAPI.getFileUrl(filePath);
  if (superseded()) return;
  // A file this window rewrote (A-B save over its source) keeps its path, so its asset
  // URL is unchanged and WebView2 serves the OLD bytes from cache — measured: a 7 s cut
  // reloaded as the 10 s original. A revision query makes it a new URL; the asset
  // protocol ignores the query.
  const revision = fileRevisions.get(filePath);
  if (revision) fileUrl += (fileUrl.includes('?') ? '&' : '?') + 'rev=' + revision;

  resetTimeModel();
  resetRecovery(forcePlay || state.autoplaySwitched);
  clearSubtitles();
  updateTimelineDisplay();
  loadedHow = how;
  video.src = fileUrl;
  video.load();
  video.playbackRate = state.playbackRate;
  video.defaultPlaybackRate = state.playbackRate;
  resetFine();
  startFrameProbe(filePath, sequence);

  // Only now is the old temp file unreferenced — deleting it while <video> still had it
  // open just failed silently on Windows and leaked the file into %TEMP%.
  if (previousTemp) window.videoAPI.cleanupTemp(previousTemp);

  // Extract just the filename for display
  showTitle();

  document.body.classList.add('has-video');

  if (forcePlay || state.autoplaySwitched) {
    playVideoWhenReady(sequence);
  }

  // Folder listing and subtitle lookup only feed the controls, so they run after
  // playback is under way rather than delaying it.
  const files = state.mediaList ? state.mediaList.files(filePath) : await window.videoAPI.getFolderFiles(filePath);
  if (superseded()) return;
  const queued = state.folderFiles[navTargetIndex];
  state.folderFiles = files;
  state.folderIndex = indexInFolder(files, filePath);
  // A navigation-driven load must NOT resync the target: the user may already be several
  // presses further along, and resetting here would strand the queued moves. Any other
  // way of opening a file (dialog, drop, CLI, handover) starts a fresh position.
  // It is a place in the OLD list though: a recording added since shifts every index, and
  // the next press then landed on the video already playing. So keep the file it meant.
  navTargetIndex = fromNavigation && queued ? indexInFolder(files, queued) : state.folderIndex;
  if (navTargetIndex < 0) navTargetIndex = state.folderIndex;

  await loadSubtitlesFor(filePath, sequence);
}

// ==============================
// Folder Navigation
// ==============================
let lastNavTime = 0;
let navTargetIndex = -1;      // where the user has asked to be, ahead of what has loaded
let navTimer = null;
let navHow = 'next';
const NAV_INTERVAL = 100; // ms — max 10 items/second

// The rate limit exists so a held key does not thrash the decoder and the filesystem.
// It used to enforce that by DROPPING every request inside the window, which loses the
// user's intent twice over:
//   - five Next presses in 150 ms advanced two files, not five (measured);
//   - auto-switch died on short clips, because `ended` arrives within 100 ms of the nav
//     that loaded them, so the advance was swallowed and the player sat paused forever.
// Coalescing keeps the same delivery rate but never discards a request: the target index
// moves immediately, and the load catches up.
function navigateFolder(delta, how = delta > 0 ? 'next' : 'prev') {
  if (!state.folderFiles.length) return;

  const base = navTargetIndex >= 0 ? navTargetIndex : state.folderIndex;
  const next = clamp(base + delta, 0, state.folderFiles.length - 1);
  if (next === base) return;              // already at the end of the folder
  navTargetIndex = next;
  navHow = how;

  const now = Date.now();
  const wait = NAV_INTERVAL - (now - lastNavTime);
  if (wait <= 0) {
    flushNavigation();
  } else if (!navTimer) {
    navTimer = setTimeout(flushNavigation, wait);
  }
}

function flushNavigation() {
  clearTimeout(navTimer);
  navTimer = null;
  if (navTargetIndex < 0 || navTargetIndex >= state.folderFiles.length) return;
  const target = state.folderFiles[navTargetIndex];
  if (!target || samePath(target, state.filePath)) return;
  lastNavTime = Date.now();
  loadFile(target, false, true, navHow);
}

// ==============================
// Play / Pause
// ==============================
function togglePlayPause() {
  if (!video.src) return;
  if (recovery.active) {          // it carries on, or not, once the file is open again
    recovery.play = !recovery.play;
    updatePlayBtn();
    return;
  }
  if (recovery.failed) {
    recoverSource({ again: true, play: true });
    return;
  }
  if (video.paused) {
    if (state.sectionLoop && isFinite(video.duration) && video.currentTime >= state.sectionEnd - 0.1) {
      video.currentTime = state.sectionStart;
      video.addEventListener('seeked', () => video.play().catch(() => {}), { once: true });
    } else {
      playVideoWhenReady();
    }
  } else {
    video.pause();
  }
}

// Before there is metadata, setting currentTime does not seek: it becomes the position the
// NEXT video starts at. → in an empty player made the first video open 5 s in.
function canSeek() {
  return video.readyState >= HTMLMediaElement.HAVE_METADATA;
}

function updatePlayBtn() {
  btnPlay.textContent = (recovery.active ? !recovery.play : video.paused) ? '\u25B6' : '\u23F8';
}

function playVideoWhenReady(sequence = loadSequence) {
  if (!video.src) return;

  if (video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) {
    if (sequence === loadSequence) video.play().catch(() => {});
    return;
  }

  // A file that never becomes ready (unsupported codec, corrupt) used to leave this
  // listener attached forever, so rapid switching through bad files piled them up.
  // The AbortController tears down whichever arm resolves first.
  //
  // Note `emptied` is deliberately NOT a terminator: video.load() fires it immediately
  // after this runs, which would cancel the pending play before the file ever loads.
  const done = new AbortController();
  video.addEventListener('loadeddata', () => {
    done.abort();
    if (sequence === loadSequence) video.play().catch(() => {});
  }, { signal: done.signal });
  video.addEventListener('error', () => done.abort(), { signal: done.signal });
}

// ==============================
// Timeline Display
// ==============================
// ==============================
// Time model
// ==============================
// Three media shapes broke the old "currentTime / duration" arithmetic outright:
//
//  - Unknown duration (a WebM muxed to a pipe reports Infinity). The transport showed
//    "0:00 / 0:00" with a dead seekbar while the video played perfectly.
//  - Sub-second clips. formatTime floors to whole seconds, so a 0.3 s clip also read
//    "0:00 / 0:00" — indistinguishable from no file loaded, with the bar at 100%.
//  - A stream whose timestamps start late (PTS at ~100 s). A 6 s clip reported a
//    duration of 1:44, opened at 97% of the bar, and `currentTime = 0` landed at 100.5 s
//    because the element clamps to where content actually starts.
//
// So positions are kept relative to an observed origin rather than to zero. The origin
// is the lowest currentTime this media has been seen at; seeking toward the start
// reveals the true value through the element's own clamping, so it self-corrects.
function resetTimeModel() {
  state.timeOrigin = 0;
  state.originSeen = false;
}

// Returns true when the origin moved, so callers can refresh a display that was drawn
// against the old one — the total is derived from it, and it is usually learned a beat
// after the first paint.
function noteTimeOrigin() {
  const t = video.currentTime;
  if (!isFinite(t)) return false;
  if (state.originSeen && t >= state.timeOrigin) return false;
  // Ignore the bogus pre-roll value some containers report before duration settles
  // (measured: currentTime === duration at loadedmetadata on a late-PTS file).
  if (!state.originSeen && isFinite(video.duration) && t >= video.duration) return false;
  state.timeOrigin = t;
  state.originSeen = true;
  return true;
}

// Seconds of content available, or null when the media has not said.
function playableDuration() {
  const duration = video.duration;
  // While a lost file is opened again its length has not changed.
  if (recovery.active && !(duration > 0)) return recovery.span;
  if (!duration || !isFinite(duration) || isNaN(duration)) return null;
  const span = duration - state.timeOrigin;
  return span > 0 ? span : duration;
}

function playablePosition() {
  const time = recovery.active ? recovery.at : video.currentTime;
  return clamp(time - state.timeOrigin, 0, playableDuration() ?? Infinity);
}

// Maps a 0-1 fraction of the bar onto a real currentTime.
function timeAtFraction(fraction) {
  const span = playableDuration();
  if (span === null) return null;
  return state.timeOrigin + clamp(fraction, 0, 1) * span;
}

// The way back: where on the bar, in percent, a currentTime sits.
function percentAtTime(time) {
  const span = playableDuration();
  return span === null ? 0 : clamp((time - state.timeOrigin) / span, 0, 1) * 100;
}

function updateTimelineDisplay() {
  // While the pointer holds the thumb, the bar belongs to the user. `isScrubbing` was
  // assigned for exactly this and then never read, so playback kept rewriting the thumb
  // out from under the drag. The time readout still tracks, so the position is visible.
  const owned = isScrubbing;
  const span = playableDuration();
  const position = playablePosition();

  if (span === null) {
    // Duration genuinely unknown. Keep the elapsed readout live — it is real
    // information — and say so about the total rather than claiming 0:00.
    seekbar.value = 0;
    seekbar.style.setProperty('--seek-fill', '0%');
    seekbar.disabled = true;
    timeDisplay.textContent = video.src
      ? formatTime(position) + ' / --:--'
      : '0:00 / 0:00';
    return;
  }

  seekbar.disabled = false;
  timeDisplay.textContent = formatTime(position, span) + ' / ' + formatTime(span, span);
  if (owned) return;
  const pct = clamp((position / span) * 100, 0, 100);
  seekbar.value = Math.round((pct / 100) * 10000);
  seekbar.style.setProperty('--seek-fill', pct.toFixed(2) + '%');
}

// ==============================
// Playback Speed
// ==============================
function clampPlaybackRate(rate) {
  return Math.min(MAX_PLAYBACK_RATE, Math.max(MIN_PLAYBACK_RATE, rate));
}

function formatPlaybackRate(rate) {
  return Number(rate.toFixed(2)).toString() + 'x';
}

function updateSpeedControls(skipSliderUpdate = false) {
  if (!skipSliderUpdate) {
    speedBar.value = state.playbackRate.toFixed(2);
  }
  btnSpeedReset.textContent = formatPlaybackRate(state.playbackRate);
  btnSpeedReset.classList.toggle('active', state.playbackRate !== 1);
  btnSpeedDown.disabled = state.playbackRate <= MIN_PLAYBACK_RATE;
  btnSpeedUp.disabled = state.playbackRate >= MAX_PLAYBACK_RATE;

  // Track the thumb's centre, which is inset by half the thumb (see .speed-bar-marker
  // in styles.css) — a flat percentage of the track leaves the fill short of the thumb.
  const f = (state.playbackRate - MIN_PLAYBACK_RATE) / (MAX_PLAYBACK_RATE - MIN_PLAYBACK_RATE);
  speedBar.style.setProperty(
    '--speed-fill',
    `calc(${f.toFixed(4)} * (100% - var(--thumb)) + var(--thumb) / 2)`
  );
}

function setPlaybackRate(rate, fromSlider = false) {
  state.playbackRate = Number(clampPlaybackRate(rate).toFixed(2));
  // The default too: every video.load() falls back to it, and `ratechange` would then take
  // that for the user's choice (a save over the source reset the speed).
  video.defaultPlaybackRate = state.playbackRate;
  video.playbackRate = state.playbackRate;
  updateSpeedControls(fromSlider);
}

function adjustPlaybackRate(delta) {
  setPlaybackRate(state.playbackRate + delta);
}

// ←/→ jump 5 s of watching time at the current speed, i.e. 5 × rate of video time.
const SEEK_STEP_BASE_SECONDS = 5;
function seekStepSeconds() {
  return SEEK_STEP_BASE_SECONDS * state.playbackRate;
}

// Ctrl+↑/↓: coarse steps that land on the 0.25× grid, so 1.05× → 1.25× (not 1.30×).
// [ and ] stay the fine 0.05× nudge.
const PLAYBACK_RATE_COARSE_STEP = 0.25;
function stepPlaybackRateCoarse(direction) {
  const units = state.playbackRate / PLAYBACK_RATE_COARSE_STEP;
  const next = direction > 0
    ? Math.floor(units + 1e-6) + 1
    : Math.ceil(units - 1e-6) - 1;
  setPlaybackRate(next * PLAYBACK_RATE_COARSE_STEP);
}

// ==============================
// Loop
// ==============================
// Native video.loop must stay OFF while an A-B section is active: the browser
// seeks to 0 (the true start) when playback hits video.duration, which bypasses
// the section boundaries entirely. When a section is set, looping is handled
// manually by the timeupdate/ended logic so the markers are always respected.
function applyLoopMode() {
  video.loop = state.loop && !state.sectionLoop;
}

function toggleLoop() {
  state.loop = !state.loop;
  applyLoopMode();
  btnLoop.classList.toggle('active', state.loop);
}

// ==============================
// Section Loop (A-B)
// ==============================
function updateSectionMarkers() {
  if (playableDuration() === null) return;
  const startPct = percentAtTime(state.sectionStart);
  const endPct   = percentAtTime(state.sectionEnd);
  sectionMarkerStart.style.left = startPct.toFixed(3) + '%';
  sectionMarkerEnd.style.left   = endPct.toFixed(3)   + '%';
  sectionRegion.style.left      = startPct.toFixed(3) + '%';
  sectionRegion.style.width     = (endPct - startPct).toFixed(3) + '%';
  scheduleFineDraw();   // the precision ruler shades the same section
}

// A section end not chosen yet is the end of the video, once that is known. Until then it
// is Infinity: as 0 it made → jump to the start and playback stop at once.
function settleSectionEnd() {
  if (state.sectionEnd > 0 && isFinite(state.sectionEnd)) return;
  state.sectionEnd = video.duration > 0 ? video.duration : Infinity;
}

function enableSectionLoop() {
  const saved = sectionPositions.get(state.filePath);
  state.sectionStart = saved ? saved.start : 0;
  state.sectionEnd   = saved ? saved.end : 0;
  if (isFinite(video.duration)) state.sectionEnd = Math.min(state.sectionEnd, video.duration);
  settleSectionEnd();
  state.sectionLoop = true;
  applyLoopMode();
  document.body.classList.add('section-loop-active');
  btnSectionLoop.classList.add('active');
  updateSectionMarkers();
}

function disableSectionLoop() {
  if (state.filePath) {
    sectionPositions.set(state.filePath, { start: state.sectionStart, end: state.sectionEnd });
  }
  state.sectionLoop = false;
  applyLoopMode();
  document.body.classList.remove('section-loop-active');
  btnSectionLoop.classList.remove('active');
  if (state.cropActive) exitCrop(); // crop controls live inside the A-B group
}

function toggleSectionLoop() {
  if (state.sectionLoop) {
    disableSectionLoop();
  } else {
    enableSectionLoop();
  }
}

// ==============================
// A-B Crop (framing overlay)
// ==============================
// The crop rect (state.crop) is stored normalized to the video frame (0-1), so it
// is display-independent. The overlay is positioned over the letterboxed content
// rect (object-fit: contain), so those normalized coords map straight onto it.
function getContentRect() {
  const cw = playerContainer.clientWidth;
  const ch = playerContainer.clientHeight;
  const vw = video.videoWidth || 16;
  const vh = video.videoHeight || 9;
  const scale = Math.min(cw / vw, ch / vh);
  const w = vw * scale;
  const h = vh * scale;
  // The free zoom transforms the element (top-left origin), so the picture on screen is
  // the letterboxed rect scaled by z and shifted by (tx, ty) of the container size.
  const z = state.zoom;
  return {
    left: ((cw - w) / 2) * z + state.zoomTx * cw,
    top: ((ch - h) / 2) * z + state.zoomTy * ch,
    width: w * z,
    height: h * z,
  };
}

function positionCropBox() {
  cropBox.style.left   = (state.crop.x * 100).toFixed(3) + '%';
  cropBox.style.top    = (state.crop.y * 100).toFixed(3) + '%';
  cropBox.style.width  = (state.crop.w * 100).toFixed(3) + '%';
  cropBox.style.height = (state.crop.h * 100).toFixed(3) + '%';
}

function updateCropOverlay() {
  if (!state.cropActive) return;
  const rect = getContentRect();
  cropOverlay.style.left   = rect.left + 'px';
  cropOverlay.style.top    = rect.top + 'px';
  cropOverlay.style.width  = rect.width + 'px';
  cropOverlay.style.height = rect.height + 'px';
  positionCropBox();
}

function startCropDrag(mode, handle) {
  return (e) => {
    e.preventDefault();
    e.stopPropagation();
    const rect = cropOverlay.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) return;
    const startX = e.clientX;
    const startY = e.clientY;
    const orig = { ...state.crop };
    const minW = Math.min(0.5, 24 / rect.width);   // min box size, in normalized units
    const minH = Math.min(0.5, 24 / rect.height);

    const onMove = (ev) => {
      const dx = (ev.clientX - startX) / rect.width;
      const dy = (ev.clientY - startY) / rect.height;
      if (mode === 'move') {
        state.crop.x = clamp(orig.x + dx, 0, 1 - orig.w);
        state.crop.y = clamp(orig.y + dy, 0, 1 - orig.h);
      } else {
        let left = orig.x, top = orig.y, right = orig.x + orig.w, bottom = orig.y + orig.h;
        if (handle.includes('w')) left   = clamp(orig.x + dx, 0, right - minW);
        if (handle.includes('e')) right  = clamp(right + dx, left + minW, 1);
        if (handle.includes('n')) top    = clamp(orig.y + dy, 0, bottom - minH);
        if (handle.includes('s')) bottom = clamp(bottom + dy, top + minH, 1);
        state.crop.x = left;
        state.crop.y = top;
        state.crop.w = right - left;
        state.crop.h = bottom - top;
      }
      positionCropBox();
    };

    const onUp = () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
    };

    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
  };
}

function enterCrop() {
  state.cropActive = true;
  document.body.classList.add('crop-active');
  btnCrop.classList.add('active');
  updateCropOverlay();
}

function exitCrop() {
  state.cropActive = false;
  document.body.classList.remove('crop-active');
  btnCrop.classList.remove('active');
}

function toggleCrop() {
  if (state.cropActive) {
    exitCrop();
  } else {
    enterCrop();
  }
}

// Resolve the crop for saving as fractions (0-1) of the video frame. Fractions (not
// pixels) go to the backend so ffmpeg evaluates them against the coded frame — correct
// even for anamorphic sources — and forces even dimensions itself. Returns null when
// the rect covers (essentially) the whole frame, so a full-frame "crop" saves via
// lossless stream-copy instead of a pointless re-encode.
function computeCrop() {
  if (!video.videoWidth || !video.videoHeight) return null;
  let { x, y, w, h } = state.crop;
  x = clamp(x, 0, 1);
  y = clamp(y, 0, 1);
  w = clamp(w, 0, 1 - x);
  h = clamp(h, 0, 1 - y);
  if (w <= 0 || h <= 0) return null;
  if (x <= 0.002 && y <= 0.002 && w >= 0.998 && h >= 0.998) return null;
  return { x, y, w, h };
}

// ==============================
// Strip Audio (save option)
// ==============================
function toggleStripAudio() {
  state.stripAudio = !state.stripAudio;
  btnStripAudio.classList.toggle('active', state.stripAudio);
}

// ==============================
// Switch / Autoplay
// ==============================
function toggleAutoSwitch() {
  state.autoSwitch = !state.autoSwitch;
  btnAutoSwitch.classList.toggle('active', state.autoSwitch);
}

async function toggleAutoplaySwitched() {
  autoplaySwitchedManualChanges += 1;
  const next = !state.autoplaySwitched;
  applyAutoplaySwitched(next);
  await window.videoAPI.setAutoplaySwitched(next).catch(() => {});
}

// ==============================
// UI Visibility (hover show/hide)
// ==============================
function showUI() {
  clearTimeout(state.uiHideTimer);
  if (state.noUI || state.zoomFill) return;
  document.body.classList.add('ui-visible');
}

function scheduleHideUI() {
  clearTimeout(state.uiHideTimer);
  state.uiHideTimer = setTimeout(() => {
    document.body.classList.remove('ui-visible');
  }, UI_HIDE_DELAY);
}

// ==============================
// No-UI Mode (Shift+Q)
// ==============================
function toggleNoUI() {
  state.noUI = !state.noUI;
  document.body.classList.toggle('no-ui', state.noUI);
  if (!state.noUI) {
    showUI();
    scheduleHideUI();
  } else {
    clearTimeout(state.uiHideTimer);
    document.body.classList.remove('ui-visible');
  }
}

// ==============================
// Zoom-to-Fill Mode
// ==============================
function applyPan() {
  video.style.setProperty('--pan-x', state.panX.toFixed(2) + '%');
  video.style.setProperty('--pan-y', state.panY.toFixed(2) + '%');
}

function recenterPan() {
  state.panX = 50;
  state.panY = 50;
  applyPan();
}

function enterZoomFill() {
  state.zoomFillPrevNoUI = state.noUI;
  state.zoomFill = true;
  clearTimeout(state.uiHideTimer);
  document.body.classList.remove('ui-visible');
  document.body.classList.add('zoom-fill');
  applyPan();
}

function exitZoomFill() {
  state.zoomFill = false;
  isPanning = false;
  document.body.classList.remove('zoom-fill');
  document.body.classList.remove('panning');
  if (!state.zoomFillPrevNoUI) {
    showUI();
    scheduleHideUI();
  }
}

function toggleZoomFill() {
  if (state.zoomFill) {
    exitZoomFill();
  } else {
    enterZoomFill();
  }
}

// ==============================
// Free Zoom / Pan (Ctrl+wheel, drag, C)
// ==============================
const ZOOM_MAX = 20;

// Keep the element covering the container: with a top-left origin and z >= 1 the shift
// may range from (1 - z) to 0 of the element's size on each axis.
function clampZoomPan() {
  state.zoom = clamp(state.zoom, 1, ZOOM_MAX);
  state.zoomTx = clamp(state.zoomTx, 1 - state.zoom, 0);
  state.zoomTy = clamp(state.zoomTy, 1 - state.zoom, 0);
}

function applyZoomPan() {
  clampZoomPan();
  if (state.zoom === 1) {
    video.style.transform = '';
  } else {
    // translate % resolves against the element's own (untransformed) box.
    video.style.transform =
      `translate(${(state.zoomTx * 100).toFixed(4)}%, ${(state.zoomTy * 100).toFixed(4)}%) ` +
      `scale(${state.zoom.toFixed(4)})`;
  }
  document.body.classList.toggle('zoomed', state.zoom > 1);
  updateCropOverlay();
}

// Zoom by `factor`, keeping the picture point under (clientX, clientY) fixed on screen.
function zoomAt(factor, clientX, clientY) {
  const rect = playerContainer.getBoundingClientRect();
  if (rect.width === 0 || rect.height === 0) return;
  const px = (clientX - rect.left) / rect.width;    // cursor, as a fraction of the box
  const py = (clientY - rect.top) / rect.height;
  const z0 = state.zoom;
  const z1 = clamp(z0 * factor, 1, ZOOM_MAX);
  if (z1 === z0) return;
  // The element point under the cursor is (p - t) / z; keep it under the cursor at z1.
  state.zoomTx = px - (px - state.zoomTx) * (z1 / z0);
  state.zoomTy = py - (py - state.zoomTy) * (z1 / z0);
  state.zoom = z1;
  applyZoomPan();
}

function resetZoomPan() {
  state.zoom = 1;
  state.zoomTx = 0;
  state.zoomTy = 0;
  applyZoomPan();
}

// ==============================
// Time Formatting
// ==============================
// `scale` is the length of the material being timed. Under ten seconds the readout gains
// a decimal, because whole-second resolution renders every short clip as "0:00 / 0:00" —
// which is exactly what the empty player shows.
function formatTime(secs, scale = Infinity) {
  if (!isFinite(secs) || isNaN(secs)) return '0:00';
  if (secs < 0) secs = 0;
  if (isFinite(scale) && scale > 0 && scale < 10) {
    return `0:${secs.toFixed(1).padStart(4, '0')}`;
  }
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  const s = Math.floor(secs % 60);
  if (h > 0) {
    return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
  }
  return `${m}:${String(s).padStart(2, '0')}`;
}

// ==============================
// Mute Button
// ==============================
// The slider is a view of video.volume, so it is refreshed from the element on every
// volumechange. It used to be written only by the handlers that also changed the volume,
// so any other route left the thumb showing a volume the player was not at.
function syncVolumeControls() {
  const shown = video.muted ? 0 : Math.round(video.volume * 100);
  if (Number(volumeBar.value) !== shown) volumeBar.value = shown;
  updateMuteBtn();
}

function updateMuteBtn() {
  if (video.muted || video.volume === 0) {
    btnMute.textContent = '\uD83D\uDD07'; // 🔇
  } else if (video.volume < 0.5) {
    btnMute.textContent = '\uD83D\uDD09'; // 🔉
  } else {
    btnMute.textContent = '\uD83D\uDD0A'; // 🔊
  }
}

// ==============================
// Open File Dialog
// ==============================
async function openFileDialog() {
  const filePath = await window.videoAPI.openFile();
  if (filePath) loadFile(filePath);
}

// ==============================
// Recently Opened
// ==============================
// The list is read, and its titles put into the page, only when the user asks for it.
const btnRecent      = document.getElementById('btn-recent');
const btnRecentEmpty = document.getElementById('btn-recent-empty');
const btnRecentClear = document.getElementById('btn-recent-clear');
const recentPanel    = document.getElementById('recent-panel');
const recentList     = document.getElementById('recent-list');
const recentNone     = document.getElementById('recent-none');

// Going through a folder with N or autoplay is not opening each video on the way: those
// count once they have been stayed with.
const RECENT_AFTER_MS = 5000;
let recentTimer = null;
let recentNoted = null;

video.addEventListener('loadeddata', () => {
  const path = state.filePath;
  clearTimeout(recentTimer);
  if (!path || path === recentNoted) return;
  const note = () => {
    recentNoted = path;
    window.videoAPI.addRecentVideo(path);
  };
  if (loadedHow === 'open') note();
  else recentTimer = setTimeout(() => { if (state.filePath === path) note(); }, RECENT_AFTER_MS);
});

function formatOpened(ms) {
  const then = new Date(ms);
  const today = new Date().setHours(0, 0, 0, 0);
  const time = `${then.getHours()}:${String(then.getMinutes()).padStart(2, '0')}`;
  if (ms >= today) return time;
  if (ms >= today - 86400000) return `Yesterday ${time}`;
  const year = then.getFullYear() === new Date().getFullYear() ? undefined : 'numeric';
  return then.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year });
}

function recentRow({ path, openedMs }) {
  const row = document.createElement('button');
  const parts = path.split(/[\\/]/);
  for (const [name, text] of [['name', parts.pop()], ['folder', parts.pop()], ['when', formatOpened(openedMs)]]) {
    const span = document.createElement('span');
    span.className = `recent-${name}`;
    span.textContent = text;
    row.append(span);
  }
  row.title = path;
  row.addEventListener('click', () => {
    hideRecent();
    loadFile(path);
  });
  return row;
}

let recentAsked = 0;   // so that a slow answer does not reopen a list closed meanwhile

async function toggleRecent() {
  if (!recentPanel.hidden) { hideRecent(); return; }
  const asked = ++recentAsked;
  const videos = await window.videoAPI.recentVideos().catch((error) => {
    console.error('[video-player] recent videos:', error);
    return [];
  });
  if (asked !== recentAsked) return;
  showHelp(null);
  const others = videos.filter(({ path }) => !samePath(path, state.filePath));
  recentList.replaceChildren(...others.map(recentRow));
  recentNone.hidden = others.length > 0;
  btnRecentClear.hidden = others.length === 0;
  btnRecentClear.textContent = 'Clear list';
  recentPanel.hidden = false;
  recentList.scrollTop = 0;
  btnRecent.classList.add('active');
  recentList.querySelector('button')?.focus({ preventScroll: true });
}

function hideRecent() {
  recentAsked++;
  recentPanel.hidden = true;
  recentList.replaceChildren();
  btnRecent.classList.remove('active');
}

document.getElementById('btn-recent-close').addEventListener('click', hideRecent);
btnRecentClear.addEventListener('click', async () => {
  if (btnRecentClear.textContent === 'Clear list') {
    btnRecentClear.textContent = 'Clear all of it?';
    return;
  }
  await window.videoAPI.clearRecentVideos().catch(console.error);
  recentNoted = null;
  hideRecent();
});

// The keys belong to the list while it is open and holds the focus.
recentPanel.addEventListener('keydown', (e) => {
  if (e.ctrlKey || e.altKey || e.metaKey) return;
  const rows = [...recentList.children];
  const at = rows.indexOf(document.activeElement);
  const to = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: rows.length - 1 }[e.key];
  if (to !== undefined) {
    e.preventDefault();
    rows[clamp(to, 0, rows.length - 1)]?.focus();
  } else if (e.key === 'Escape' || e.key.toLowerCase() === 'r') {
    e.preventDefault();
    hideRecent();
  } else if (!['Enter', ' ', 'Tab'].includes(e.key)) {
    return;
  }
  e.stopPropagation();
});
for (const type of ['mousedown', 'pointerdown', 'click', 'wheel']) {
  recentPanel.addEventListener(type, (e) => e.stopPropagation());
}

// ==============================
// Popped-out Frames
// ==============================
// The frame on screen, in a floating window of its own (frame-view.html) — to look at
// closely or to hold against others. Which frame it is comes from the picture's own
// timestamp, not from currentTime, so the same frame is recognised however it was reached
// and the backend can refuse to open it twice.
const btnPopFrame     = document.getElementById('btn-pop-frame');
const btnFramesToggle = document.getElementById('btn-frames-toggle');
const btnFramesClose  = document.getElementById('btn-frames-close');
const framesGlyph     = document.getElementById('frames-glyph');
const framesCount     = document.getElementById('frames-count');
const frameToast      = document.getElementById('frame-toast');

let frameToastTimer = null;
function showFrameToast(message) {
  clearTimeout(frameToastTimer);
  frameToast.textContent = message;
  frameToast.classList.add('visible');
  frameToastTimer = setTimeout(() => frameToast.classList.remove('visible'), 1800);
}

// Media time of the picture the element is showing, in microseconds.
function shownFrameTimeUs() {
  try {
    const frame = new VideoFrame(video);
    const { timestamp } = frame;
    frame.close();
    return timestamp;
  } catch {
    return Math.round((fine.presented ?? video.currentTime) * 1e6);
  }
}

// The picture and its timestamp, belonging together: during playback the next frame can
// arrive between reading one and drawing the other, so the time is read on both sides.
function grabShownFrame() {
  const { videoWidth: width, videoHeight: height } = video;
  const context = new OffscreenCanvas(width, height).getContext('2d', { alpha: false });
  let timeUs = shownFrameTimeUs();
  for (let attempt = 0; attempt < 4; attempt++) {
    context.drawImage(video, 0, 0, width, height);
    const after = shownFrameTimeUs();
    if (after === timeUs) break;
    timeUs = after;
  }
  return { rgba: context.getImageData(0, 0, width, height).data, width, height, timeUs };
}

async function popOutFrame() {
  if (isCovered()) return;
  if (!state.filePath || !video.videoWidth || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) {
    showFrameToast('No frame to pop out');
    return;
  }
  // Everything about this frame is read before the first await; playback moves on.
  const filePath = state.filePath;
  const { rgba, width, height, timeUs } = grabShownFrame();
  const index = frameAt(timeUs / 1e6);
  const name = `F ${fineHasTable() ? '' : '~'}${index} · ` +
    formatPreciseTime(frameStart(index) - state.timeOrigin);

  let label = null;
  try {
    const claim = await window.videoAPI.claimFrame(filePath, timeUs, {
      name,
      fileName: filePath.split(/[\\/]/).pop(),
      width,
      height,
    });
    if (claim.status === 'alreadyOut') {
      showFrameToast(`${name} is already popped out`);
      return;
    }
    if (claim.status === 'full') {
      showFrameToast(`All ${claim.max} frame windows are in use — close one first`);
      return;
    }
    label = claim.label;
    await window.videoAPI.openFrame(label, new Uint8Array(rgba.buffer));
  } catch (error) {
    console.error('[video-player] pop out frame:', error);
    showFrameToast('Could not pop out this frame');
    if (label) window.videoAPI.releaseFrame(label).catch(() => {});
  }
}

// Frames are shared by all player windows, and so are these two buttons and the limit.
function updateFrameButtons({ count, visible, max }) {
  const restore = visible === 0;
  document.body.classList.toggle('has-frames', count > 0);
  framesGlyph.textContent = restore ? '\u29C9' : '\u2212';   // ⧉ / −
  framesCount.textContent = `${count}/${max}`;
  btnFramesToggle.classList.toggle('all-minimized', restore);
  btnFramesToggle.classList.toggle('full', count >= max);
  btnFramesToggle.title = `${restore ? 'Bring back' : 'Minimize'} all frames (Shift+E) — ` +
    `${count} of ${max} popped out`;
  btnFramesToggle.setAttribute('aria-label', btnFramesToggle.title);
  document.getElementById('frames-max').textContent = max;
}

btnPopFrame.addEventListener('click', popOutFrame);
btnFramesToggle.addEventListener('click', () => window.videoAPI.toggleFramesMinimized());
btnFramesClose.addEventListener('click', () => window.videoAPI.closeAllFrames());
window.videoAPI.onFramesChanged(updateFrameButtons)
  .then(() => window.videoAPI.framesState())
  .then(updateFrameButtons)
  .catch((error) => console.error('[video-player] frames state:', error));

// ==============================
// Passive / Minimized State
// ==============================
async function cancelActiveTranscode(message) {
  if (!state.transcodeCancel && !document.body.classList.contains('transcoding')) return;

  if (state.transcodeCancel) {
    state.transcodeCancel();
    state.transcodeCancel = null;
  }

  await window.videoAPI.cancelTranscode();
  document.body.classList.remove('transcoding');

  if (message) {
    filenameDisplay.textContent = message;
  }
}

async function enterHiddenWindowState() {
  if (state.closing) return;

  if (recovery.active && recovery.play) {
    state.pausedForHiddenWindow = true;
    recovery.play = false;
  }
  if (video.src && !video.paused && !video.ended) {
    state.pausedForHiddenWindow = true;
    video.pause();
  }

  if (document.body.classList.contains('transcoding')) state.transcodeInterrupted = loadSequence;
  await cancelActiveTranscode('Conversion stopped while minimized');
}

function leaveHiddenWindowState() {
  if (state.closing) return;
  // Start the conversion over, unless another video was opened since. Without this the
  // video could not be played at all until it was opened again.
  const interrupted = state.transcodeInterrupted;
  state.transcodeInterrupted = null;
  if (interrupted === loadSequence) {
    filenameDisplay.textContent = titleOf(state.filePath);
    startTranscode();
  }
  if (!state.pausedForHiddenWindow) return;
  state.pausedForHiddenWindow = false;
  if (video.src) {
    playVideoWhenReady();
  }
}

// ==============================
// Frame Stepping
// ==============================
// HTML5 media exposes no frame rate, so it is measured from the presentation times
// `requestVideoFrameCallback` reports. The most recent gap is used rather than an
// average, which keeps the step honest on variable-frame-rate material where there is no
// single correct answer. 1/30 s until a measurement exists.
const DEFAULT_FRAME_DURATION = 1 / 30;
let frameDuration = DEFAULT_FRAME_DURATION;
let lastFrameMediaTime = null;
let frameCallbackHandle = null;

function measureFrames() {
  if (typeof video.requestVideoFrameCallback !== 'function') return;
  frameCallbackHandle = video.requestVideoFrameCallback((_now, meta) => {
    const t = meta && typeof meta.mediaTime === 'number' ? meta.mediaTime : video.currentTime;
    if (lastFrameMediaTime !== null) {
      const delta = t - lastFrameMediaTime;
      // Ignore seeks and pathological gaps; real frames sit between 240fps and 1fps.
      if (delta > 1 / 240 && delta < 1) frameDuration = delta;
    }
    lastFrameMediaTime = t;
    onFinePresented(t);
    measureFrames();
  });
}

function resetFrameMeasurement() {
  if (frameCallbackHandle !== null && typeof video.cancelVideoFrameCallback === 'function') {
    video.cancelVideoFrameCallback(frameCallbackHandle);
  }
  frameCallbackHandle = null;
  lastFrameMediaTime = null;
  frameDuration = DEFAULT_FRAME_DURATION;
  measureFrames();
}

function stepFrame(direction) {
  if (!canSeek()) return;
  if (!video.paused) video.pause();
  const span = playableDuration();
  const max = span === null ? Infinity : state.timeOrigin + span;
  const next = video.currentTime + direction * frameDuration;
  video.currentTime = clamp(next, state.timeOrigin, max);
}

// ==============================
// Precision Seek — the second seek layer
// ==============================
// The main seekbar, ←/→ and `,`/`.` are the general-use layer and are untouched. This
// layer sits beside them for finding one specific frame:
//
//   - a frame ruler in the control strip just above the main bar (never over the video),
//     centred on the frame on screen. Its row stays reserved while the Frame toggle is
//     on, but it shows only while paused or while the main bar is dragged (never during
//     plain playback),
//     so a coarse drag lands you somewhere and the ruler is already showing you the
//     neighbouring frames to finish with. Frame button / P turns it off entirely;
//   - Shift+←/→ = exactly one frame (Ctrl+Shift = 10), next to the plain-arrow coarse seek;
//   - a frame/time readout that doubles as a go-to box (click it, or G).
//
// Why `,`/`.` are not enough: they add a *measured* frame duration to currentTime and hope.
// That has nothing to say about which frame is on screen, so a seek that lands a hair
// short of a frame boundary repeats a frame, and the duration is 1/30 s until the video
// has played. This layer works in frame numbers instead:
//
//   - With ffprobe, every frame's real presentation time is known (`probe_frames`), so
//     frame N is a table lookup, keyframes are known, and variable-rate recordings index
//     correctly. Without it, a grid from the nominal (or measured) rate stands in, and
//     the readout says it is approximate.
//   - A seek aims a quarter of the way into the frame's display interval, never at its
//     edge, so rounding cannot tip it into the neighbour.
//   - Each landing is checked against the frame the compositor actually presented
//     (requestVideoFrameCallback's mediaTime); a miss is re-aimed at mid-frame once.
//   - The table is in ffprobe's timeline. It is lined up with the element's from the
//     first frame presented, and each later frame confirms the line-up; if frames stop
//     matching, the table is dropped rather than trusted.
const fineRow      = document.getElementById('fine-row');
const fineReadout  = document.getElementById('fine-readout');
const fineFrameEl  = document.getElementById('fine-frame');
const fineTimeEl   = document.getElementById('fine-time');
const fineGoto     = document.getElementById('fine-goto');
const fineWrap     = document.getElementById('fine-wrap');
const fineCanvas   = document.getElementById('fine-canvas');
const fineRateEl   = document.getElementById('fine-rate');

const FINE_MATCH_TOLERANCE = 0.0015;  // s — a presented frame "is" a table entry within this
const FINE_EDGE_ZONE = 28;            // px at each end of the ruler that auto-scrolls a drag
const FINE_MIN_PPF = 2;
const FINE_MAX_PPF = 40;

const fine = {
  pts: null,            // Float64Array: every frame's start, ffprobe timeline, ascending
  keyframes: null,      // Uint8Array: 1 where pts[i] is a keyframe
  vfr: false,
  nominalFps: null,
  avgFps: null,
  probing: false,
  offset: 0,            // element time − ffprobe time
  calibrated: false,
  mismatches: 0,
  firstPresented: null, // mediaTime of the first frame shown for this media
  presented: null,      // mediaTime of the frame on screen now
  target: null,         // frame the layer is heading to, until a presented frame confirms it
  queued: false,        // a newer target arrived mid-seek; issue it on `seeked`
  retried: false,
  lastIssued: null,     // the currentTime this layer last asked for
  drag: null,           // { viewCenter, x } while the pointer holds the ruler
  hover: null,
  ppf: clamp(Number(localStorage.getItem('fineSeek.ppf')) || 10, FINE_MIN_PPF, FINE_MAX_PPF),
};

function resetFine() {
  fine.pts = null;
  fine.keyframes = null;
  fine.vfr = false;
  fine.nominalFps = null;
  fine.avgFps = null;
  fine.probing = false;
  fine.offset = 0;
  fine.calibrated = false;
  fine.mismatches = 0;
  fine.firstPresented = null;
  fine.presented = null;
  fine.target = null;
  fine.queued = false;
  fine.retried = false;
  fine.lastIssued = null;
  fine.drag = null;
  scheduleFineDraw();
}

// ---- Frame model ----
function fineHasTable() {
  return fine.pts !== null && fine.calibrated;
}

function gridFrameDuration() {
  return fine.nominalFps ? 1 / fine.nominalFps : frameDuration;
}

function gridAnchor() {
  return fine.firstPresented ?? state.timeOrigin;
}

function fineFrameCount() {
  if (fineHasTable()) return fine.pts.length;
  const span = playableDuration();
  if (span === null) return Infinity;
  return Math.max(1, Math.round(span / gridFrameDuration()));
}

function frameStart(index) {
  if (fineHasTable()) return fine.pts[index] + fine.offset;
  return gridAnchor() + index * gridFrameDuration();
}

function frameLength(index) {
  if (fineHasTable()) {
    const pts = fine.pts;
    if (index + 1 < pts.length) return pts[index + 1] - pts[index];
    return pts.length > 1 ? pts[pts.length - 1] - pts[pts.length - 2] : gridFrameDuration();
  }
  return gridFrameDuration();
}

// The frame on screen at element time t: the last frame starting at or before it.
function frameAt(t) {
  if (fineHasTable()) {
    const pts = fine.pts;
    const local = t - fine.offset + FINE_MATCH_TOLERANCE / 3;
    let lo = 0;
    let hi = pts.length - 1;
    if (local < pts[0]) return 0;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (pts[mid] <= local) lo = mid; else hi = mid - 1;
    }
    return lo;
  }
  // The small bias absorbs float error on a time that sits exactly on a frame boundary.
  return Math.max(0, Math.floor((t - gridAnchor()) / gridFrameDuration() + 0.01));
}

function nearestTableIndex(local) {
  const pts = fine.pts;
  let lo = 0;
  let hi = pts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (pts[mid] < local) lo = mid + 1; else hi = mid;
  }
  if (lo > 0 && Math.abs(pts[lo - 1] - local) < Math.abs(pts[lo] - local)) lo -= 1;
  return lo;
}

// Where to put currentTime to show `index`: inside the frame, clear of both edges.
function seekTimeFor(index) {
  return frameStart(index) + frameLength(index) * (fine.retried ? 0.5 : 0.25);
}

function currentFrame() {
  if (fine.target !== null) return fine.target;
  // While the main seekbar is held, the ruler shows where the thumb points, not the
  // frame playback has since moved on to — otherwise during playback it is a moving
  // timeline instead of a readout of the seek.
  if (isScrubbing && scrubTime !== null) return frameAt(scrubTime);
  // The presented frame is the truth while it is current; after a seek it is stale
  // until the next frame is shown, and currentTime is the better guess meanwhile.
  const presented = fine.presented;
  const t = presented !== null && !video.seeking && Math.abs(presented - video.currentTime) < 0.5
    ? presented
    : video.currentTime;
  return frameAt(t);
}

// ---- Calibration against what the element actually shows ----
function calibrateFrameTable() {
  if (!fine.pts || fine.calibrated || fine.firstPresented === null) return;
  const m = fine.firstPresented;
  const near = nearestTableIndex(m);
  // Usually the timelines agree. When they do not (a stream with late timestamps, an
  // edit list one side applies and the other does not), the first frame shown is the
  // table's first frame.
  fine.offset = Math.abs(fine.pts[near] - m) < FINE_MATCH_TOLERANCE ? 0 : m - fine.pts[0];
  fine.calibrated = true;
  fine.mismatches = 0;
}

function confirmFrameTable(m) {
  if (!fineHasTable()) return;
  const local = m - fine.offset;
  const near = nearestTableIndex(local);
  if (Math.abs(fine.pts[near] - local) < FINE_MATCH_TOLERANCE) {
    fine.mismatches = 0;
    return;
  }
  fine.mismatches += 1;
  if (fine.mismatches >= 3) {
    console.warn('[video-player] frame table does not match presented frames; using a rate grid');
    fine.pts = null;
    fine.keyframes = null;
    fine.vfr = false;
  }
}

// Called for every frame the compositor presents (from measureFrames).
function onFinePresented(mediaTime) {
  fine.presented = mediaTime;
  if (fine.firstPresented === null) {
    fine.firstPresented = mediaTime;
    calibrateFrameTable();
  } else {
    confirmFrameTable(mediaTime);
  }
  if (fine.target !== null && !fine.queued && !video.seeking) {
    const landed = frameAt(mediaTime);
    if (landed === fine.target) {
      fine.target = null;
    } else if (!fine.retried) {
      fine.retried = true;
      issueFineSeek();
    } else {
      fine.target = null;   // accept where it settled; the readout shows the real frame
    }
  }
  scheduleFineDraw();
}

// ---- Seeking ----
function fineBounds() {
  let lo = 0;
  let hi = fineFrameCount() - 1;
  // Respect the A-B section the way the coarse controls do — and stay strictly inside
  // its end, or the section-loop handler would yank the position back to A.
  if (state.sectionLoop && isFinite(video.duration) && state.sectionEnd > state.sectionStart) {
    lo = Math.max(lo, frameAt(state.sectionStart));
    hi = Math.min(hi, frameAt(state.sectionEnd));
    while (hi > lo && seekTimeFor(hi) >= state.sectionEnd) hi -= 1;
  }
  return { lo, hi };
}

function issueFineSeek() {
  fine.queued = false;
  fine.lastIssued = seekTimeFor(fine.target);
  video.currentTime = fine.lastIssued;
}

function fineGoToFrame(index) {
  if (!video.src || video.readyState < HTMLMediaElement.HAVE_METADATA) return;
  const { lo, hi } = fineBounds();
  const next = clamp(Math.round(index), lo, Math.max(lo, hi));
  if (!video.paused) video.pause();
  if (next === fine.target) return;
  fine.target = next;
  fine.retried = false;
  // Holding a key or dragging fires faster than the decoder seeks; only the newest
  // target is worth issuing, once the seek in flight has landed.
  if (video.seeking) fine.queued = true; else issueFineSeek();
  scheduleFineDraw();
}

function fineStep(delta) {
  fineGoToFrame((fine.target ?? currentFrame()) + delta);
}

// A seek this layer did not ask for (seekbar, arrows, `,`/`.`, A-B loop) ends its claim.
video.addEventListener('seeking', () => {
  if (fine.lastIssued === null || Math.abs(video.currentTime - fine.lastIssued) > 1e-6) {
    fine.target = null;
    fine.queued = false;
  }
  scheduleFineDraw();
});
video.addEventListener('seeked', () => {
  if (fine.queued && fine.target !== null) issueFineSeek();
  scheduleFineDraw();
});
video.addEventListener('play', () => { fine.target = null; fine.queued = false; });
video.addEventListener('timeupdate', scheduleFineDraw);

// ---- Frame table from ffprobe ----
function detectVariableRate(pts) {
  const n = Math.min(pts.length - 1, 5000);
  if (n < 3) return false;
  const gaps = new Float64Array(n);
  for (let i = 0; i < n; i++) gaps[i] = pts[i + 1] - pts[i];
  const sorted = Float64Array.from(gaps).sort();
  const median = sorted[n >> 1];
  let off = 0;
  for (let i = 0; i < n; i++) if (Math.abs(gaps[i] - median) > median * 0.25) off++;
  return off / n > 0.02;
}

async function startFrameProbe(filePath, sequence) {
  fine.probing = true;
  scheduleFineDraw();
  let table = null;
  try {
    table = await window.videoAPI.probeFrames(filePath);
  } catch (err) {
    table = { error: String(err) };
  }
  if (sequence !== loadSequence) return;   // a newer file owns the layer now
  fine.probing = false;
  if (table && !table.cancelled) {
    fine.nominalFps = table.nominalFps ?? null;
    fine.avgFps = table.avgFps ?? null;
    if (Array.isArray(table.pts) && table.pts.length > 1) {
      fine.pts = Float64Array.from(table.pts);
      fine.keyframes = new Uint8Array(fine.pts.length);
      for (const k of table.keyframes || []) if (k < fine.keyframes.length) fine.keyframes[k] = 1;
      fine.vfr = detectVariableRate(fine.pts);
      fine.calibrated = false;
      calibrateFrameTable();
    }
    if (table.error) console.warn('[video-player] frame probe:', table.error);
  }
  scheduleFineDraw();
}

// ---- Readout ----
function formatPreciseTime(secs) {
  if (!isFinite(secs)) return '--:--.---';
  if (secs < 0) secs = 0;
  const totalMs = Math.round(secs * 1000);
  const h = Math.floor(totalMs / 3600000);
  const m = Math.floor((totalMs % 3600000) / 60000);
  const s = Math.floor((totalMs % 60000) / 1000);
  const ms = totalMs % 1000;
  const tail = `${String(s).padStart(2, '0')}.${String(ms).padStart(3, '0')}`;
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${tail}` : `${m}:${tail}`;
}

function formatFps(fps) {
  return Number(fps.toFixed(fps < 10 ? 2 : 3)).toString();
}

function updateFineReadout() {
  const exact = fineHasTable();
  const frame = currentFrame();
  fineFrameEl.textContent = (exact ? 'F ' : 'F ~') + frame;
  fineTimeEl.textContent = formatPreciseTime(frameStart(frame) - state.timeOrigin);

  // No tooltips anywhere on the precision bar (user, 2026-12-15): what the readout and
  // rate label mean is in the Keys & mouse panel (?) instead.
  let rate;
  if (fine.probing && !exact) {
    rate = '…';
  } else if (exact) {
    const span = fine.pts[fine.pts.length - 1] - fine.pts[0];
    const fps = fine.avgFps ?? (span > 0 ? (fine.pts.length - 1) / span : null);
    rate = fine.vfr ? 'VFR' : (fps ? formatFps(fps) + ' fps' : '');
  } else if (fine.nominalFps) {
    rate = '~' + formatFps(fine.nominalFps) + ' fps';
  } else {
    rate = '~' + formatFps(1 / frameDuration) + ' fps';
  }
  fineRateEl.textContent = rate;
}

// ---- Ruler ----
let fineDrawPending = false;
function scheduleFineDraw() {
  if (fineDrawPending) return;
  fineDrawPending = true;
  requestAnimationFrame(() => {
    fineDrawPending = false;
    if (!video.src || !document.body.classList.contains('fine-show')) return;
    updateFineReadout();
    drawFineRuler();
  });
}

const NICE_STEPS = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000, 50000, 100000];
function niceStep(minPixels) {
  return NICE_STEPS.find((step) => step * fine.ppf >= minPixels) ?? NICE_STEPS[NICE_STEPS.length - 1];
}

function rulerCenter() {
  return fine.drag ? fine.drag.viewCenter : currentFrame();
}

function frameUnderX(x) {
  return Math.round(rulerCenter() + (x - fineWrap.clientWidth / 2) / fine.ppf);
}

function drawFineRuler() {
  const w = fineWrap.clientWidth;
  const h = fineWrap.clientHeight;
  if (!w || !h) return;
  const dpr = window.devicePixelRatio || 1;
  if (fineCanvas.width !== Math.round(w * dpr) || fineCanvas.height !== Math.round(h * dpr)) {
    fineCanvas.width = Math.round(w * dpr);
    fineCanvas.height = Math.round(h * dpr);
  }
  const ctx = fineCanvas.getContext('2d');
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);

  const ppf = fine.ppf;
  const count = fineFrameCount();
  const current = currentFrame();
  const center = rulerCenter();
  const cx = w / 2;
  const xOf = (frame) => cx + (frame - center) * ppf;
  const reach = Math.ceil(cx / ppf) + 2;
  const first = Math.max(0, Math.floor(center - reach));
  const last = Math.min(count - 1, Math.ceil(center + reach));

  // CSS variables do not reach a canvas; `stylechange` below redraws it.
  const accent = window.appStyle.colour('accent-cyan', '#0078d4');
  const accentBright = window.appStyle.colour('view-bright', '#4aa8ff');

  // Media extent: outside it the ruler stays dark, so the ends of the video are visible.
  ctx.fillStyle = 'rgba(255, 255, 255, 0.03)';
  ctx.fillRect(xOf(0) - ppf / 2, 0, (Math.min(count - 1, last + reach) + 1) * ppf + 1, h);

  if (state.sectionLoop && state.sectionEnd > state.sectionStart) {
    const a = frameAt(state.sectionStart);
    const b = frameAt(state.sectionEnd);
    ctx.fillStyle = `${accent}29`;   // 16%
    ctx.fillRect(xOf(a) - ppf / 2, 0, (b - a + 1) * ppf, h);
  }

  const minor = niceStep(5);
  const label = niceStep(64);
  ctx.font = '9px "Segoe UI Variable", "Segoe UI", system-ui, sans-serif';
  ctx.textBaseline = 'top';
  for (let f = first; f <= last; f++) {
    const x = Math.round(xOf(f)) + 0.5;
    if (f % minor === 0) {
      const major = f % label === 0;
      ctx.fillStyle = major ? 'rgba(255, 255, 255, 0.55)' : 'rgba(255, 255, 255, 0.22)';
      const tick = major ? 8 : 4;
      ctx.fillRect(x - 0.5, h - tick, 1, tick);
      if (major) {
        ctx.fillStyle = 'rgba(255, 255, 255, 0.5)';
        ctx.fillText(String(f), x + 3, 2);
      }
    }
    if (fine.keyframes && fineHasTable() && fine.keyframes[f]) {
      ctx.fillStyle = '#e0a030';
      ctx.fillRect(x - 1, h - 3, 2, 3);
      if (ppf >= 6) ctx.fillRect(x - 1, 0, 2, 2);
    }
  }

  if (fine.hover !== null && fine.hover >= 0 && fine.hover < count && !fine.drag) {
    ctx.fillStyle = 'rgba(255, 255, 255, 0.10)';
    ctx.fillRect(xOf(fine.hover) - ppf / 2, 0, ppf, h);
  }

  // The frame on screen: a filled cell plus a bright centre line that reads even at a
  // 2-pixel zoom.
  const xc = xOf(current);
  ctx.fillStyle = `${accent}73`;   // 45%
  ctx.fillRect(xc - ppf / 2, 0, Math.max(ppf, 2), h);
  ctx.fillStyle = accentBright;
  ctx.fillRect(Math.round(xc) - 1, 0, 2, h);
}

// Drag picks the frame under the pointer, the same direction as the main bar. The ruler
// holds still under the pointer while dragging and scrolls only from its ends, so a
// frame you are aiming at does not slide away; it recentres on release.
function finePointerX(e) {
  return e.clientX - fineWrap.getBoundingClientRect().left;
}

// Edge scroll runs in FRAMES PER SECOND of wall time, never per animation frame (that made
// it refresh-rate dependent) and never by how far past the ruler the pointer has gone
// (pointer capture lets that grow without limit). Depth into the zone picks a speed from
// a near-frame-by-frame crawl up to a hard cap; pulling further out changes nothing. The
// picked frame is always one that is VISIBLE on the ruler, so moving back inside drops
// straight into exact frame picking with no jump.
const FINE_EDGE_OUTSIDE = 48;      // px beyond the ruler's end where the top speed is reached
const FINE_EDGE_MIN_FPS = 3;       // frames/s at the inner edge of the zone
const FINE_EDGE_MAX_FPS = 32;      // frames/s cap

function fineDragX(x) {
  return clamp(x, 0, Math.max(0, fineWrap.clientWidth - 1));
}

function fineEdgeSpeed(x, w) {
  let depth = 0;   // 0 at the zone's inner edge, 1 at FINE_EDGE_OUTSIDE past the end
  let dir = 0;
  const span = FINE_EDGE_ZONE + FINE_EDGE_OUTSIDE;
  if (x < FINE_EDGE_ZONE) { dir = -1; depth = (FINE_EDGE_ZONE - x) / span; }
  else if (x > w - FINE_EDGE_ZONE) { dir = 1; depth = (x - (w - FINE_EDGE_ZONE)) / span; }
  if (!dir) return 0;
  depth = clamp(depth, 0, 1);
  return dir * (FINE_EDGE_MIN_FPS + (FINE_EDGE_MAX_FPS - FINE_EDGE_MIN_FPS) * depth * depth);
}

function fineEdgeScroll(now) {
  const drag = fine.drag;
  if (!drag) return;
  const dt = drag.lastTick === null ? 0 : Math.min(0.05, (now - drag.lastTick) / 1000);
  drag.lastTick = now;
  const speed = fineEdgeSpeed(drag.x, fineWrap.clientWidth);
  if (speed !== 0 && dt > 0) {
    const { lo, hi } = fineBounds();
    drag.viewCenter = clamp(drag.viewCenter + speed * dt, lo, Math.max(lo, hi));
    fineGoToFrame(frameUnderX(fineDragX(drag.x)));
    scheduleFineDraw();
  }
  drag.raf = requestAnimationFrame(fineEdgeScroll);
}

fineWrap.addEventListener('pointerdown', (e) => {
  if (e.button === 0) fineEatContextMenu = false;
  if (e.button !== 0 || !video.src) return;
  e.preventDefault();
  fineWrap.setPointerCapture(e.pointerId);
  fine.drag = { viewCenter: currentFrame(), x: finePointerX(e), raf: null, lastTick: null };
  fineGoToFrame(frameUnderX(fineDragX(fine.drag.x)));
  fine.drag.raf = requestAnimationFrame(fineEdgeScroll);
});

fineWrap.addEventListener('pointermove', (e) => {
  const x = finePointerX(e);
  // A right press during a drag arrives here as a chorded-button pointermove (captured).
  if (fine.drag && (e.buttons & 2)) fineEatContextMenu = true;
  if (fine.drag) {
    fine.drag.x = x;
    fineGoToFrame(frameUnderX(fineDragX(x)));
  } else {
    fine.hover = frameUnderX(x);
  }
  scheduleFineDraw();
});

function endFineDrag() {
  if (!fine.drag) return;
  cancelAnimationFrame(fine.drag.raf);
  fine.drag = null;
  scheduleFineDraw();
}
fineWrap.addEventListener('pointerup', endFineDrag);
fineWrap.addEventListener('pointercancel', endFineDrag);
fineWrap.addEventListener('lostpointercapture', endFineDrag);
fineWrap.addEventListener('pointerleave', () => { fine.hover = null; scheduleFineDraw(); });

// No context menu from either seek bar (this ruler or the main #seekbar), ever, and none
// from a right click made while dragging one — wherever the pointer has wandered. The
// menu opens on right RELEASE, which can come after the left button already ended the
// drag, hence the flag. (isScrubbing is the main seekbar's drag, declared further down.)
let fineEatContextMenu = false;
document.addEventListener('mousedown', (e) => {
  if (e.button === 2 && (fine.drag || isScrubbing)) fineEatContextMenu = true;
}, true);
document.addEventListener('contextmenu', (e) => {
  if (fine.drag || isScrubbing || fineEatContextMenu ||
      fineWrap.contains(e.target) || e.target === seekbar) {
    e.preventDefault();
    fineEatContextMenu = false;
  }
}, true);

fineWrap.addEventListener('wheel', fineWheel, { passive: false });

// The wheel steps frames from the main seekbar too (its whole row, so not just the 3px
// track), and — while the ruler is showing — from the strip between the two bars, which
// is a #controls margin with no element of its own, hence the clientY test.
const seekbarRow = document.getElementById('seekbar-row');
controls.addEventListener('wheel', (e) => {
  if (fineWrap.contains(e.target)) return;   // has its own listener
  const inGap = document.body.classList.contains('fine-show') &&
    e.clientY >= fineRow.getBoundingClientRect().bottom &&
    e.clientY < seekbarRow.getBoundingClientRect().top;
  if (inGap || seekbarRow.contains(e.target)) fineWheel(e);
}, { passive: false });

function fineWheel(e) {
  e.preventDefault();   // also keeps Ctrl+wheel from zooming the whole webview
  if (!video.src) return;
  if (e.ctrlKey) {
    fine.ppf = clamp(fine.ppf * (e.deltaY < 0 ? 1.25 : 0.8), FINE_MIN_PPF, FINE_MAX_PPF);
    localStorage.setItem('fineSeek.ppf', fine.ppf.toFixed(2));
    scheduleFineDraw();
    return;
  }
  // Shift+wheel arrives as horizontal scroll on Windows, hence deltaX.
  const dir = Math.sign(e.deltaY || e.deltaX);
  if (dir) fineStep(dir * (e.shiftKey ? 10 : 1));
}

new ResizeObserver(scheduleFineDraw).observe(fineWrap);

// ---- Go to frame / time ----
function parseFineTarget(text) {
  const s = text.trim().toLowerCase().replace(/,/g, '.');
  if (!s) return null;
  let m;
  if ((m = s.match(/^([+-])\s*(\d+)$/))) {
    const base = fine.target ?? currentFrame();
    return base + (m[1] === '-' ? -1 : 1) * Number(m[2]);
  }
  if ((m = s.match(/^f?\s*(\d+)$/))) return Number(m[1]);
  let seconds = null;
  if ((m = s.match(/^(\d+(?:\.\d+)?)\s*s$/))) {
    seconds = Number(m[1]);
  } else if ((m = s.match(/^(?:(\d+):)?(\d{1,2}):(\d{1,2}(?:\.\d+)?)$/))) {
    seconds = Number(m[1] || 0) * 3600 + Number(m[2]) * 60 + Number(m[3]);
  }
  return seconds === null ? null : frameAt(state.timeOrigin + seconds);
}

function openFineGoto() {
  if (!video.src || state.noUI || state.zoomFill) return;   // the box is hidden with the bar
  // Going to a frame is a paused activity, and pausing is what brings the bar up.
  if (!video.paused) video.pause();
  setFineVisible(true);
  fineReadout.classList.add('editing');
  fineReadout.classList.remove('invalid');
  fineGoto.value = '';
  fineGoto.focus();
}

function closeFineGoto() {
  fineReadout.classList.remove('editing', 'invalid');
  if (document.activeElement === fineGoto) fineGoto.blur();
}

fineReadout.addEventListener('mousedown', (e) => {
  if (e.target === fineGoto) return;
  e.preventDefault();
  openFineGoto();
});

fineGoto.addEventListener('keydown', (e) => {
  e.stopPropagation();
  if (e.key === 'Escape') {
    e.preventDefault();
    closeFineGoto();
  } else if (e.key === 'Enter') {
    e.preventDefault();
    const frame = parseFineTarget(fineGoto.value);
    if (frame === null) {
      fineReadout.classList.add('invalid');
      return;
    }
    closeFineGoto();
    fineGoToFrame(frame);
  }
});
fineGoto.addEventListener('input', () => fineReadout.classList.remove('invalid'));
fineGoto.addEventListener('blur', () => fineReadout.classList.remove('editing', 'invalid'));

// ---- Show / hide (P) ----
// ---- When the bar is on screen ----
// Two switches. `fine-hidden` is the user's on/off (Frame button, P — remembered).
// `fine-show` is moment to moment: while the video plays only the main seekbar is shown,
// and the precision bar comes up when playback pauses — including the pause a frame step
// or go-to causes — or while the main seekbar is being dragged, so a coarse drag can be
// read off in frames as it happens.
const btnFineSeek = document.getElementById('btn-fine-seek');

function updateFineVisibility() {
  const show = !!video.src &&
    !document.body.classList.contains('fine-hidden') &&
    ((video.paused && !(recovery.active && recovery.play)) || isScrubbing);
  if (document.body.classList.contains('fine-show') === show) return;
  document.body.classList.toggle('fine-show', show);
  if (show) scheduleFineDraw();
  else fine.hover = null;
}

function setFineVisible(visible) {
  document.body.classList.toggle('fine-hidden', !visible);
  btnFineSeek.classList.toggle('active', visible);
  setFrameRuler.checked = visible;
  localStorage.setItem('fineSeek.visible', visible ? '1' : '0');
  updateFineVisibility();
}

function toggleFineVisible() {
  setFineVisible(document.body.classList.contains('fine-hidden'));
}

btnFineSeek.addEventListener('click', toggleFineVisible);
const setFrameRuler = document.getElementById('set-frame-ruler');
setFrameRuler.addEventListener('change', () => setFineVisible(setFrameRuler.checked));
video.addEventListener('play', updateFineVisibility);
video.addEventListener('pause', updateFineVisibility);
video.addEventListener('emptied', updateFineVisibility);
video.addEventListener('loadeddata', updateFineVisibility);

{
  const on = localStorage.getItem('fineSeek.visible') !== '0';
  document.body.classList.toggle('fine-hidden', !on);
  btnFineSeek.classList.toggle('active', on);
  setFrameRuler.checked = on;
}

// ==============================
// Stall Watchdog
// ==============================
// Two things this recovers from, both of which leave the element claiming to play while
// nothing moves: a decoder that wedges (seeking around variable-frame-rate or
// broken-timestamp material is the usual trigger), and the machine waking from sleep,
// where the audio device is re-enumerated underneath a running pipeline.
//
// Recovery is a nudge to the same position, which forces the pipeline to re-resolve and
// re-aligns audio against video. It is deliberately conservative: it only ever runs when
// the element says it is playing and has data, and it gives up after a few attempts
// rather than fighting a genuinely broken file forever.
const WATCHDOG_INTERVAL = 500;
const STALL_TICKS = 6;          // ~3 s of no progress while "playing"
const SLEEP_GAP = 5000;         // wall-clock jump that means the machine was suspended
const MAX_RECOVERIES = 3;

let watchdogLastTime = 0;
let watchdogStuckTicks = 0;
let watchdogRecoveries = 0;
let watchdogLastWallClock = Date.now();

function resetWatchdog() {
  watchdogLastTime = video.currentTime;
  watchdogStuckTicks = 0;
  watchdogRecoveries = 0;
}

function recoverPlayback(reason) {
  const at = video.currentTime;
  // Re-seeking to the current position re-primes the decode and audio pipelines.
  try { video.currentTime = at; } catch { /* element not ready; the next tick retries */ }
  if (!video.paused) video.play().catch(() => {});
  console.warn(`[video-player] playback recovery (${reason}) at ${at.toFixed(2)}s`);
}

// The decision is a pure function of the sample so it can be exercised directly: a real
// decoder cannot be wedged on demand, and a recovery rule that has never been run is a
// rule nobody has checked. Returns the reason to recover, or null.
function watchdogStep(now, sample) {
  const wallGap = now - watchdogLastWallClock;
  watchdogLastWallClock = now;

  // A wall-clock jump far beyond the tick interval means the process was suspended.
  if (wallGap > SLEEP_GAP && sample.hasSource && !sample.paused && !sample.ended) {
    watchdogStuckTicks = 0;
    watchdogRecoveries = 0;
    watchdogLastTime = sample.currentTime;
    return 'resumed after suspend';
  }

  if (!sample.hasSource || sample.paused || sample.ended || sample.seeking ||
      sample.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) {
    watchdogStuckTicks = 0;
    watchdogLastTime = sample.currentTime;
    return null;
  }

  if (sample.currentTime > watchdogLastTime + 0.001) {
    watchdogLastTime = sample.currentTime;
    watchdogStuckTicks = 0;
    watchdogRecoveries = 0;
    return null;
  }

  watchdogStuckTicks += 1;
  if (watchdogStuckTicks >= STALL_TICKS && watchdogRecoveries < MAX_RECOVERIES) {
    watchdogStuckTicks = 0;
    watchdogRecoveries += 1;
    return `stalled for ${(STALL_TICKS * WATCHDOG_INTERVAL) / 1000}s`;
  }
  return null;
}

function sampleVideo() {
  return {
    hasSource: !!video.src,
    paused: video.paused,
    ended: video.ended,
    seeking: video.seeking,
    readyState: video.readyState,
    currentTime: video.currentTime,
  };
}

// A seek that never lands is the same trouble with no error to show for it: the read it
// waits for does not come back. Not counted while a bar is held, where every move is a new
// seek. A disk that has to wake up first takes less than this.
const SEEK_STUCK_TICKS = 20;     // 10 s
let seekStuckTicks = 0;
video.addEventListener('seeked', () => { seekStuckTicks = 0; });

setInterval(() => {
  const reason = watchdogStep(Date.now(), sampleVideo());
  if (reason) recoverPlayback(reason);

  const waiting = video.seeking && !video.error && !recovery.active && !isScrubbing && !fine.drag;
  seekStuckTicks = waiting ? seekStuckTicks + 1 : 0;
  if (seekStuckTicks >= SEEK_STUCK_TICKS) {
    seekStuckTicks = 0;
    window.videoAPI.logSourceFailure(sourcePath(), `seek to ${video.currentTime.toFixed(2)} s never landed`);
    recoverSource();
  }
}, WATCHDOG_INTERVAL);

// ==============================
// Lost Source
// ==============================
// One failed read ends a <video> for good. The element keeps its `src` and its length but
// shows nothing, and seeking or playing does nothing, even when the file is readable again a
// moment later (measured: a file out of reach for 1.5 s). Going back to the start is where
// that bites: the start has long left the element's buffer and is read from disk again.
//
// So the file is opened again, at the place that was asked for, playing if it was playing.
// If it cannot be read, the user is told why, and the next press of play or seek tries again.
const RECOVERY_DELAYS = [0, 300, 900, 2000, 4000];   // ms to wait before each try
const RECOVERY_QUIET = 20000;    // ms without trouble after which it gets all its tries again

const recovery = {
  active: false,      // from the failure until a picture is back
  failed: false,      // given up, until the user asks for something
  timer: null,
  tries: 0,
  lastAt: -Infinity,
  at: 0,              // where to come back to
  play: false,        // and whether playing
  span: null,         // the length to draw meanwhile
};
let sourceWorked = false;        // this video has shown a picture
let playIntent = false;          // `paused` cannot tell: the failure itself sets it

const sourcePath = () => state.tempFile ?? state.filePath;

function resetRecovery(willPlay) {
  clearTimeout(recovery.timer);
  recovery.active = recovery.failed = false;
  recovery.tries = 0;
  recovery.lastAt = -Infinity;
  sourceWorked = false;
  playIntent = willPlay;
}

// False when it has been tried enough.
function recoverSource({ again = false, play = playIntent } = {}) {
  if (!state.filePath) return false;
  const now = performance.now();
  if (again || now - recovery.lastAt > RECOVERY_QUIET) recovery.tries = 0;
  if (recovery.tries >= RECOVERY_DELAYS.length) return false;
  if (!recovery.active) {
    recovery.at = video.currentTime;
    recovery.play = play;
    recovery.span = playableDuration();
  }
  recovery.active = true;
  recovery.failed = false;
  recovery.lastAt = now;
  clearTimeout(recovery.timer);
  recovery.timer = setTimeout(reopenSource, RECOVERY_DELAYS[recovery.tries++], loadSequence);
  updatePlayBtn();
  return true;
}

async function reopenSource(sequence) {
  const path = sourcePath();
  const problem = await window.videoAPI.videoFileProblem(path);
  if (sequence !== loadSequence || !recovery.active) return;
  if (problem) {
    if (recoverSource()) showSourceProblem(problem);
    else giveUpSource(problem);
    return;
  }
  // A new address: under the old one Chromium may go on using what it has of the failed read.
  const url = await window.videoAPI.getFileUrl(path);
  loadedHow = 'auto';
  video.src = url + (url.includes('?') ? '&' : '?') + 'rev=' + Date.now();
  video.load();
  video.playbackRate = state.playbackRate;
}

function showSourceProblem(problem) {
  filenameDisplay.textContent = '\u26A0 ' + problem[0].toUpperCase() + problem.slice(1);
}

function giveUpSource(problem) {
  recovery.active = false;
  recovery.failed = true;
  showSourceProblem(problem);
  showFrameToast(`Cannot play: ${problem}. Press play to try again`);
  updatePlayBtn();
  updateFineVisibility();
}

video.addEventListener('loadedmetadata', () => {
  if (recovery.active) video.currentTime = recovery.at;
});
video.addEventListener('loadeddata', () => {
  sourceWorked = true;
  if (!recovery.active) return;
  recovery.active = false;
  filenameDisplay.textContent = titleOf(state.filePath);
  if (recovery.play) video.play().catch(() => {});
  updatePlayBtn();
  updateFineVisibility();
});
video.addEventListener('play', () => { playIntent = true; });
video.addEventListener('pause', () => {
  if (!video.error && !recovery.active) playIntent = false;
});
// A seek on the dead element still moves its currentTime: that is where the user wants to be.
video.addEventListener('seeking', () => {
  if (!video.error) return;
  if (recovery.active) recovery.at = video.currentTime;
  else if (recovery.failed) recoverSource({ again: true });
});

// ==============================
// Subtitles (sidecar files)
// ==============================
// Neither MKV subtitle streams nor MP4 mov_text reach the page — Chromium reports zero
// textTracks for both (measured). A sidecar .srt/.vtt beside the video is the only
// subtitle source that can actually render, and the backend converts SRT to WebVTT.
function clearSubtitles() {
  video.querySelectorAll('track').forEach((track) => track.remove());
  state.subtitleUrls.forEach((url) => URL.revokeObjectURL(url));
  state.subtitleUrls = [];
  state.subtitlesOn = false;
}

async function loadSubtitlesFor(filePath, sequence) {
  let tracks = [];
  try {
    tracks = await window.videoAPI.getSubtitles(filePath);
  } catch {
    tracks = [];
  }
  // A newer file started loading while we were reading these — they belong to the old
  // one, and attaching them would caption the wrong video.
  if (sequence !== loadSequence || !Array.isArray(tracks) || !tracks.length) return;

  tracks.forEach((track, index) => {
    const url = URL.createObjectURL(new Blob([track.vtt], { type: 'text/vtt' }));
    state.subtitleUrls.push(url);
    const el = document.createElement('track');
    el.kind = 'subtitles';
    el.label = track.label || `Track ${index + 1}`;
    el.src = url;
    el.default = index === 0;
    video.appendChild(el);
  });

  // Attached but not shown: subtitles appearing unasked on every file that happens to
  // have a sidecar is worse than having to press S.
  requestAnimationFrame(() => {
    for (const textTrack of video.textTracks) textTrack.mode = 'disabled';
  });
}

function toggleSubtitles() {
  if (!state.subtitleUrls.length) return;
  state.subtitlesOn = !state.subtitlesOn;
  let first = true;
  for (const textTrack of video.textTracks) {
    textTrack.mode = state.subtitlesOn && first ? 'showing' : 'disabled';
    if (state.subtitlesOn && first) first = false;
  }
}

// ==============================
// Viewing log
// ==============================
// Reported from the element's own events, so a video counts from when it is on screen. A
// transcoded copy is reported as the file it was made from.
let loadedHow = 'open';
let zoomLogged = false;

function logPlayback() {
  if (!video.src) return;
  window.videoAPI.viewLogPlayback({
    playing: !video.paused && !video.ended,
    position: video.currentTime,
    rate: video.playbackRate,
    duration: isFinite(video.duration) ? video.duration : null,
  });
}
video.addEventListener('loadeddata', () => {
  zoomLogged = false;
  syncListCover();
  if (state.mediaList) showTitle();
  window.videoAPI.viewLogVideo(isCovered() ? null : state.filePath, loadedHow);
  logPlayback();
});
for (const type of ['play', 'pause', 'ended', 'seeked', 'ratechange']) {
  video.addEventListener(type, logPlayback);
}
video.addEventListener('error', () => {
  if (video.error) window.videoAPI.viewLogVideo(null, 'auto');
});

// ==============================
// Video Event Listeners
// ==============================
video.addEventListener('play', () => {
  updatePlayBtn();
  // Playing again by any route means this is no longer "paused because the window went
  // away" — leaving the flag set made a later restore resume a video the user had
  // deliberately paused.
  state.pausedForHiddenWindow = false;
  resetWatchdog();
});
video.addEventListener('pause', updatePlayBtn);
video.addEventListener('emptied', updateTimelineDisplay);
video.addEventListener('seeked', resetWatchdog);
video.addEventListener('loadeddata', () => {
  noteTimeOrigin();
  updateTimelineDisplay();   // the total is origin-relative, and the origin lands here
  resetWatchdog();
  resetFrameMeasurement();
});
video.addEventListener('loadedmetadata', () => {
  updateTimelineDisplay();
  if (state.sectionLoop) {
    settleSectionEnd();
    updateSectionMarkers();
  }
  updateCropOverlay(); // video dimensions now known — realign the crop content rect
});
video.addEventListener('durationchange', () => {
  updateTimelineDisplay();
  if (state.sectionLoop && video.duration > 0) {
    settleSectionEnd();
    updateSectionMarkers();
  }
});
video.addEventListener('timeupdate', () => {
  if (noteTimeOrigin() && state.sectionLoop) updateSectionMarkers();
  updateTimelineDisplay();
});
video.addEventListener('timeupdate', () => {
  // Only playback runs into B. Paused, the position is wherever it was put: acting on it
  // here re-seeked to B on every timeupdate that very seek caused (measured: 2,000 seeks
  // a second, for as long as the video stood at B), and with Loop on B could not be viewed.
  if (!state.sectionLoop || !isFinite(video.duration) || video.paused) return;
  if (video.currentTime >= state.sectionEnd) {
    if (state.loop) {
      video.currentTime = state.sectionStart;
    } else {
      video.currentTime = state.sectionEnd;
      video.pause();
    }
  }
});
video.addEventListener('seeked', updateTimelineDisplay);

video.addEventListener('ended', () => {
  // Native video.loop handles whole-video looping; this fires when it's off,
  // including section+loop (native loop is suppressed during sections) where
  // the section end coincides with the true end of the video.
  if (state.sectionLoop && state.loop) {
    video.currentTime = state.sectionStart;
    video.play().catch(() => {});
    return;
  }
  if (state.autoSwitch) {
    navigateFolder(1, 'auto');
  }
});

video.addEventListener('error', async () => {
  const err = video.error;
  if (!err) return;
  const sequence = loadSequence;
  window.videoAPI.logSourceFailure(sourcePath(),
    `error ${err.code} at ${video.currentTime.toFixed(2)} s: ${err.message}`);

  // A failed read says nothing against the file; open it again. The same goes for a video
  // that breaks off after having played, once: if it does so again, the file is to blame.
  const quiet = performance.now() - recovery.lastAt > RECOVERY_QUIET;
  if ((err.code === 2 || (sourceWorked && quiet)) && recoverSource()) return;

  // A file that is not there fails as "unsupported"; it was taken for a codec problem.
  const problem = await window.videoAPI.videoFileProblem(sourcePath());
  if (sequence !== loadSequence) return;
  if (problem || err.code === 2) {
    if (problem && recoverSource()) showSourceProblem(problem);
    else giveUpSource(problem || 'the file could not be read');
    return;
  }
  recovery.active = false;

  let detail = '';

  // Ask the main process to read the file's actual codec info (MP4/MOV box parser)
  if (state.filePath) {
    const codecs = await window.videoAPI.getCodecInfo(state.filePath);
    if (codecs && codecs.length) detail = codecs.join(', ');
    // Another video was opened meanwhile. The error is not that one's, and carrying on
    // labelled it with this message and converted it.
    if (sequence !== loadSequence) return;
  }

  // MediaError codes: 1=aborted, 2=read failed (above), 3=decode, 4=not supported
  let msg;
  if (err.code === 4) {
    msg = detail ? `Unsupported codec: ${detail}` : 'Unsupported format or codec';
  } else if (err.code === 3) {
    msg = detail ? `Decode error (${detail})` : 'Corrupted file or unsupported codec';
  } else {
    msg = detail || 'Cannot play this video';
  }

  filenameDisplay.textContent = '\u26A0 ' + msg;

  // Auto-transcode via ffmpeg for codec/format errors, but only once per file: if the
  // transcoded output also fails to decode, the error handler fires again and would
  // re-transcode the same source forever.
  if ((err.code === 3 || err.code === 4) && state.transcodedFrom !== state.filePath) {
    state.transcodedFrom = state.filePath;
    startTranscode();
  }
});

// ==============================
// ffmpeg Transcoding
// ==============================
let transcodeRun = 0;

async function startTranscode() {
  if (!state.filePath) return;
  const run = ++transcodeRun;

  transcodeMsg.textContent = 'Transcoding with ffmpeg\u2026';
  transcodeBar.style.width = '0%';
  transcodePct.textContent = '0%';
  document.body.classList.add('transcoding');

  if (state.transcodeCancel) state.transcodeCancel();
  state.transcodeCancel = window.videoAPI.onTranscodeProgress((pct) => {
    transcodeBar.style.width = pct + '%';
    transcodePct.textContent = pct + '%';
  });

  const startedAt = loadSequence;
  const result = await window.videoAPI.transcodeFile(state.filePath);

  // Another file was opened while ffmpeg ran. The transcode runs off the main thread, so
  // it can finish in the gap before that load's cancel lands — and would then play the
  // previous file's conversion over the new one.
  // Or this run was stopped by a minimize and a newer one has taken its place.
  if (startedAt !== loadSequence || run !== transcodeRun) {
    if (result?.success && result.outputPath) window.videoAPI.cleanupTemp(result.outputPath);
    return;
  }

  if (state.transcodeCancel) { state.transcodeCancel(); state.transcodeCancel = null; }
  document.body.classList.remove('transcoding');

  if (!result || result.cancelled) return;

  if (result.success) {
    state.tempFile = result.outputPath;
    const fileUrl = await window.videoAPI.getFileUrl(result.outputPath);
    const sequence = ++loadSequence;
    filenameDisplay.textContent = titleOf(state.filePath);   // it said why it had to convert
    resetTimeModel();
    resetRecovery(true);
    updateTimelineDisplay();
    video.src = fileUrl;
    video.load();
    video.playbackRate = state.playbackRate;
    // The transcode is what plays now, and its frames are not the source's (a re-encode
    // to MP4 can drop or duplicate frames), so the frame table is read again from it.
    resetFine();
    startFrameProbe(result.outputPath, sequence);
    playVideoWhenReady(sequence);
  } else {
    filenameDisplay.textContent = '\u26A0 Transcode failed: ' + (result.error || 'unknown error');
  }
}

btnCancelTranscode.addEventListener('click', async () => {
  if (state.transcodeCancel) { state.transcodeCancel(); state.transcodeCancel = null; }
  await window.videoAPI.cancelTranscode();
  document.body.classList.remove('transcoding');
});

video.addEventListener('volumechange', syncVolumeControls);
video.addEventListener('ratechange', () => {
  if (video.playbackRate !== state.playbackRate) {
    setPlaybackRate(video.playbackRate);
  }
});

// Play/pause on click (pointer-events:none on controls when hidden means clicks land here)
// Long holds/drags (300+ms) are intentionally ignored.
let videoPointerDownAt = 0;
video.addEventListener('pointerdown', () => { videoPointerDownAt = Date.now(); });
video.addEventListener('click', () => {
  // A click that only dismissed a panel is not a play/pause.
  if (helpDismissClick) { helpDismissClick = false; return; }
  if ((state.zoomFill || state.zoom > 1) && panMoved) return;
  if (Date.now() - videoPointerDownAt <= 300) togglePlayPause();
});


// ==============================
// Seekbar
// ==============================
let isScrubbing = false;
let scrubTime = null;   // the seek the drag last asked for; what the precision ruler shows

seekbar.addEventListener('mousedown', (e) => {
  if (e.button !== 0) return;
  fineEatContextMenu = false;
  isScrubbing = true;
  scrubTime = null;
  updateFineVisibility();
});

seekbar.addEventListener('input', () => {
  let t = timeAtFraction(seekbar.value / 10000);
  if (t === null) return;
  if (state.sectionLoop) {
    t = Math.max(state.sectionStart, Math.min(state.sectionEnd, t));
  }
  if (recovery.active) recovery.at = t;
  video.currentTime = t;
  if (isScrubbing) {
    scrubTime = t;
    scheduleFineDraw();
  }
});

document.addEventListener('mouseup', (e) => {
  // Only the LEFT release ends a scrub: a right click mid-drag must not cut it short.
  if (!isScrubbing || e.button !== 0) return;
  isScrubbing = false;
  scrubTime = null;
  updateFineVisibility();    // a drag during playback lets the precision bar go again
  updateTimelineDisplay();   // resync to wherever the seek actually landed
});

// ==============================
// Volume
// ==============================
volumeBar.addEventListener('input', () => {
  video.volume = volumeBar.value / 100;
  video.muted = video.volume === 0;
});

btnMute.addEventListener('click', () => {
  video.muted = !video.muted;
  if (video.muted) {
    volumeBar.value = 0;
  } else {
    // Restore to current volume or default
    volumeBar.value = Math.round(video.volume * 100) || 100;
    if (video.volume === 0) video.volume = 1;
  }
});

// ==============================
// Playback Speed
// ==============================
speedBar.addEventListener('input', () => {
  setPlaybackRate(Number(speedBar.value), true);
});

btnSpeedDown.addEventListener('click', () => adjustPlaybackRate(-PLAYBACK_RATE_STEP));
btnSpeedUp.addEventListener('click', () => adjustPlaybackRate(PLAYBACK_RATE_STEP));
btnSpeedReset.addEventListener('click', () => setPlaybackRate(1));
speedBarMarker.addEventListener('mousedown', (e) => {
  e.preventDefault();
  const startX = e.clientX;
  let moved = false;

  const onMove = (moveEvent) => {
    if (!moved && Math.abs(moveEvent.clientX - startX) < 4) return;
    moved = true;
    const rect = speedBar.getBoundingClientRect();
    const pct = Math.max(0, Math.min(1, (moveEvent.clientX - rect.left) / rect.width));
    const rawRate = MIN_PLAYBACK_RATE + pct * (MAX_PLAYBACK_RATE - MIN_PLAYBACK_RATE);
    const step = Number(speedBar.step);
    setPlaybackRate(Math.round(rawRate / step) * step);
  };

  const onUp = () => {
    document.removeEventListener('mousemove', onMove);
    document.removeEventListener('mouseup', onUp);
    if (!moved) setPlaybackRate(1);
  };

  document.addEventListener('mousemove', onMove);
  document.addEventListener('mouseup', onUp);
});

// ==============================
// Hover UI Show/Hide
// ==============================
playerContainer.addEventListener('mouseenter', showUI);
playerContainer.addEventListener('mousemove', showUI);
playerContainer.addEventListener('mouseleave', scheduleHideUI);

const titlebar = document.getElementById('titlebar');
titlebar.addEventListener('mouseenter', () => clearTimeout(state.uiHideTimer));
titlebar.addEventListener('mouseleave', scheduleHideUI);

// ==============================
// Zoom-to-Fill Pan (mouse drag)
// ==============================
let isPanning = false;
let panMoved = false;
let panLastX = 0;
let panLastY = 0;

let panStartX = 0;
let panStartY = 0;
let panDownAt = 0;

// A plain drag pans only once the button has been held this long, so a quick click or a
// flick does not shove the picture; Ctrl+drag pans at once. Settings panel, 0 = off.
const PAN_HOLD_KEY = 'view.panHoldMs';
const PAN_HOLD_DEFAULT = 75;
const panHoldInput = document.getElementById('set-pan-hold');
let panHoldMs = readPanHold(localStorage.getItem(PAN_HOLD_KEY));

function readPanHold(raw) {
  const ms = raw === null || raw === '' ? PAN_HOLD_DEFAULT : Number(raw);
  return Number.isFinite(ms) ? Math.max(0, Math.min(1000, Math.round(ms))) : PAN_HOLD_DEFAULT;
}
function applyPanHoldSetting() {
  panHoldInput.value = panHoldMs;
  document.getElementById('pan-hold-ms').textContent = panHoldMs;
  document.body.classList.toggle('pan-hold-off', panHoldMs === 0);
}
panHoldInput.addEventListener('change', () => {
  panHoldMs = readPanHold(panHoldInput.value);
  localStorage.setItem(PAN_HOLD_KEY, String(panHoldMs));
  applyPanHoldSetting();
});
panHoldInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' || e.key === 'Escape') panHoldInput.blur();   // blur commits
});
window.addEventListener('storage', (e) => {
  if (e.key !== PAN_HOLD_KEY) return;
  panHoldMs = readPanHold(e.newValue);
  applyPanHoldSetting();
});
applyPanHoldSetting();

// Drag pans whenever there is something to pan: the free zoom (any mode) or zoom-to-fill.
playerContainer.addEventListener('mousedown', (e) => {
  if (e.button !== 0 || !state.filePath) return;
  if (!state.zoomFill && state.zoom <= 1) return;
  e.preventDefault();   // no text/image selection while dragging
  isPanning = true;
  panMoved = false;
  panDownAt = performance.now();
  panLastX = panStartX = e.clientX;
  panLastY = panStartY = e.clientY;
  document.body.classList.add('panning');
});

document.addEventListener('mousemove', (e) => {
  if (!isPanning) return;
  // A few pixels of hand jitter is still a click (play/pause), not a pan.
  if (Math.abs(e.clientX - panStartX) + Math.abs(e.clientY - panStartY) > 3) panMoved = true;
  // Still inside the hold: movement so far is dropped, so the pan starts from where the
  // pointer is when the hold ends instead of jumping to catch up.
  if (!e.ctrlKey && performance.now() - panDownAt < panHoldMs) {
    panLastX = e.clientX;
    panLastY = e.clientY;
    return;
  }
  const dx = e.clientX - panLastX;
  const dy = e.clientY - panLastY;
  panLastX = e.clientX;
  panLastY = e.clientY;

  const rect = playerContainer.getBoundingClientRect();

  // Free zoom: the picture follows the mouse 1:1 (translate is in container fractions).
  if (state.zoom > 1) {
    if (rect.width === 0 || rect.height === 0) return;
    state.zoomTx += dx / rect.width;
    state.zoomTy += dy / rect.height;
    applyZoomPan();
    return;
  }

  const videoAspect = (video.videoWidth || 16) / (video.videoHeight || 9);
  const containerAspect = rect.width / rect.height;

  if (videoAspect > containerAspect) {
    // Video wider than container — horizontal overflow, pan X only
    const renderedW = rect.height * videoAspect;
    const overflow = Math.max(0.01, renderedW - rect.width);
    state.panX = Math.max(0, Math.min(100, state.panX - dx / overflow * 100));
  } else {
    // Video taller than container — vertical overflow, pan Y only
    const renderedH = rect.width / videoAspect;
    const overflow = Math.max(0.01, renderedH - rect.height);
    state.panY = Math.max(0, Math.min(100, state.panY - dy / overflow * 100));
  }

  applyPan();
});

document.addEventListener('mouseup', () => {
  if (isPanning) {
    isPanning = false;
    document.body.classList.remove('panning');
  }
});

// Ctrl+wheel over the picture zooms toward the cursor — or the plain wheel too, when the
// "zoom without Ctrl" setting is on. preventDefault (non-passive) also stops the webview's
// own page zoom from taking the gesture.
const WHEEL_ZOOM_KEY = 'view.wheelZoomNoCtrl';
let wheelZoomNoCtrl = localStorage.getItem(WHEEL_ZOOM_KEY) === '1';

function applyWheelZoomSetting() {
  document.body.classList.toggle('wheel-zoom-free', wheelZoomNoCtrl);
  document.getElementById('set-wheel-zoom').checked = wheelZoomNoCtrl;
}
document.getElementById('set-wheel-zoom').addEventListener('change', (e) => {
  wheelZoomNoCtrl = e.target.checked;
  localStorage.setItem(WHEEL_ZOOM_KEY, wheelZoomNoCtrl ? '1' : '0');
  applyWheelZoomSetting();
});
// A clicked box gives the focus back, so Space plays / pauses again instead of re-toggling
// it. One reached by keyboard keeps it, or the next Tab would start over.
document.getElementById('pane-settings').addEventListener('change', (e) => {
  if (e.target.type === 'checkbox' && !panelByKeyboard) e.target.blur();
});
// Every player window shares this localStorage: keep the others in step.
window.addEventListener('storage', (e) => {
  if (e.key !== WHEEL_ZOOM_KEY) return;
  wheelZoomNoCtrl = e.newValue === '1';
  applyWheelZoomSetting();
});
applyWheelZoomSetting();

window.addEventListener('stylechange', () => scheduleFineDraw());

// The picker lists some thirty highlight colours. The categories and the clear colours stay
// in view; the rest fold away, and the fold's title names a colour picked from inside it.
{
  const picker = document.getElementById('style-picker');
  window.appStyle.mount(picker);
  const more = document.createElement('details');
  const summary = document.createElement('summary');
  const grids = [...picker.querySelectorAll('.style-grid-highlight, .style-grid-pairs')].slice(2);
  more.id = 'more-colours';
  more.append(summary);
  picker.append(more);
  for (const grid of grids) more.append(grid.previousElementSibling, grid);   // its label, then it

  const nameChosen = () => {
    const chosen = more.querySelector('.style-card.on .style-name');
    summary.textContent = chosen ? `More colours: ${chosen.textContent}` : 'More colours';
    return !!chosen;
  };
  more.open = nameChosen();
  window.addEventListener('stylechange', nameChosen);
}

playerContainer.addEventListener('wheel', (e) => {
  if (!e.ctrlKey && !wheelZoomNoCtrl) return;
  e.preventDefault();
  if (!state.filePath) return;
  // deltaMode 1 = lines (rare on Windows); normalise to roughly pixels.
  const delta = e.deltaMode === 1 ? e.deltaY * 33 : e.deltaY;
  zoomAt(Math.exp(-delta * 0.0015), e.clientX, e.clientY);
  if (delta < 0 && !zoomLogged) {
    zoomLogged = true;
    window.videoAPI.viewLogZoomed();
  }
}, { passive: false });

// ==============================
// Button Click Handlers
// ==============================
function startSectionMarkerDrag(isStart) {
  return (e) => {
    e.preventDefault();
    e.stopPropagation();

    const onMove = (moveEvent) => {
      const rect = seekbar.getBoundingClientRect();
      const time = timeAtFraction((moveEvent.clientX - rect.left) / rect.width);
      if (time === null) return;
      if (isStart) {
        state.sectionStart = Math.max(state.timeOrigin, Math.min(time, state.sectionEnd - 0.25));
      } else {
        state.sectionEnd = Math.min(video.duration, Math.max(time, state.sectionStart + 0.25));
      }
      updateSectionMarkers();
      if (video.currentTime < state.sectionStart) {
        video.currentTime = state.sectionStart;
      } else if (video.currentTime > state.sectionEnd) {
        video.currentTime = state.sectionEnd;
      }
      const markerTime = isStart ? state.sectionStart : state.sectionEnd;
      sectionDragTooltip.textContent = formatTime(markerTime - state.timeOrigin, playableDuration());
      sectionDragTooltip.style.left = percentAtTime(markerTime).toFixed(3) + '%';
      sectionDragTooltip.classList.add('visible');
    };

    const onUp = () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
      sectionDragTooltip.classList.remove('visible');
    };

    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
  };
}

sectionMarkerStart.addEventListener('mousedown', startSectionMarkerDrag(true));
sectionMarkerEnd.addEventListener('mousedown', startSectionMarkerDrag(false));

// Crop box: drag the body to move, drag a handle to resize.
cropBox.addEventListener('mousedown', (e) => {
  if (e.target.classList.contains('crop-handle')) return;
  startCropDrag('move')(e);
});
cropBox.querySelectorAll('.crop-handle').forEach((handle) => {
  handle.addEventListener('mousedown', startCropDrag('resize', handle.dataset.handle));
});

// Keep the crop overlay aligned with the letterboxed video as the window resizes.
const cropResizeObserver = new ResizeObserver(() => updateCropOverlay());
cropResizeObserver.observe(playerContainer);

btnSaveSection.addEventListener('click', async () => {
  if (!state.filePath || !state.sectionLoop || !isFinite(video.duration)) return;

  // What to save is settled now. Playback goes on behind the dialog, and with autoplay it
  // can move to the next video: read afterwards, the save cut THAT one under this name.
  const sourcePath = state.filePath;
  const { sectionStart, sectionEnd, stripAudio } = state;
  const crop = state.cropActive ? computeCrop() : null;

  const srcNorm = sourcePath.replace(/\\/g, '/');
  const dir     = srcNorm.includes('/') ? srcNorm.slice(0, srcNorm.lastIndexOf('/')) : '';
  const base    = srcNorm.split('/').pop();
  const stem    = base.includes('.') ? base.slice(0, base.lastIndexOf('.')) : base;
  const defaultPath = (dir ? dir + '/' : '') + stem + '_cut.mp4';

  const outputPath = await window.videoAPI.saveSectionDialog(defaultPath.replace(/\//g, '\\'));
  if (!outputPath) return;

  // Saving over the file we're playing is a normal thing to want (drop the first few
  // seconds, keep the name). It only works if we let go of the file first: while the
  // <video> element holds it open, Windows refuses to replace it. Asked of the backend
  // rather than string-compared here, because `Clip.mp4` and `clip.mp4` are one file.
  const playingPath = state.filePath;
  const replacesPlaying = await window.videoAPI.isSameVideoFile(playingPath, outputPath);
  const cutStart = samePath(playingPath, sourcePath) ? Math.max(sectionStart, state.timeOrigin) : 0;
  const sequence = loadSequence;
  const resumeAt = video.currentTime;
  const wasPlaying = !video.paused && !video.ended;
  let saved = false;
  let statusText = '';
  let statusMs = 0;

  const prevName = filenameDisplay.textContent;
  saveMsg.textContent = crop ? 'Saving cropped A-B section…' : 'Saving A-B section…';
  document.body.classList.add('saving');
  btnSaveSection.disabled = true;

  if (replacesPlaying) {
    video.pause();
    video.removeAttribute('src');
    video.load(); // drops WebView2's handle on the file about to be replaced
    window.videoAPI.viewLogVideo(null, 'auto');   // what comes back is a different video
  }

  try {
    // Ok carries a note, e.g. that the file it replaced went to the Recycle Bin.
    const note = await window.videoAPI.saveSection(
      sourcePath, sectionStart, sectionEnd, outputPath, stripAudio, crop,
    );
    saved = true;
    statusText = 'Saved: ' + fileNameOf(outputPath) + (note ? ' — ' + note : '');
    statusMs = note ? 5000 : 3000;
  } catch (err) {
    statusText = '⚠ Save failed: ' + (err?.message || String(err));
    statusMs = 6000;
  } finally {
    if (replacesPlaying) {
      sectionPositions.delete(playingPath);
      if (saved) fileRevisions.set(playingPath, Date.now());
    }
    // Unless another video was opened during the save: that one stays.
    if (replacesPlaying && sequence === loadSequence) {
      // We let go of the file, so it has to come back either way — it's a different
      // video now if the save landed, the untouched original if it didn't. A-B markers
      // pointed into the old timeline, so they go.
      state.sectionStart = 0;
      state.sectionEnd = 0;
      // Everything before the cut is gone from the file, so the playhead moves back by
      // that much to stay on the same frame. Attached before the load so a fast
      // loadedmetadata can't fire first.
      const resumeTo = saved ? resumeAt - cutStart : resumeAt;
      video.addEventListener('loadedmetadata', () => {
        video.currentTime = Math.max(0, Math.min(resumeTo, video.duration || 0));
      }, { once: true });
      await loadFile(playingPath, wasPlaying, false, 'auto');
    }
    document.body.classList.remove('saving');
    btnSaveSection.disabled = false;
    // Shown only now: the reload above writes the plain filename into this same line, and
    // used to wipe the result of every save over the source before anyone could read it.
    const restoreTo = filenameDisplay.textContent || prevName;
    filenameDisplay.textContent = statusText;
    setTimeout(() => {
      if (filenameDisplay.textContent === statusText) filenameDisplay.textContent = restoreTo;
    }, statusMs);
  }
});

btnPlay.addEventListener('click', togglePlayPause);
btnLoop.addEventListener('click', toggleLoop);
btnSectionLoop.addEventListener('click', toggleSectionLoop);
btnCrop.addEventListener('click', toggleCrop);
btnStripAudio.addEventListener('click', toggleStripAudio);
btnAutoSwitch.addEventListener('click', toggleAutoSwitch);
btnAutoplaySwitched.addEventListener('click', toggleAutoplaySwitched);
document.getElementById('set-autoplay-switched').addEventListener('change', toggleAutoplaySwitched);
btnPrev.addEventListener('click', () => navigateFolder(-1));
btnNext.addEventListener('click', () => navigateFolder(1));
btnOpen.addEventListener('click', openFileDialog);
btnOpenEmpty.addEventListener('click', openFileDialog);
btnRecent.addEventListener('click', toggleRecent);
btnRecentEmpty.addEventListener('click', toggleRecent);
btnMinimize.addEventListener('click', async () => {
  await enterHiddenWindowState();
  window.videoAPI.minimize();
});
btnMaximize.addEventListener('click', () => window.videoAPI.maximize());
btnClose.addEventListener('click', () => {
  state.closing = true;
  window.videoAPI.close();
});

btnFullscreen.addEventListener('click', () => {
  window.videoAPI.toggleFullscreen();
});

// ==============================
// Settings & keys panel (the title-bar cog = settings, ? / F1 = keys)
// ==============================
const helpPanel    = document.getElementById('help-panel');
const btnHelp      = document.getElementById('btn-help');
const btnHelpClose = document.getElementById('btn-help-close');

// Tab was used in the panel since the last click: Enter and Space then belong to the
// focused control, not to the player.
let panelByKeyboard = false;
helpPanel.addEventListener('focusin', () => { panelByKeyboard = lastInputWasTab; });
let lastInputWasTab = false;
document.addEventListener('keydown', (e) => { if (e.key === 'Tab') lastInputWasTab = true; }, true);
document.addEventListener('pointerdown', () => { lastInputWasTab = panelByKeyboard = false; }, true);

const helpTabs     = { settings: document.getElementById('tab-settings'), keys: document.getElementById('tab-keys') };
let helpTab = null;   // the tab on screen; null while the panel is closed

// Each pane scrolls by itself and stays where it was, so going back and forth loses nothing.
function showHelp(tab) {
  if (tab !== null) hideRecent();
  helpTab = tab;
  helpPanel.hidden = tab === null;
  btnHelp.classList.toggle('active', tab !== null);
  for (const [name, button] of Object.entries(helpTabs)) {
    button.setAttribute('aria-selected', String(name === tab));
    document.getElementById(`pane-${name}`).hidden = name !== tab;
  }
}
const toggleHelp = (tab) => showHelp(helpTab === tab ? null : tab);

btnHelp.addEventListener('click', () => showHelp(helpTab === null ? 'settings' : null));
btnHelpClose.addEventListener('click', () => showHelp(null));
for (const [name, button] of Object.entries(helpTabs)) button.addEventListener('click', () => showHelp(name));

// ---- Find a key ----
// One character is a key: "m" lists what M does, not every line with an m in it.
const keysFilter = document.getElementById('keys-filter');

function filterKeys() {
  const query = keysFilter.value.trim().toLowerCase();
  document.getElementById('pane-keys').scrollTop = 0;
  let any = false;
  for (const section of document.querySelectorAll('#pane-keys section')) {
    const title = section.querySelector('h3').textContent.toLowerCase();
    let shown = false;
    for (const dt of section.querySelectorAll('dt')) {
      const dd = dt.nextElementSibling;
      const hit = query.length === 1
        ? [...dt.querySelectorAll('kbd')].some((kbd) => kbd.textContent.toLowerCase() === query)
        : `${title} ${dt.textContent} ${dd.textContent}`.toLowerCase().includes(query);
      dt.hidden = dd.hidden = !hit;
      shown ||= hit;
    }
    section.hidden = !shown;
    any ||= shown;
  }
  document.getElementById('keys-none').hidden = any;
}
keysFilter.addEventListener('input', filterKeys);
keysFilter.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  e.stopPropagation();
  if (keysFilter.value) { keysFilter.value = ''; filterKeys(); } else showHelp(null);
});
// The panel lives inside #player-container: keep its clicks, drags and wheel (it scrolls)
// from reaching the container's pan / Ctrl+wheel zoom and the video's play toggle.
for (const type of ['mousedown', 'pointerdown', 'click', 'wheel']) {
  helpPanel.addEventListener(type, (e) => e.stopPropagation());
}
// Clicking anywhere else closes it (the ? button toggles on its own). On the video that
// click only dismisses — it does not also start or stop playback.
let helpDismissClick = false;
document.addEventListener('mousedown', (e) => {
  helpDismissClick = false;
  if (!helpPanel.hidden && !helpPanel.contains(e.target) && !btnHelp.contains(e.target)) {
    showHelp(null);
    helpDismissClick = e.target === video;
  }
  if (!recentPanel.hidden && !btnRecent.contains(e.target) && !btnRecentEmpty.contains(e.target)) {
    hideRecent();
    helpDismissClick = e.target === video;
  }
});

// ==============================
// Keyboard Shortcuts
// ==============================
// On / off keys act once per press; held down, they flickered at the key-repeat rate.
const TOGGLE_KEYS = new Set([' ', '?', 'F1', 'a', 'f', 'l', 'm', 'p', 'q', 'r', 's', 'z']);

// Whole hundredths: ten steps of 0.1 down from 1 otherwise stop at 1e-16, not silence.
function steppedVolume(delta) {
  return clamp(Math.round((video.volume + delta) * 100) / 100, 0, 1);
}

document.addEventListener('keydown', async (e) => {
  // Let range inputs handle their own arrow keys only when focused
  const focused = document.activeElement;
  const isRangeInput = focused === seekbar || focused === volumeBar || focused === speedBar;

  // Never steal from text inputs (none expected, but defensive)
  if (focused && focused.tagName === 'INPUT' && focused.type !== 'range') return;

  if (panelByKeyboard && helpPanel.contains(focused) && ['Tab', 'Enter', ' '].includes(e.key)) return;

  // Blur any focused UI control on keyboard shortcuts to prevent focus ring highlights.
  // Volume/speed bars keep focus only when navigated with their own arrow keys.
  if (focused && focused !== document.body) {
    const keepFocus = isRangeInput && !e.ctrlKey &&
      (focused === volumeBar || focused === speedBar) &&
      (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'ArrowUp' || e.key === 'ArrowDown');
    if (!keepFocus) focused.blur();
  }

  if (e.repeat && !e.ctrlKey && !e.metaKey &&
      TOGGLE_KEYS.has(e.key.length === 1 ? e.key.toLowerCase() : e.key)) {
    e.preventDefault();
    return;
  }

  switch (true) {
    case e.ctrlKey && e.key === 'f' && helpTab === 'keys': {
      e.preventDefault();
      keysFilter.focus();
      break;
    }

    case (e.key === '?' || e.key === 'F1') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();   // F1 would otherwise open WebView2's help
      toggleHelp('keys');
      break;
    }

    case e.key === 'Escape' && !helpPanel.hidden: {
      showHelp(null);
      break;
    }

    case e.key === 'Escape' && !recentPanel.hidden: {
      hideRecent();
      break;
    }

    case (e.key === 'r' || e.key === 'R') && !e.ctrlKey && !e.metaKey && !e.shiftKey: {
      e.preventDefault();
      toggleRecent();
      break;
    }

    case e.code === 'Space' && !e.shiftKey && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      togglePlayPause();
      break;
    }

    case (e.key === 'f' || e.key === 'F') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      window.videoAPI.toggleFullscreen();
      break;
    }

    case e.shiftKey && (e.key === 'Q' || e.key === 'q'): {
      e.preventDefault();
      toggleNoUI();
      break;
    }

    // Precision layer: Shift+←/→ = exactly one frame, Ctrl+Shift = 10. Must precede the
    // plain-arrow coarse seek below, which does not look at modifiers.
    case e.shiftKey && !e.metaKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight'): {
      e.preventDefault();
      fineStep((e.key === 'ArrowRight' ? 1 : -1) * (e.ctrlKey ? 10 : 1));
      break;
    }

    case (e.key === 'g' || e.key === 'G') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      openFineGoto();
      break;
    }

    // E = pop the frame out, Shift+E = minimize / restore all frames. Not on key repeat:
    // holding E during playback would fill every slot.
    case (e.key === 'e' || e.key === 'E') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      if (e.repeat) break;
      if (e.shiftKey) window.videoAPI.toggleFramesMinimized();
      else popOutFrame();
      break;
    }

    case (e.key === 'p' || e.key === 'P') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      toggleFineVisible();
      break;
    }

    // Seek bounds are the time origin, not 0: on a stream whose timestamps start late,
    // clamping at 0 asks for a position the element cannot reach and it silently stays
    // put. Right-arrow no longer needs a finite duration either — seeking forward in a
    // stream of unknown length is perfectly meaningful.
    // The jump is 5 s of *watching time* at the current speed: 5 × rate of video time
    // (0.25× → 1.25 s, 1× → 5 s, 2× → 10 s).
    case e.key === 'ArrowLeft' && focused !== volumeBar && focused !== speedBar: {
      e.preventDefault();
      if (!canSeek()) break;
      const leftMin = state.sectionLoop ? state.sectionStart : state.timeOrigin;
      video.currentTime = Math.max(leftMin, video.currentTime - seekStepSeconds());
      break;
    }

    case e.key === 'ArrowRight' && focused !== volumeBar && focused !== speedBar: {
      e.preventDefault();
      if (!canSeek()) break;
      const span = playableDuration();
      const rightMax = state.sectionLoop
        ? state.sectionEnd
        : (span === null ? Infinity : state.timeOrigin + span);
      video.currentTime = Math.min(rightMax, video.currentTime + seekStepSeconds());
      break;
    }

    case (e.key === ',' || e.key === '<') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      stepFrame(-1);
      break;
    }

    case (e.key === '.' || e.key === '>') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      stepFrame(1);
      break;
    }

    // C = reset the free zoom/pan (and re-centre a zoom-to-fill pan).
    case (e.key === 'c' || e.key === 'C') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      resetZoomPan();
      if (state.zoomFill) recenterPan();
      break;
    }

    case (e.key === 's' || e.key === 'S') && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      toggleSubtitles();
      break;
    }

    // Ctrl+↑/↓ = speed. Must precede the plain ↑/↓ volume cases, which don't check Ctrl.
    // Works even with a slider focused (the blur above already released it).
    case e.ctrlKey && !e.metaKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown'): {
      e.preventDefault();
      stepPlaybackRateCoarse(e.key === 'ArrowUp' ? 1 : -1);
      break;
    }

    // Normal (1×) speed: plain 0, or Ctrl+0 to pair with Ctrl+↑/↓ (also swallows
    // WebView2's zoom-reset on that chord).
    case e.key === '0' && !e.metaKey: {
      e.preventDefault();
      setPlaybackRate(1);
      break;
    }

    // Not the seekbar: focused by a click, it took the first ↑/↓ as a nudge of its thumb.
    case e.key === 'ArrowUp' && focused !== volumeBar && focused !== speedBar: {
      e.preventDefault();
      video.volume = steppedVolume(0.1);
      volumeBar.value = Math.round(video.volume * 100);
      video.muted = false;
      break;
    }

    case e.key === 'ArrowDown' && focused !== volumeBar && focused !== speedBar: {
      e.preventDefault();
      video.volume = steppedVolume(-0.1);
      volumeBar.value = Math.round(video.volume * 100);
      break;
    }

    case e.key === '[' && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      adjustPlaybackRate(-PLAYBACK_RATE_STEP);
      break;
    }

    case e.key === ']' && !e.ctrlKey && !e.metaKey: {
      e.preventDefault();
      adjustPlaybackRate(PLAYBACK_RATE_STEP);
      break;
    }

    case e.key === 'n' || e.key === 'N': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        navigateFolder(1);
      }
      break;
    }

    case e.key === 'b' || e.key === 'B': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        navigateFolder(-1);
      }
      break;
    }

    case e.key === 'l' || e.key === 'L': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        toggleLoop();
      }
      break;
    }

    case (e.key === 'a' || e.key === 'A') && e.shiftKey: {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        toggleAutoplaySwitched();
      }
      break;
    }

    case e.key === 'a' || e.key === 'A': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        toggleAutoSwitch();
      }
      break;
    }

    case e.key === 'm' || e.key === 'M': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        video.muted = !video.muted;
        if (video.muted) {
          volumeBar.value = 0;
        } else {
          volumeBar.value = Math.round(video.volume * 100) || 100;
          if (video.volume === 0) video.volume = 1;
        }
      }
      break;
    }

    case e.key === 'z' || e.key === 'Z': {
      if (!e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        toggleZoomFill();
      }
      break;
    }

    case e.key === 'x' || e.key === 'X': {
      if (!e.ctrlKey && !e.metaKey && state.zoomFill) {
        e.preventDefault();
        recenterPan();
      }
      break;
    }

    case e.key === 'Escape': {
      const isFS = await window.videoAPI.isFullscreen();
      if (isFS) {
        window.videoAPI.toggleFullscreen();
      } else if (state.zoomFill) {
        exitZoomFill();
      } else if (state.noUI) {
        toggleNoUI();
      }
      break;
    }
  }
});

// ==============================
// Drag-and-Drop
// ==============================
document.addEventListener('dragover', (e) => {
  e.preventDefault();
  e.stopPropagation();
  document.body.classList.add('drag-over');
});

document.addEventListener('dragleave', (e) => {
  // Only remove the class if leaving the window entirely
  if (!e.relatedTarget) {
    document.body.classList.remove('drag-over');
  }
});

document.addEventListener('drop', (e) => {
  e.preventDefault();
  e.stopPropagation();
  document.body.classList.remove('drag-over');

  const VIDEO_EXTS = /\.(mp4|webm|mov|mkv|avi|flv|m4v|wmv|ts|mpg|mpeg|3gp)$/i;
  const files = Array.from(e.dataTransfer.files);
  // Electron exposes File.path with the absolute filesystem path
  const videoFile = files.find(f => VIDEO_EXTS.test(f.name) && f.path);
  if (videoFile) {
    loadFile(videoFile.path, true);
  }
});

// WebView2 does not fire `visibilitychange` for a minimize or restore — measured: the
// page stayed "visible" and playback ran straight through a taskbar minimize. So the
// pause-while-hidden path only ever ran for the app's own minimize button, and a window
// minimized by that button but restored from the taskbar never resumed at all. Rust
// watches the real window state and tells us. The listener below stays as a second
// source (it does fire when the whole page is backgrounded).
window.videoAPI.onMinimizeChange((minimized) => {
  if (state.closing) return;
  if (minimized) enterHiddenWindowState();
  else leaveHiddenWindowState();
});

document.addEventListener('visibilitychange', () => {
  if (state.closing) return;

  if (document.visibilityState === 'hidden') {
    enterHiddenWindowState();
  } else {
    leaveHiddenWindowState();
  }
});

window.addEventListener('pagehide', () => {
  state.closing = true;
});

window.addEventListener('beforeunload', () => {
  state.closing = true;
});

window.videoAPI.onTauriDragEnter(() => {
  document.body.classList.add('drag-over');
});

window.videoAPI.onTauriDragLeave(() => {
  document.body.classList.remove('drag-over');
});

window.videoAPI.onTauriDragDrop((payload) => {
  document.body.classList.remove('drag-over');

  const VIDEO_EXTS = /\.(mp4|webm|mov|mkv|avi|flv|m4v|wmv|ts|mpg|mpeg|3gp)$/i;
  const paths = Array.isArray(payload?.paths) ? payload.paths : [];
  const videoFile = paths.find(p => VIDEO_EXTS.test(p));
  if (videoFile) {
    loadFile(videoFile, true);
  }
});

// ==============================
// CLI / File Association / Second-launch handover
// ==============================
// A second launch hands its file to this process and exits, and the backend opens it in
// a new window — or in a window that is still empty — never over a video already
// playing. Every window runs this same page.
//
// The order matters: register the listener, and only then tell the backend we are ready,
// so a file handed to this window mid-startup is parked rather than emitted into nothing.
// `frontendReady` returns whatever was parked, or this process's own command-line file.
(async () => {
  await window.videoAPI.onOpenFile((filePath) => {
    if (filePath) openFromOutside(filePath);
  });

  const initial = await window.videoAPI.frontendReady().catch(() => null);
  if (initial) openFromOutside(initial);
})();

setPlaybackRate(1);
syncVolumeControls();
resetTimeModel();
resetFrameMeasurement();
