'use strict';

// One popped-out video frame. Behaves like the floating image windows of
// clipboard-manager-tauri / super-image-viewer: the outer band moves the window, wheel
// zooms toward the cursor, dragging the middle pans while zoomed, double-click closes.

const api = window.videoAPI;
const img = document.getElementById('image');
const closeZone = document.getElementById('close-zone');
const contextMenu = document.getElementById('context-menu');
const menuOnTop = document.getElementById('menu-on-top');
const toast = document.getElementById('toast');
let source = '';    // the video it came from
let owner = '';     // the player window it was popped out of

// The player window follows Personal Media Viewer's NSFW view, and its frames with it: covered, never closed.
api.onFramesView(view => {
  if (view.owner !== owner) return;
  const was = document.body.classList.contains('is-covered') || document.body.classList.contains('is-veiled');
  document.body.classList.toggle('is-covered', view.hidden.includes(source));
  document.body.classList.toggle('is-veiled', view.blurred.includes(source));
  const now = document.body.classList.contains('is-covered') || document.body.classList.contains('is-veiled');
  if (was !== now) api.viewLogFrame(now);
});

// --- Load -----------------------------------------------------------------
async function init() {
  try {
    const info = await api.frameInfo();
    if (!info) throw new Error('no frame assigned');
    ({ source, owner } = info);
    img.src = api.getFileUrl(info.path);
    img.alt = info.name;
    document.getElementById('frame-name').textContent = info.name;
    document.getElementById('menu-title').textContent = `${info.name} — ${info.fileName}`;
    document.title = `${info.name} — ${info.fileName}`;
  } catch (error) {
    console.error('Failed to load the frame:', error);
    document.body.classList.add('load-error');
  }
}
img.addEventListener('error', () => document.body.classList.add('load-error'));
img.addEventListener('load', () => api.viewLogFrame(), { once: true });

// Popping out a frame that is already out points at its window instead.
api.onFrameFlash(() => {
  document.body.classList.remove('flash');
  void document.body.offsetWidth;   // restart the animation if one is running
  document.body.classList.add('flash');
});

// --- Zoom & pan -----------------------------------------------------------
// The <img> fills the window; it is transformed (origin 0,0) to zoom/pan.
const MIN_SCALE = 0.1;
const MAX_SCALE = 20;
let scale = 1;
let panX = 0;
let panY = 0;
let zoomLogged = false;

function applyTransform(animate = false) {
  img.style.transition = animate ? 'transform 0.2s ease-out' : '';
  img.style.transform = `translate(${panX}px, ${panY}px) scale(${scale})`;
  // Past 1:1 (in physical pixels) show the frame's real pixels, not a blur of them.
  const fit = Math.min(innerWidth / (img.naturalWidth || 1), innerHeight / (img.naturalHeight || 1));
  img.classList.toggle('pixelated', fit * scale * devicePixelRatio >= 3);
}

function recenter() {
  scale = 1;
  panX = 0;
  panY = 0;
  applyTransform(true);
}

function zoomAt(clientX, clientY, factor) {
  const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale * factor));
  if (next === scale) return;
  // Keep the point under the cursor fixed: screen = pan + scale * boxPoint.
  panX = clientX - (clientX - panX) * (next / scale);
  panY = clientY - (clientY - panY) * (next / scale);
  scale = next;
  applyTransform();
}

const isZoomed = () => scale !== 1 || panX !== 0 || panY !== 0;

img.addEventListener('wheel', (e) => {
  e.preventDefault();
  zoomAt(e.clientX, e.clientY, e.deltaY < 0 ? 1.1 : 1 / 1.1);
  if (e.deltaY < 0 && !zoomLogged) {
    zoomLogged = true;
    api.viewLogZoomed();
  }
}, { passive: false });

// --- Moving the window / panning --------------------------------------------
// Outer band (about a title bar thick) drags the window; the middle pans a zoomed frame.
const EDGE_THICKNESS = 32;
let pan = null;   // { id, startX, startY, originX, originY }

function isEdgeZone(x, y) {
  return x <= EDGE_THICKNESS || y <= EDGE_THICKNESS ||
    x >= innerWidth - EDGE_THICKNESS || y >= innerHeight - EDGE_THICKNESS;
}

document.addEventListener('pointerdown', (e) => {
  if (closeZone.contains(e.target) || contextMenu.contains(e.target)) return;
  closeContextMenu();
  if (e.button !== 0 || e.detail > 1) return;
  if (isEdgeZone(e.clientX, e.clientY)) {
    api.startWindowDrag().catch(console.error);
  } else if (isZoomed()) {
    pan = { id: e.pointerId, startX: e.clientX, startY: e.clientY, originX: panX, originY: panY };
    img.setPointerCapture(e.pointerId);
    e.preventDefault();
  }
});

