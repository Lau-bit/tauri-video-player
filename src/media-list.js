'use strict';

// The page's half of media_list.rs: the files Personal Media Viewer handed over, and which of them its NSFW view shows
// right now. No DOM. THE SOURCE IS personal-media-viewer/for-viewers; the copies in image-viewer-tauri and
// video-player-tauri are checked by `npm test` there.
globalThis.mediaList = (() => {
  const key = path => String(path || '').replace(/\//g, '\\').toLowerCase();

  // `live(since)` asks for a newer view. `changed()` is called when what is shown changed.
  function create({ items, view }, { live, changed, every = 500 }) {
    const entries = new Map(items.map(item => [key(item.path), item]));
    let now = view;
    let at = 0;
    // A level that is not named is hidden. A file from anywhere else is none of this list's business.
    const shownAs = path => {
      const item = entries.get(key(path));
      if (!item) return 'show';
      return now.levels[item.quick && !now.strict ? 'safe' : item.level] || 'hide';
    };
    const look = async () => {
      const news = await live(at).catch(() => null);
      if (!news) return;
      at = news[0];
      const before = JSON.stringify(now);
      if (!news[1]?.levels || JSON.stringify(news[1]) === before) return;
      now = news[1];
      changed();
    };
    const timer = every ? setInterval(look, every) : 0;
    return {
      has: path => entries.has(key(path)),
      shownAs,
      nameOf: path => entries.get(key(path))?.name || '',
      all: () => items.map(item => item.path),
      // The files to step through. `keep` stays in its place even when it is hidden: it is on screen, covered.
      files: keep => items.map(item => item.path).filter(path => key(path) === key(keep) || shownAs(path) !== 'hide'),
      look,
      stop: () => clearInterval(timer),
    };
  }

  return { create };
})();
