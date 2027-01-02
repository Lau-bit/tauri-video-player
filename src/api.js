'use strict';

const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const listen = tauri?.event?.listen;
const dialog = tauri?.dialog;
const convertFileSrc = tauri?.core?.convertFileSrc;

if (!invoke || !listen || !dialog || !convertFileSrc) {
  console.error('Tauri API is not available.');
}

// Every player window runs in one process, and a plain `listen` hears every window's
// events: Tauri delivers an event aimed at one window to every listener registered for
// "any" target — so a file dropped on one window loaded in all of them. Listen as this
// window only.
const windowLabel = tauri?.webviewWindow?.getCurrentWebviewWindow?.()?.label;
const listenHere = (event, handler) =>
  listen(event, handler, windowLabel ? { target: { kind: 'WebviewWindow', label: windowLabel } } : undefined);

const VIDEO_FILTERS = [
  {
    name: 'Video Files',
    extensions: ['mp4', 'webm', 'mov', 'mkv', 'avi', 'flv', 'm4v', 'wmv', 'ts', 'mpg', 'mpeg', '3gp'],
  },
  { name: 'All Files', extensions: ['*'] },
];

window.videoAPI = {
  openFile: async () => {
    // Starts in the newest Recordings month folder; null (none found) leaves the
    // dialog to Windows' own default.
    const defaultPath = await invoke('default_open_dir').catch(() => null);
    const selected = await dialog.open({
      multiple: false,
      directory: false,
      filters: VIDEO_FILTERS,
      ...(defaultPath ? { defaultPath } : {}),
    });
    return selected || null;
  },

  getFolderFiles: filePath => invoke('get_folder_files', { filePath }),
  getFileUrl: filePath => convertFileSrc(filePath),
  // The files Personal Media Viewer opened this window with (media_list.rs), and its NSFW view as it changes.
  mediaList: file => invoke('media_list', { file }),
  mediaLive: since => invoke('media_live', { since }),
  // Why the file cannot be read just now, in words, or null when it can.
  videoFileProblem: filePath => invoke('video_file_problem', { filePath }).catch(() => null),
  logSourceFailure: (filePath, detail) => invoke('log_source_failure', { filePath, detail }).catch(() => {}),
  getCodecInfo: filePath => invoke('get_codec_info', { filePath }),

  toggleFullscreen: () => invoke('window_toggle_fullscreen'),
  isFullscreen: () => invoke('window_is_fullscreen'),
  minimize: () => invoke('window_minimize'),
  maximize: () => invoke('window_toggle_maximize'),
  isMaximized: () => invoke('window_is_maximized'),
  close: () => invoke('window_close'),
  startWindowDrag: () => invoke('window_start_drag'),

  onMaximizeChange: callback => {
    let unlisten = null;
    listenHere('window-maximize-changed', event => callback(event.payload)).then(fn => {
      unlisten = fn;
    });
    return () => {
      if (unlisten) unlisten();
    };
  },

  // Videos opened lately: [{ path, openedMs }], newest first, only those that are there.
  recentVideos: () => invoke('recent_list'),
  addRecentVideo: filePath => invoke('recent_add', { filePath }).catch(() => {}),
  clearRecentVideos: () => invoke('recent_clear'),

  getAutoplaySwitched: () => invoke('get_autoplay_switched'),
  setAutoplaySwitched: autoplaySwitched => invoke('set_autoplay_switched', { autoplaySwitched }),

  saveSection: (filePath, start, end, outputPath, stripAudio, crop) =>
    invoke('save_section', { filePath, start, end, outputPath, stripAudio, crop: crop ?? null }),
  isSameVideoFile: (a, b) => invoke('is_same_video_file', { a, b }),
  saveSectionDialog: defaultPath =>
    dialog.save({
      title: 'Save A-B Section',
      defaultPath,
      filters: [
        { name: 'MP4 Video', extensions: ['mp4'] },
        { name: 'All Files', extensions: ['*'] },
      ],
    }),

  transcodeFile: filePath => invoke('transcode_file', { filePath }),
  cancelTranscode: () => invoke('cancel_transcode'),
  cleanupTemp: filePath => invoke('cleanup_temp', { filePath }),
  onTranscodeProgress: callback => {
    let unlisten = null;
    listenHere('video-transcode-progress', event => callback(event.payload)).then(fn => {
      unlisten = fn;
    });
    return () => {
      if (unlisten) unlisten();
    };
  },

  // Resolves only once the listener is actually registered, so the page can tell the
  // backend it is ready without a gap a handover could fall into.
  onOpenFile: callback => listenHere('video-open-file', event => callback(event.payload)),

  // Announces that the page can receive files, and returns the one it should open:
  // a file handed to this window before its page existed, otherwise (main window only)
  // this process's own argument.
  frontendReady: () => invoke('frontend_ready'),

  // This window now has a video, so the next file opened from Explorer gets a window of
  // its own instead of replacing it.
  markWindowOccupied: () => invoke('mark_window_occupied'),

  getSubtitles: filePath => invoke('get_subtitles', { filePath }),

  // Every frame's presentation time (ffprobe), for the precision seek layer.
  probeFrames: filePath => invoke('probe_frames', { filePath }),

  // Popped-out frames. Claim first (is it already out? is there room?), then either send
  // its pixels to the claimed slot or give the slot back.
  claimFrame: (filePath, timeUs, picture) => invoke('frame_claim', { filePath, timeUs, picture }),
  openFrame: (label, rgba) => invoke('frame_open', rgba, { headers: { 'x-frame-label': label } }),
  releaseFrame: label => invoke('frame_release', { label }),
  framesState: () => invoke('frames_state'),
  onFramesChanged: callback => listenHere('frames-changed', event => callback(event.payload)),
  toggleFramesMinimized: () => invoke('frames_toggle_minimized'),
  closeAllFrames: () => invoke('frames_close_all'),
  // Asked by a frame window about itself (frame-view.js).
  frameInfo: () => invoke('frame_info'),
  // Popped-out frames are covered together with the video they came from.
  coverFrames: files => tauri.event.emit('frames-view', { owner: windowLabel, ...files }).catch(() => {}),
  onFramesView: callback => tauri.event.listen('frames-view', event => callback(event.payload)),
  copyFrame: () => invoke('frame_copy', { label: windowLabel }),
  minimizeFrame: () => invoke('frame_minimize'),
  onFrameFlash: callback => listenHere('frame-flash', () => callback()),
  framesOnTop: () => invoke('frames_on_top'),
  toggleFramesOnTop: () => invoke('frames_toggle_on_top'),

  // Viewing log (src-tauri/src/view_log.rs). Never worth an error in the user's face.
  viewLogVideo: (path, how) => invoke('view_log_video', { path, how }).catch(() => {}),
  viewLogPlayback: playback => invoke('view_log_playback', { playback }).catch(() => {}),
  viewLogFrame: (covered = false) => invoke('view_log_frame', { covered }).catch(() => {}),
  viewLogZoomed: () => invoke('view_log_zoomed').catch(() => {}),

  onMinimizeChange: callback => {
    let unlisten = null;
    listenHere('window-minimize-changed', event => callback(event.payload)).then(fn => {
      unlisten = fn;
    });
    return () => {
      if (unlisten) unlisten();
    };
  },
  onTauriDragEnter: callback => listenHere('tauri://drag-enter', event => callback(event.payload)),
  onTauriDragLeave: callback => listenHere('tauri://drag-leave', event => callback(event.payload)),
  onTauriDragDrop: callback => listenHere('tauri://drag-drop', event => callback(event.payload)),
};