document.addEventListener('pointermove', (e) => {
  if (pan && e.pointerId === pan.id) {
    panX = pan.originX + (e.clientX - pan.startX);
    panY = pan.originY + (e.clientY - pan.startY);
    applyTransform();
    img.style.cursor = 'grabbing';
  } else if (isEdgeZone(e.clientX, e.clientY)) {
    img.style.cursor = 'move';
  } else {
    img.style.cursor = isZoomed() ? 'grab' : '';
  }
});

function endPan(e) {
  if (!pan || e.pointerId !== pan.id) return;
  pan = null;
  img.style.cursor = '';
}
img.addEventListener('pointerup', endPan);
img.addEventListener('pointercancel', endPan);
img.addEventListener('dblclick', closeWindow);

// --- Corner controls --------------------------------------------------------
let controlsPinned = false;

document.getElementById('btn-drag').addEventListener('pointerdown', (e) => {
  if (e.button !== 0) return;
  closeContextMenu();
  e.preventDefault();
  // The native drag drops :hover; keep the controls up until the pointer really leaves.
  controlsPinned = true;
  closeZone.classList.add('keep-visible');
  api.startWindowDrag().catch(console.error);
});

document.addEventListener('mousemove', (e) => {
  // While a button is held this is the native drag, whose coordinates can be stray.
  if (!controlsPinned || e.buttons !== 0) return;
  const r = closeZone.getBoundingClientRect();
  const margin = 12;
  if (e.clientX < r.left - margin || e.clientX > r.right + margin ||
      e.clientY < r.top - margin || e.clientY > r.bottom + margin) {
    releaseControls();
  }
});

function releaseControls() {
  controlsPinned = false;
  closeZone.classList.remove('keep-visible');
}

document.getElementById('btn-minimize').addEventListener('click', (e) => {
  if (e.shiftKey) minimizeAll(); else minimizeWindow();
});
document.getElementById('btn-close').addEventListener('click', closeWindow);

// --- Actions ----------------------------------------------------------------
function closeWindow() {
  api.close().catch(console.error);
}

function minimizeWindow() {
  releaseControls();
  api.minimizeFrame().catch(console.error);
}

// This window is on screen, so the toggle can only mean "minimize" here.
function minimizeAll() {
  releaseControls();
  api.toggleFramesMinimized().catch(console.error);
}

let toastTimer = null;
function showToast(message) {
  clearTimeout(toastTimer);
  toast.textContent = message;
  toast.classList.add('visible');
  toastTimer = setTimeout(() => toast.classList.remove('visible'), 1300);
}

async function copyFrame() {
  try {
    await api.copyFrame();
    showToast('Copied');
  } catch (error) {
    console.error('Copy failed:', error);
    showToast('Could not copy');
  }
}

// --- Context menu -------------------------------------------------------------
function renderOnTop(onTop) {
  menuOnTop.setAttribute('aria-checked', String(onTop));
}

function openContextMenu(x, y) {
  // Shared by all frames, so another window may have changed it since.
  api.framesOnTop().then(renderOnTop).catch(() => {});
  contextMenu.classList.add('open');
  const maxX = innerWidth - contextMenu.offsetWidth - 4;
  const maxY = innerHeight - contextMenu.offsetHeight - 4;
  contextMenu.style.left = `${Math.max(4, Math.min(x, maxX))}px`;
  contextMenu.style.top = `${Math.max(4, Math.min(y, maxY))}px`;
}

function closeContextMenu() {
  contextMenu.classList.remove('open');
}

document.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  if (!contextMenu.contains(e.target)) openContextMenu(e.clientX, e.clientY);
});

const menuActions = {
  'menu-copy': copyFrame,
  'menu-on-top': () => api.toggleFramesOnTop().then(renderOnTop).catch(console.error),
  'menu-minimize': minimizeWindow,
  'menu-minimize-all': minimizeAll,
  'menu-close': closeWindow,
  'menu-close-all': () => api.closeAllFrames().catch(console.error),
};
for (const [id, action] of Object.entries(menuActions)) {
  document.getElementById(id).addEventListener('click', () => {
    closeContextMenu();
    action();
  });
}

// --- Keys ---------------------------------------------------------------------
document.addEventListener('keydown', (e) => {
  const key = e.key.toLowerCase();
  const ctrl = e.ctrlKey || e.metaKey;
  if (key === 'escape') {
    if (contextMenu.classList.contains('open')) closeContextMenu();
    else closeWindow();
  } else if (key === 'm' && !ctrl && !e.altKey) {
    if (e.shiftKey) minimizeAll(); else minimizeWindow();
  } else if (key === 'c' && ctrl) {
    copyFrame();
  } else if (key === 'c' && !e.altKey) {
    recenter();
  } else {
    return;
  }
  e.preventDefault();
});

init();
