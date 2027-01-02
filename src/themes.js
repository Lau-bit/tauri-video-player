// STYLE: the surface greys and the highlight colours, picked apart from each
// other, and shared by every daily app.
//
// THE SOURCE OF THIS FILE IS app-styles/src/themes.js. The copies in the apps are
// written by `node sync.mjs` there; an edit made in an app is lost at the next sync.
//
// How it works: every themable colour in an app's CSS is `var(--token, #original)`.
// "Original" sets NO tokens, so the page falls back to exactly the colours it always
// had. Anything else sets the tokens on <html>. A new rule needs the same shape, or a
// name that :root points at a token: a bare hex is a colour no style reaches.
// Colours that MEAN something never take the highlight. Done, warning and failed have their
// own tokens, --status-ok/-warn/-error, matched to it in strength; the rest stay bare.
//
// The same style in every app: each app has a small Rust plugin (shared_style.rs) that
// keeps the pick in one file and tells every open window when it changes. Surface and
// highlight are linked separately, so an app can follow the greys and keep a colour of
// its own. Without the plugin (a browser preview) picks stay in localStorage.
//
// The highlight "By category" gives each app the colour of what it is FOR, so an app that
// only stands ready does not shine like the one being worked in. The defaults are
// CATEGORIES and APPS below; App Launcher's colour panel changes both while the apps run
// (categories.json beside the shared pick), without a rebuild.
//
// Loaded in <head>, blocking, so a chosen style is there before the first paint. What
// differs per app is on the <script> tag:
//   data-prefix            localStorage prefix, required
//   data-original          the app's own greys for the "Original" card:
//                          bg panel raised line text dim
//   data-original-colours  the app's own five highlight colours
//   data-gold="soft"       yellow golds only (App Launcher: the usual one was too orange there)
//   data-label-class       extra class on group labels
//   data-card-role         ARIA role of a card, when it is not a radio
(() => {
  const options = document.currentScript?.dataset || {};
  const prefix = options.prefix || 'app';
  const words = value => (value || '').trim().split(/\s+/).filter(Boolean);

  // --------------------------------------------------------------- surfaces
  // Hermes Station's Pure Onyx and its lifted steps, value for value
  // (hermes-station/public/style.css). `mute` is this file's own: a step
  // between dim and faint, for small labels. A level is a grey (`1d`) or, for a tinted
  // surface, a full colour (`1a1d24`).
  const onyx = (id, name, note, v) => {
    const [sunken, bg, panel, panel2, raised, hover, lineSoft, line, lineHover,
      thumb, thumbHover, text, soft, log, dim, mute, faint, idle] = words(v).map(c => (c.length === 2 ? `#${c}${c}${c}` : `#${c}`));
    return {
      id, name, note,
      swatch: { bg, panel, raised, line, text, dim },
      tokens: {
        's-sunken': sunken, 's-bg': bg, 's-panel': panel, 's-panel2': panel2,
        's-raised': raised, 's-hover': hover, 's-float': `${panel}b8`,
        's-line-soft': lineSoft, 's-line': line, 's-line-hover': lineHover,
        's-thumb': thumb, 's-thumb-hover': thumbHover,
        's-text': text, 's-soft': soft, 's-log': log, 's-dim': dim,
        's-mute': mute, 's-faint': faint, 's-idle': idle,
      },
    };
  };

  const own = words(options.original);
  const [bg0 = '#1e1e1e', panel0 = '#252526', raised0 = '#34373c', line0 = '#3a3a3a', text0 = '#d4d4d4', dim0 = '#8f979e'] = own;
  const SURFACES = [
    {
      id: 'original', name: 'Original', note: 'The colours this app has always had', tokens: {},
      swatch: { bg: bg0, panel: panel0, raised: raised0, line: line0, text: text0, dim: dim0 },
    },
    onyx('pure-onyx', 'Pure Onyx', 'No tint, a near-black page',
      '02 05 0c 11 16 20 19 25 35 28 3b ec d6 be 9f 80 68 5d'),
    onyx('onyx-1', 'Onyx +1', 'Pure Onyx, every surface 6 levels lighter',
      '08 0b 12 17 1c 26 1f 2b 3b 2e 41 ec d6 bf a1 83 6c 61'),
    onyx('onyx-2', 'Onyx +2', 'Pure Onyx, every surface 12 levels lighter',
      '0e 11 18 1d 22 2c 25 31 41 34 47 ec d6 c0 a4 87 70 64'),
    onyx('onyx-3', 'Onyx +3', 'Pure Onyx, every surface 18 levels lighter',
      '14 17 1e 23 28 32 2b 37 47 3a 4d ec d6 c2 a6 8a 74 68'),
  ];

  // ------------------------------------------------------------- highlights
  // Five jobs, five colours: `view` (the main accent: open tab, primary button, caret),
  // `dest` (the second accent: switches, filters, destinations), `draft`, `loop` and
  // `lens`. A scheme names the five; the rest is mixed from them. `lens-ink` is the
  // text colour on any solid accent.
  const channels = hex => [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16));
  const mix = (a, b, share) => {
    const [x, y] = [channels(a), channels(b)];
    return `#${x.map((n, i) => Math.round(n * share + y[i] * (1 - share)).toString(16).padStart(2, '0')).join('')}`;
  };
  const alpha = (hex, a) => `rgba(${channels(hex).join(', ')}, ${a})`;

  // --------------------------------------------------------- matched status
  // Done, warning and failed, as strong as the highlight they stand beside. The hue
  // carries the meaning, so it only moves inside its band: a little towards the highlight
  // when that is far off, away from it when it is close. OKLCH, because equal steps there
  // look equal. A page asks for them as var(--status-ok, #original).
  const STATUS = {
    ok: { light: 0.77, chroma: 0.17, hue: 146, band: [130, 151], step: 0.01 },
    warn: { light: 0.83, chroma: 0.16, hue: 86, band: [80, 98], step: 0.01 },
    error: { light: 0.66, chroma: 0.2, hue: 24, band: [17, 28], step: -0.01 },
  };
  const APART = 0.15;       // OKLab distance from the highlight…
  const APART_DEUT = 0.08;  // …and as red-green colour blind eyes see the two
  const PALE = 0.13;        // chroma: below this it is a pastel
  const DARK = 0.2;         // luminance: 4:1 on an Onyx +2 panel
  const times = (rows, v) => rows.map(row => row.reduce((sum, n, i) => sum + n * v[i], 0));
  const toLinear = hex => channels(hex).map(n => n / 255)
    .map(n => (n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4));
  const luminance = hex => toLinear(hex).reduce((sum, n, i) => sum + n * [0.2126, 0.7152, 0.0722][i], 0);
  const toLab = rgb => times([
    [0.2104542553, 0.793617785, -0.0040720468],
    [1.9779984951, -2.428592205, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.808675766],
  ], times([
    [0.4122214708, 0.5363325363, 0.0514459929],
    [0.2119034982, 0.6806995451, 0.1073969566],
    [0.0883024619, 0.2817188376, 0.6299787005],
  ], rgb).map(n => Math.cbrt(Math.max(0, n))));
  // Deuteranopia, Machado 2009.
  const deuteranope = rgb => times([
    [0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.01182, 0.04294, 0.968881],
  ], rgb).map(n => Math.min(1, Math.max(0, n)));
  const distance = (a, b, eyes = rgb => rgb) => {
    const [x, y] = [a, b].map(hex => toLab(eyes(toLinear(hex))));
    return Math.hypot(...x.map((n, i) => n - y[i]));
  };
  function fromLch(light, chroma, hue) {
    const turn = hue * Math.PI / 180;
    const [a, b] = [chroma * Math.cos(turn), chroma * Math.sin(turn)];
    const rgb = times([
      [4.0767416621, -3.3077115913, 0.2309699292],
      [-1.2684380046, 2.6097574011, -0.3413193965],
      [-0.0041960863, -0.7034186147, 1.707614701],
    ], times([
      [1, 0.3963377774, 0.2158037573], [1, -0.1055613458, -0.0638541728], [1, -0.0894841775, -1.291485548],
    ], [light, a, b]).map(n => n ** 3));
    // More than a screen can show: the same hue, a little less of it.
    if (rgb.some(n => n < -0.0005 || n > 1.0005)) return fromLch(light, chroma - 0.002, hue);
    return `#${rgb.map(n => Math.min(1, Math.max(0, n)))
      .map(n => (n <= 0.0031308 ? 12.92 * n : 1.055 * n ** (1 / 2.4) - 0.055))
      .map(n => Math.round(n * 255).toString(16).padStart(2, '0')).join('')}`;
  }
  function matched(highlight, { light, chroma, hue, band, step }) {
    const [, a, b] = toLab(toLinear(highlight));
    const strength = Math.hypot(a, b);
    // How far round the circle the highlight is, -180…180. A grey is nowhere on it.
    const gap = strength < 0.02 ? 180 : (Math.atan2(b, a) * 180 / Math.PI - hue + 540) % 360 - 180;
    const size = Math.abs(gap);
    const shift = size < 50 ? -18 : size >= 100 && size < 150 ? 6 : 0;
    const h = Math.min(band[1], Math.max(band[0], hue + shift * Math.sign(gap || 1)));
    const c = Math.max(chroma, Math.min(0.2, strength));
    // Lighter or darker until the two are told apart, but never so far that the colour goes
    // pale or sinks into the panel. Beside a yellow highlight only the other way helps.
    const walk = by => {
      let best = null;
      for (let i = 0; i < 16; i++) {
        const hex = fromLch(light + i * by, c, h);
        const [, x, y] = toLab(toLinear(hex));
        if (best && (Math.hypot(x, y) < PALE || luminance(hex) < DARK)) break;
        const apart = Math.min(distance(hex, highlight) / APART, distance(hex, highlight, deuteranope) / APART_DEUT);
        if (!best || apart > best.apart) best = { hex, apart };
        if (apart >= 1) break;
      }
      return best;
    };
    const first = walk(step);
    if (first.apart >= 1) return first.hex;
    const second = walk(-step);
    return second.apart > first.apart ? second.hex : first.hex;
  }

  // `clear` keeps the mixed shades saturated too: a clear colour whose lighter half has
  // gone chalky reads as a pastel.
  const scheme = (id, name, note, c, clear = false) => {
    const dim = hex => mix(hex, '#121212', 0.42);
    const bright = hex => mix(hex, '#ffffff', clear ? 0.72 : 0.55);
    const quiet = hex => mix(hex, '#8c8c8c', clear ? 0.85 : 0.6);
    const family = (key, hex) => ({
      [`${key}-bright`]: bright(hex),
      [`${key}-well`]: alpha(hex, 0.06),
      [`${key}-quiet`]: quiet(hex),
      [`${key}-quiet-dim`]: mix(hex, '#1c1c1c', 0.28),
      [`${key}-quiet-bright`]: mix(hex, '#ffffff', 0.72),
      [`${key}-quiet-line`]: mix(hex, '#1c1c1c', 0.5),
    });
    // The three oldest accents keep their names from the original palette.
    const accent = (key, hex) => ({
      [`accent-${key}`]: hex, [`accent-${key}-soft`]: alpha(hex, 0.16), [`accent-${key}-dim`]: dim(hex),
    });
    return {
      id, name, note,
      swatch: [c.view, c.dest, c.draft, c.loop, c.lens],
      tokens: {
        ...accent('cyan', c.view), ...accent('amber', c.dest), ...accent('green', c.draft),
        ...family('view', c.view), ...family('dest', c.dest), ...family('draft', c.draft),
        'view-line': c.view,
        'draft-quiet-fill': alpha(c.draft, 0.14),
        'loop': c.loop, 'loop-text': mix(c.loop, '#ffffff', 0.78), 'loop-dim': dim(c.loop),
        'loop-wash': c.loop, 'loop-well': alpha(c.loop, 0.06),
        'lens': c.lens, 'lens-text': mix(c.lens, '#ffffff', 0.78), 'lens-dim': dim(c.lens),
        'lens-fill': alpha(c.lens, 0.13), 'lens-bright': bright(c.lens), 'lens-ink': '#101010',
        'select': mix(c.view, '#161616', 0.32),
        ...Object.fromEntries(Object.entries(STATUS).map(([key, base]) => [`status-${key}`, matched(c.view, base)])),
      },
    };
  };

  const ownColours = words(options.originalColours);
  const HIGHLIGHTS = [
    {
      id: 'original', name: 'Original colours', note: 'The colours this app has always had', tokens: {},
      swatch: ownColours.length ? ownColours : ['#34c3d4', '#d79a4e', '#6fbf73', '#8f74d1', '#4fb3a0'],
    },
    options.gold === 'soft'
      ? scheme('gold', 'Gold', 'Soft yellow gold, no bronze',
        { view: '#e6ca5c', dest: '#c9b468', draft: '#d8cc98', loop: '#a89a5c', lens: '#e8dfb8' })
      : scheme('gold', 'Gold', "Hermes Station's gold, bronze and dim gold",
        { view: '#ffbf00', dest: '#cd7f32', draft: '#d9bd72', loop: '#b8860b', lens: '#e6cf9a' }),
    scheme('silver', 'Silver', 'No colour at all: brightness does the work',
      { view: '#dedede', dest: '#a6a6a6', draft: '#c4c4c4', loop: '#b2b2b2', lens: '#cfcfcf' }),
    scheme('ice', 'Ice', 'Pale blues',
      { view: '#8ec9f0', dest: '#9fb0d8', draft: '#8fd3cf', loop: '#a9a6e6', lens: '#7fb8d8' }),
    scheme('jade', 'Jade', 'Greens, with olive for destinations',
      { view: '#4fd0a0', dest: '#c3c76a', draft: '#8fcf7a', loop: '#7fb9c9', lens: '#5fc0b4' }),
    scheme('ember', 'Ember', 'Warm orange and sand',
      { view: '#ff8a5c', dest: '#e0b060', draft: '#d9a08a', loop: '#e07a8a', lens: '#d8946a' }),
    scheme('violet', 'Violet', 'Violet with rose for destinations',
      { view: '#b49cff', dest: '#e09ac6', draft: '#9db4f5', loop: '#c58cf0', lens: '#8fa6e8' }),
  ];

  // The launcher's own additions; tasks-tauri and devlog-tauri do not have these.
  // Neutrals are greys with at most a trace of a hue, for a window that should not look
  // coloured at all. Silver belongs with them in the picker.
  const NEUTRALS = [
    scheme('pearl', 'Pearl', 'Near-white, the brightest of the greys',
      { view: '#f4f4f4', dest: '#d0d0d0', draft: '#c8c8c8', loop: '#bcbcbc', lens: '#e6e6e6' }),
    scheme('graphite', 'Graphite', 'Mid greys, the quietest of all',
      { view: '#b2b2b2', dest: '#909090', draft: '#a0a0a0', loop: '#949494', lens: '#a8a8a8' }),
    scheme('bone', 'Bone', 'Warm off-white',
      { view: '#dcd8ce', dest: '#aeaaa0', draft: '#c2beb4', loop: '#a4a198', lens: '#cecac0' }),
    scheme('sand', 'Sand', 'Grey-beige, a step warmer than Bone',
      { view: '#d6cdb0', dest: '#aca488', draft: '#c0b89c', loop: '#a09a84', lens: '#cac2a8' }),
    scheme('sage', 'Sage', 'Grey with a trace of green',
      { view: '#c0ccbe', dest: '#96a294', draft: '#acb8aa', loop: '#98a49c', lens: '#b8c2b2' }),
    scheme('slate', 'Slate', 'Grey with a trace of blue',
      { view: '#c0cad6', dest: '#949eaa', draft: '#aab4c0', loop: '#9a9eae', lens: '#b4bec8' }),
    scheme('mauve', 'Mauve', 'Grey with a trace of violet',
      { view: '#ccc4d2', dest: '#a29aa8', draft: '#b8b0be', loop: '#a29cb0', lens: '#c2bac4' }),
    scheme('dusk', 'Dusk', 'Plain greys, with one muted blue for launching',
      { view: '#9dbbd8', dest: '#a6a6a6', draft: '#b8b8b8', loop: '#9c9c9c', lens: '#c4c4c4' }),
  ];

  const EXTRAS = [
    scheme('rose', 'Rose', 'Pinks, with peach for switches and filters',
      { view: '#ff9dbb', dest: '#f0b49a', draft: '#e0a8c8', loop: '#c8a0e0', lens: '#f0c4c0' }),
    scheme('aqua', 'Aqua', 'Bright cyan and sea green',
      { view: '#4fd8e8', dest: '#78b8f0', draft: '#7fe0c0', loop: '#9aaef0', lens: '#a4dce4' }),
    scheme('lime', 'Lime', 'Yellow-green and brass',
      { view: '#c0e050', dest: '#e0c850', draft: '#90d070', loop: '#a8c8a0', lens: '#d8d890' }),
  ];

  // Two-tone: launching in one colour, switches and filters in a contrasting one. The
  // schemes above keep every job in one family; these set the two busiest jobs apart.
  const PAIRS = [
    scheme('gold-ice', 'Gold + Ice', 'Launch in gold, switches and filters in ice blue',
      { view: '#e6ca5c', dest: '#8ec9f0', draft: '#d8cc98', loop: '#9fb0d8', lens: '#e8dfb8' }),
    scheme('silver-gold', 'Silver + Gold', 'Launch in silver, switches and filters in gold',
      { view: '#dedede', dest: '#dcc25a', draft: '#c4c4c4', loop: '#a89a5c', lens: '#e8dfb8' }),
    scheme('ember-teal', 'Ember + Teal', 'Launch in orange, switches and filters in teal',
      { view: '#ff8a5c', dest: '#5fc8c0', draft: '#d9a08a', loop: '#8fb8d0', lens: '#e0b060' }),
    scheme('jade-rose', 'Jade + Rose', 'Launch in green, switches and filters in rose',
      { view: '#4fd0a0', dest: '#f09ab4', draft: '#8fcf7a', loop: '#d8a0d0', lens: '#c3c76a' }),
    scheme('violet-lime', 'Violet + Lime', 'Launch in violet, switches and filters in lime',
      { view: '#b49cff', dest: '#b8d860', draft: '#9db4f5', loop: '#c58cf0', lens: '#d8d890' }),
    scheme('blue-amber', 'Blue + Amber', 'Launch in blue, switches and filters in amber',
      { view: '#7ab0ff', dest: '#f0b050', draft: '#7fc8e8', loop: '#a8a8f4', lens: '#e8c880' }),
  ];

  // Clear, saturated colours, one hue neighbourhood each, so a category reads as ONE
  // colour. These are what the categories use.
  const clear = (id, name, note, c) => scheme(`clear-${id}`, name, note, c, true);
  const CLEAR = [
    clear('blue', 'Blue', 'Clear blue, the calmest of these: under half the brightness of gold',
      { view: '#3d94ff', dest: '#45aef5', draft: '#62a6e8', loop: '#8590ff', lens: '#6fc3ff' }),
    clear('cyan', 'Bright cyan', 'Clear cyan',
      { view: '#12d6f0', dest: '#35b8ff', draft: '#45dcc0', loop: '#6aaeff', lens: '#7fe4f2' }),
    clear('teal', 'Teal', "Weather's own blue-green",
      { view: '#20c7b5', dest: '#3fd0d8', draft: '#45cf95', loop: '#4fb8cc', lens: '#64dccb' }),
    clear('green', 'Green', 'Clear green; close to the green that means "running"',
      { view: '#35d07a', dest: '#93cc45', draft: '#2ecba0', loop: '#5fc4b0', lens: '#8fe0a0' }),
    clear('orange', 'Orange', 'Clear orange with amber beside it',
      { view: '#ff8a1f', dest: '#ffae2b', draft: '#f0a868', loop: '#ff7a55', lens: '#ffc25c' }),
    clear('pink', 'Pink', 'Hot pink',
      { view: '#ff5aa8', dest: '#ff7f8f', draft: '#f08cc8', loop: '#d67af5', lens: '#ffa0c0' }),
    clear('purple', 'Purple', 'Clear purple',
      { view: '#b277ff', dest: '#9a92ff', draft: '#c48df0', loop: '#e070e8', lens: '#aea2ff' }),
  ];

  // ------------------------------------------------------------- categories
  // What an app is for. `colour` is the highlight its apps get until someone picks another.
  const CATEGORIES = [
    { id: 'infra', name: 'Infrastructure', note: 'Stands ready until it is needed', colour: 'clear-blue' },
    { id: 'ambient', name: 'Ambient', note: 'Glanced at, open for hours', colour: 'clear-teal' },
    { id: 'work', name: 'Work', note: 'What is being worked in right now', colour: 'clear-orange' },
    { id: 'media', name: 'Media', note: 'Pictures and video', colour: 'clear-purple' },
  ];

  // Every app that has the styles, by its data-prefix (the tkinter ones by the name they
  // give shared_style.Style). A new app goes here, and gets its category's colour.
  const APPS = {
    launcher: { name: 'App Launcher', category: 'infra' },
    cockpit: { name: 'Localhost Cockpit', category: 'infra' },
    clipboard: { name: 'Clipboard Manager', category: 'infra' },
    windowcontrol: { name: 'Window Control', category: 'infra' },
    hermescontrol: { name: 'Hermes Control', category: 'infra' },
    'screenshot-tool': { name: 'Screenshot Tool', category: 'infra' },
    processexplorer: { name: 'Process Explorer', category: 'infra' },
    'screen-recorder-multi': { name: 'Screen Recorder', category: 'infra' },
    weather: { name: 'Weather', category: 'ambient' },
    clock: { name: 'Clock', category: 'ambient' },
    glance: { name: 'Hardware Monitor', category: 'ambient' },
    motivation: { name: 'Motivation Daemons', category: 'ambient' },
    tasks: { name: 'Tasks', category: 'work' },
    logs: { name: 'Logs', category: 'work' },
    notepad: { name: 'Minimalist Notepad', category: 'work' },
    annotator: { name: 'Screenshot Annotator', category: 'work' },
    apimaxxer: { name: 'Apimaxxer', category: 'work' },
    imageviewer: { name: 'Image Viewer', category: 'media' },
    superviewer: { name: 'Super Image Viewer', category: 'media' },
    grokimagine: { name: 'Grok Imagine', category: 'media' },
    videoplayer: { name: 'Video Player', category: 'media' },
    mediaviewer: { name: 'Personal Media Viewer', category: 'media' },
  };

  // Sets no tokens of its own: apply() looks up the colour this app's category has now.
  const BY_CATEGORY = {
    id: 'category', name: 'By category', note: 'Each app in the colour of what it is for', tokens: {}, swatch: [],
  };

  // --------------------------------------------------------- choose and keep
  const KINDS = {
    surface: { list: SURFACES, key: `${prefix}:styleSurface`, ownKey: `${prefix}:styleSurfaceOwn` },
    highlight: {
      list: [...HIGHLIGHTS, BY_CATEGORY, ...CLEAR, ...NEUTRALS, ...EXTRAS, ...PAIRS],
      key: `${prefix}:styleHighlight`, ownKey: `${prefix}:styleHighlightOwn`,
    },
  };
  const chosen = { surface: 'original', highlight: 'original' };
  const linked = { surface: true, highlight: true };
  const tokensOn = { surface: {}, highlight: {} };
  const shown = { surface: 'original', highlight: 'original' };
  let everywhere = window.__SHARED_STYLE__ || null;

  const stored = key => { try { return localStorage.getItem(key); } catch { return null; } };
  const keep = (key, value) => { try { localStorage.setItem(key, value); } catch { /* kept for this session */ } };

  // A pick is kept together with whether this app follows the others; see the first run below.
  const remember = kind => {
    keep(KINDS[kind].key, chosen[kind]);
    keep(KINDS[kind].ownKey, linked[kind] ? '0' : '1');
  };

  function find(kind, id) {
    const { list } = KINDS[kind];
    return list.find(entry => entry.id === id) || list[0];
  }

  const categoryOf = (app = prefix) => {
    const moved = everywhere?.categories?.apps?.[app];
    return CATEGORIES.some(c => c.id === moved) ? moved : APPS[app]?.category || CATEGORIES[0].id;
  };
  const colourOf = category => {
    const id = everywhere?.categories?.colours?.[category];
    return id !== BY_CATEGORY.id && KINDS.highlight.list.some(h => h.id === id)
      ? id : CATEGORIES.find(c => c.id === category).colour;
  };
  // The style whose tokens are used: "By category" is an answer that depends on the app.
  const resolve = (kind, entry) => (entry === BY_CATEGORY ? find(kind, colourOf(categoryOf())) : entry);

  function announce(name) {
    if (window.dispatchEvent && window.CustomEvent) {
      window.dispatchEvent(new CustomEvent(name, { detail: { ...chosen } }));
    }
  }

  function apply(kind, id) {
    const next = find(kind, id);
    const look = resolve(kind, next);
    const root = document.documentElement;
    for (const token of Object.keys(tokensOn[kind])) root.style.removeProperty(`--${token}`);
    for (const [token, value] of Object.entries(look.tokens)) root.style.setProperty(`--${token}`, value);
    tokensOn[kind] = look.tokens;
    const changed = chosen[kind] !== next.id || shown[kind] !== look.id;
    chosen[kind] = next.id;
    shown[kind] = look.id;
    document.querySelectorAll?.(`.style-card[data-kind="${kind}"]`).forEach(card => {
      const on = card.dataset.style === next.id;
      card.classList.toggle('on', on);
      card.setAttribute('aria-checked', String(on));
    });
    // For what CSS cannot reach: a canvas has to be redrawn in the new colours.
    if (changed) announce('stylechange');
  }

  // Categories come in parts (one colour, one moved app), so they are laid over what is known.
  function know(next) {
    const { categories, ...picks } = next;
    everywhere = { ...everywhere, ...picks };
    if (!categories) return;
    const now = everywhere.categories || {};
    everywhere.categories = {
      ...now, ...categories,
      colours: { ...now.colours, ...categories.colours },
      apps: { ...now.apps, ...categories.apps },
    };
  }

  function publish(pick) {
    const invoke = window.__TAURI__?.core?.invoke;
    know(pick);
    announce('sharedstyle');
    if (!invoke) return;
    Promise.resolve(invoke('shared_style_pick', pick))
      .catch(error => console.warn('style not shared with the other apps:', error));
  }

  function pick(kind, id) {
    apply(kind, id);
    remember(kind);
    if (linked[kind]) publish({ [kind]: chosen[kind] });
  }

  // "Every app, also those with a colour of their own" is a moment in time (`together`).
  // It ends every own highlight chosen before it; one chosen later stands.
  const togetherKey = `${prefix}:styleTogether`;
  const together = () => Number(everywhere?.categories?.together) || 0;
  const calledTogether = () => together() > (Number(stored(togetherKey)) || 0);

  function setLinked(kind, on) {
    if (!on) keep(togetherKey, String(together()));
    linked[kind] = on;
    if (on && everywhere?.[kind]) apply(kind, everywhere[kind]);
    remember(kind);
    showLinks();
  }

  // This app's own pick, handed to every app; from here on it follows them.
  function useEverywhere(kind, id = chosen[kind]) {
    apply(kind, id);
    linked[kind] = true;
    remember(kind);
    publish({ [kind]: chosen[kind] });
    showLinks();
  }

  // The plugin calls this in every window when any app changes the shared style.
  function shared(next) {
    if (!next) return;
    know(next);
    const joins = !linked.highlight && calledTogether();
    if (joins) linked.highlight = true;
    for (const kind of Object.keys(KINDS)) {
      const id = linked[kind] && everywhere[kind] ? everywhere[kind] : chosen[kind];
      if (id === chosen[kind] && resolve(kind, find(kind, id)).id === shown[kind]) continue;
      apply(kind, id);
      if (linked[kind]) remember(kind);
    }
    if (joins) { remember('highlight'); announce('stylechange'); }
    showLinks();
    showCategories();
    announce('sharedstyle');
  }

  // For a panel that sets all apps at once: { surface, highlight, categories }. Unlike
  // pick(), it speaks for the others even when this app keeps a colour of its own.
  function everyone(next) {
    publish(next);
    shared(next);
  }

  for (const [kind, { key, ownKey }] of Object.entries(KINDS)) {
    const before = stored(key);
    const common = everywhere?.[kind];
    // First run with sharing: a style picked in this app before, unlike the shared one,
    // was picked on purpose. It stays, as this app's own.
    linked[kind] = stored(ownKey) === null
      ? !(common && before && before !== 'original' && before !== common)
      : stored(ownKey) !== '1';
    if (kind === 'highlight' && !linked[kind] && calledTogether()) linked[kind] = true;
    apply(kind, (linked[kind] && common) || before);
    if (common) remember(kind);
  }

  // Every window of an app shares one localStorage, so a pick reaches an open pop-out here.
  window.addEventListener('storage', event => {
    for (const [kind, { key, ownKey }] of Object.entries(KINDS)) {
      if (event.key === key) apply(kind, event.newValue);
      if (event.key === ownKey) { linked[kind] = event.newValue !== '1'; showLinks(); }
    }
  });

  // -------------------------------------------------------------- the picker
  const element = (tag, className, text) => {
    const node = document.createElement(tag);
    node.className = className;
    if (text) node.textContent = text;
    return node;
  };

  function card(kind, entry) {
    const button = element('button', `style-card style-${kind}`);
    button.type = 'button';
    button.dataset.kind = kind;
    button.dataset.style = entry.id;
    button.title = entry.note;
    button.setAttribute('role', options.cardRole || 'radio');
    const on = chosen[kind] === entry.id;
    button.classList.toggle('on', on);
    button.setAttribute('aria-checked', String(on));

    const view = element('span', 'style-view');
    if (kind === 'surface') {
      // A window in miniature, in that style's own greys.
      const { bg, panel, raised, line, text, dim } = entry.swatch;
      view.style.background = bg;
      view.style.borderColor = line;
      const bar = element('span', 'style-bar');
      bar.style.background = panel;
      bar.style.borderColor = line;
      const tab = element('i', '');
      tab.style.background = raised;
      bar.append(tab);
      const long = element('i', 'style-line');
      long.style.background = text;
      const short = element('i', 'style-line short');
      short.style.background = dim;
      view.append(bar, long, short);
    } else {
      for (const colour of entry.swatch) {
        const dot = element('i', 'style-dot');
        dot.style.background = colour;
        view.append(dot);
      }
    }
    button.append(view, element('span', 'style-name', entry.name));
    if (entry === BY_CATEGORY) fillCategoryCard(button);
    // The menu stays open: a style is judged by looking at it, then at the next.
    button.addEventListener('click', () => pick(kind, entry.id));
    return button;
  }

  // Shows the colours the categories have now, and which one this app is in.
  function fillCategoryCard(button) {
    button.querySelector('.style-view').replaceChildren(...CATEGORIES.map(category => {
      const dot = element('i', 'style-dot');
      dot.style.background = find('highlight', colourOf(category.id)).swatch[0];
      return dot;
    }));
    const { name } = CATEGORIES.find(c => c.id === categoryOf());
    button.querySelector('.style-name').textContent = `${BY_CATEGORY.name} (this app: ${name})`;
  }

  function showCategories() {
    document.querySelectorAll?.('.style-card[data-style="category"]').forEach(fillCategoryCard);
  }

  // "Same in all apps", and once that is off, a way to hand this app's pick to the rest.
  function linkRow(kind) {
    const row = element('div', 'style-link');
    row.dataset.kind = kind;
    const label = element('label', 'style-link-label');
    const box = element('input', 'style-link-box');
    box.type = 'checkbox';
    box.addEventListener('change', () => setLinked(kind, box.checked));
    label.append(box, element('span', '', 'Same in all apps'));
    const push = element('button', 'style-link-push', 'Use this one in all apps');
    push.type = 'button';
    push.addEventListener('click', () => useEverywhere(kind));
    row.append(label, push);
    return row;
  }

  function showLinks() {
    document.querySelectorAll?.('.style-link').forEach(row => {
      const on = linked[row.dataset.kind];
      row.querySelector('.style-link-box').checked = on;
      row.querySelector('.style-link-push').hidden = on;
    });
  }

  // Fills #style-picker by itself; a page that makes its settings later calls mount(host).
  function mount(host) {
    if (!host || host.childElementCount) return;
    const heading = label => element('div', `style-label ${options.labelClass || ''}`.trim(), label);
    const grid = (label, kind, entries, className = kind) => {
      const box = element('div', `style-grid style-grid-${className}`);
      box.setAttribute('role', options.cardRole ? 'group' : 'radiogroup');
      box.setAttribute('aria-label', label);
      box.append(...entries.map(entry => card(kind, entry)));
      host.append(heading(label), box);
    };
    grid('Style', 'surface', SURFACES);
    host.append(linkRow('surface'));
    grid('Highlights · by what the app is for', 'highlight', [BY_CATEGORY]);
    host.append(linkRow('highlight'));
    grid('Highlights · clear colours', 'highlight', CLEAR);
    grid('Highlights · keep the old', 'highlight', HIGHLIGHTS.slice(0, 1));
    const isSilver = entry => entry.id === 'silver';
    grid('Highlights · neutral', 'highlight', [...HIGHLIGHTS.filter(isSilver), ...NEUTRALS]);
    grid('Highlights · one colour family', 'highlight',
      [...HIGHLIGHTS.slice(1).filter(entry => !isSilver(entry)), ...EXTRAS]);
    grid('Highlights · two-tone', 'highlight', PAIRS, 'pairs');
    showLinks();
  }

  // For canvas code: the token's value under the chosen style, or the original colour.
  const colour = (token, original) =>
    tokensOn.surface[token] || tokensOn.highlight[token] || original;

  window.appStyle = {
    SURFACES, HIGHLIGHTS, CLEAR, NEUTRALS, EXTRAS, PAIRS, BY_CATEGORY, CATEGORIES, APPS, chosen, shown, linked,
    apply, pick, setLinked, useEverywhere, shared, everyone, colour, categoryOf, colourOf, find, mount,
    // What all apps share right now, or null when nothing has told this page.
    everywhere: () => everywhere,
  };
  const start = () => mount(document.getElementById('style-picker'));
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();
