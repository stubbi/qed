/* QED core: templating, formatting, static data, router, live regions. Classic script; everything hangs off window.Q.
 *
 * Rendering model (read this before touching a view):
 *   - A view is a pure function Q.views.<name>(arg) -> html`...`. It runs on navigation only.
 *   - Whatever can change while the view is open (store snapshots, capabilities, files that arrive later) lives in a
 *     LIVE REGION: var part = Q.region('<view>', '<element id>', ['topic', ...], function (arg) { return html`...`; });
 *     The view places `<div id="<element id>">${part(arg)}</div>`. When one of the topics is emitted (Q.emit('topic')),
 *     core calls the function again and replaces the element's content only if the HTML string changed. Focus inside a
 *     replaced region is put back on the same control.
 *   - Regions never contain a field the reader types into. Forms stay outside, so typed text, caret, scroll position,
 *     opened <details> and streamed text are never touched by a store event.
 *   - Handlers are delegated: data-act (click), data-submit (form), data-in (input), data-ch (change). Nothing is bound
 *     per render, so nothing can be bound twice.
 *   - Q.after.<name>(arg, fresh) only starts loads. Loads write into caches and emit a topic; regions read the caches.
 * Topics: index, progress, levels, detail, tree, attshard, attfile, caps, reachable, and one per store collection:
 * attestations, requests, flags, submissions, verdicts, claims, stars, waitlist. Views may add their own (ask, check).
 * Q.on('route', fn) runs fn on every navigation, before the new view is built (not on a repaint or a redraw).
 */
(function () {
  'use strict';
  var BOOT = window.QED_BOOT || {};
  var M = Object.assign({ counts: {}, people: [], agents: [], models: [], model_vendor: [], sources: [], fields: [], outcomes: [], pins: {}, source: {}, columns: [], root_columns: [], shards: { detail: 256, tree: 64 }, policy: '' }, BOOT.meta || {});
  var Q = window.Q = {
    meta: M, policy: BOOT.policy || null, manifest: BOOT.manifest || null, example: BOOT.example || null,
    E: null, R: null, byKey: new Map(), byPid: new Map(), rootByKey: new Map(), personByHandle: new Map(), hay: null,
    loaded: false, loadError: null, index: { state: 'idle', got: 0, total: 0 },
    cap: { db: null, user: null, sample: null, downloads: null, uid: null, canWrite: null, isOwner: false, settled: false },
    C: { KEY: 0, PID: 1, TITLE: 2, OUT: 3, POL: 4, PER: 5, AG: 6, MOD: 7, PTS: 8, TS: 9, PR: 10, ROOT: 11, BYTES: 12, LINES: 13, GOLF: 14, DECLS: 15, FLAGS: 16, DEPTH: 17, SKEY: 18 },
    RC: { ID: 0, TITLE: 1, SRC: 2, FIELDS: 3, URL: 4, KIND: 5, DIFF: 6, PRIZE: 7, N: 8, DIRECT: 9, REDS: 10, CLOSED: 11, REVIEW: 12, KEY: 13, DPOL: 14 },
    views: {}, after: {}, act: {}, onInput: {}, onChange: {}, titles: {},
    state: { registry: null, problems: { q: '', src: '', status: 'all', sort: 'n', page: 0 }, people: { tab: 'people' }, treeOpen: {}, ask: null }
  };
  Q.regDefaults = function () { return { q: '', out: {}, assur: 'all', pol: 'all', src: '', agent: '', model: '', person: -1, sort: 'new', page: 0 }; };
  Q.state.registry = Q.regDefaults();
  var C = Q.C, RC = Q.RC;
  var own = function (o, k) { return Object.prototype.hasOwnProperty.call(o, k); };
  Q.own = own;

  /* ---------- escaping and templating ----------
     Trusted HTML is an instance of a class that only this file can construct. Data (JSON from files or from the
     store) can never be one, whatever its shape, so `{__raw: "<img ...>"}` in a document is shown as text. */
  var ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  function esc(v) { return String(v == null ? '' : v).replace(/[&<>"']/g, function (c) { return ESC[c]; }); }
  function Raw(s) { this.__raw = s; }
  function raw(s) { return new Raw(String(s)); }
  function one(v) { return v instanceof Raw ? v.__raw : (v === false || v == null ? '' : esc(v)); }
  function html(strings) {
    var out = '';
    for (var i = 0; i < strings.length; i++) {
      out += strings[i];
      if (i + 1 < arguments.length) { var v = arguments[i + 1]; out += Array.isArray(v) ? v.map(one).join('') : one(v); }
    }
    return new Raw(out);
  }
  function safeUrl(u) { return typeof u === 'string' && /^https:\/\/[^\s"'<>`\\]+$/.test(u) ? u : ''; }
  function ext(u, label) { u = safeUrl(u); return u ? html`<a href="${u}" target="_blank" rel="noopener">${label}</a>` : html`${label}`; }
  Q.esc = esc; Q.raw = raw; Q.html = html; Q.safeUrl = safeUrl; Q.ext = ext;
  Q.isRaw = function (v) { return v instanceof Raw; };

  /* ---------- formatting ---------- */
  var nf = new Intl.NumberFormat('en-US');
  Q.n = function (x) { return nf.format(typeof x === 'number' && isFinite(x) ? x : 0); };
  Q.bytes = function (b) { b = +b || 0; return b < 1000 ? b + ' B' : b < 1e6 ? (b / 1000).toFixed(b < 1e4 ? 1 : 0) + ' kB' : (b / 1e6).toFixed(1) + ' MB'; };
  Q.date = function (ts) { if (!ts) return '\u2014'; var d = new Date(ts * 1000); return isNaN(d) ? '\u2014' : d.toISOString().slice(0, 16).replace('T', ' ') + ' UTC'; };
  Q.day = function (ts) { if (!ts) return '\u2014'; var d = new Date(ts * 1000); return isNaN(d) ? '\u2014' : d.toISOString().slice(5, 16).replace('T', ' '); };
  Q.iso = function (s) { return s ? String(s).slice(0, 16).replace('T', ' ') + ' UTC' : '\u2014'; };
  Q.plural = function (n, one_, many) { return n === 1 ? one_ : many; };
  Q.median = function (a) { var n = a.length; return n ? (a[n >> 1] + a[(n - 1) >> 1]) / 2 : 0; };
  Q.fold = function (s) { return String(s).normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase(); };
  Q.terms = function (q) { return Q.fold(String(q).replace(/@/g, ' ')).split(/\s+/).filter(Boolean); };
  Q.OUTLABEL = { open: 'Open problem solved', known: 'Known result formalized', warmup: 'Warm-up', step: 'Reduction step', pending: 'Solved, statement in review', misstated: 'Statement flagged', unlisted: 'Not in the public feed' };
  Q.OUTSHORT = { open: 'Open, solved', known: 'Known result', warmup: 'Warm-up', step: 'Step', pending: 'In review', misstated: 'Flagged', unlisted: 'Unlisted' };
  Q.outcomeName = function (i) { var o = typeof i === 'number' ? M.outcomes[i] : i; return own(Q.OUTSHORT, o) ? o : 'unlisted'; };
  Q.pill = function (outcome, pol) { var o = Q.outcomeName(outcome); return html`<span class="pill ${o}">${Q.OUTSHORT[o]}${pol ? ' \u00b7 disproof' : ''}</span>`; };
  Q.person = function (i) { return i >= 0 ? (M.people[i] || '') : ''; };

  /* ---------- event bus ---------- */
  var listeners = {};
  Q.on = function (ev, fn) { (listeners[ev] = listeners[ev] || []).push(fn); };
  Q.emit = function (ev, arg) { (listeners[ev] || []).forEach(function (fn) { try { fn(arg); } catch (e) { console.error(e); } }); markDirty(ev); };

  /* ---------- static files ---------- */
  function fetchJSON(path, onProgress) {
    return fetch(path).then(function (r) {
      if (!r.ok) throw new Error(path + ' ' + r.status);
      if (!onProgress || !r.body || !r.body.getReader || typeof Blob === 'undefined') return r.json();
      var total = +r.headers.get('Content-Length') || 0, enc = r.headers.get('Content-Encoding');
      if (enc && enc !== 'identity') total = 0;          /* the length is of the compressed body: no honest percentage */
      var reader = r.body.getReader(), chunks = [], got = 0;
      onProgress(0, total);
      function pump() { return reader.read().then(function (x) { if (x.done) return null; chunks.push(x.value); got += x.value.length; onProgress(got, total); return pump(); }); }
      return pump().then(function () { return new Response(new Blob(chunks)).json(); });
    });
  }
  Q.fetchJSON = fetchJSON;
  /* One fetch per file. A failed fetch is forgotten, so a retry fetches again. Detail shards are about 250 kB each and
     a long session can touch all 256 of them, so only the most recently used ones stay in memory. */
  var fileCache = {}, shardOrder = [], SHARDS_KEPT = 24;
  function cached(path) {
    if (!fileCache[path]) fileCache[path] = fetchJSON(path).catch(function (e) { delete fileCache[path]; throw e; });
    if (path.indexOf('data/d/') === 0) {
      var i = shardOrder.indexOf(path); if (i >= 0) shardOrder.splice(i, 1);
      shardOrder.push(path);
      while (shardOrder.length > SHARDS_KEPT) delete fileCache[shardOrder.shift()];
    }
    return fileCache[path];
  }
  Q.file = cached;
  /* Paths of the data files, from the manifest in boot.js (content-hashed names: a visitor sees one build, never a mix).
     Each function returns null when this build has no such file. */
  var MF = Q.manifest && Q.manifest.files && Q.manifest.detail && Q.manifest.tree ? Q.manifest : null;
  function byte(key) { return parseInt(String(key).slice(2, 4), 16); }
  Q.path = {
    entries: function () { return MF ? MF.files.entries : null; },
    roots: function () { return MF ? MF.files.roots : null; },
    levels: function () { return MF ? MF.files.levels || null : null; },
    attestations: function () { return MF ? MF.files.attestations || null : null; },
    log: function () { return MF ? MF.files.log || null : null; },
    /* detail shard: the first `bits` bits of the proof's SHA-256, whose hex digits follow "p-" (8 bits, 256 shards, today) */
    detail: function (key) {
      if (!MF) return null;
      var b = +MF.detail.bits || 8, w = Math.ceil(b / 4), n = parseInt(String(key).slice(2, 2 + w), 16) >> (4 * w - b);
      return MF.detail.names[n] || null;
    },
    /* tree shard: the first byte of the SHA-256 of the problem id (the two hex digits after "r-"), scaled to the shard count */
    tree: function (rootKey) { var names = MF ? MF.tree.names : null; return names ? names[Math.floor(byte(rootKey) * names.length / 256)] || null : null; },
    bigTree: function (rootKey) { return MF && MF.tree.big && own(MF.tree.big, rootKey) ? MF.tree.big[rootKey] : null; },
    att: function (key) { var h = String(key).slice(2, 4); return MF && MF.att && own(MF.att, h) ? MF.att[h] : null; }
  };

  /* ---- the index (entries + roots), with byte progress and retry ---- */
  var loading = null;
  Q.load = function (again) {
    if (loading && !(again && Q.index.state === 'error')) return loading;
    var ix = Q.index = { state: 'loading', got: 0, total: 0, parts: [[0, 0], [0, 0]] }; Q.loadError = null;
    function prog(k) { return function (got, total) { ix.parts[k] = [got, total]; ix.got = ix.parts[0][0] + ix.parts[1][0]; ix.total = ix.parts[0][1] && ix.parts[1][1] ? ix.parts[0][1] + ix.parts[1][1] : 0; markDirty('progress'); }; }
    Q.emit('index');
    var files = MF ? [fetchJSON(Q.path.entries(), prog(0)), fetchJSON(Q.path.roots(), prog(1))] : [Promise.reject(new Error('boot.js carries no manifest'))];
    loading = Promise.all(files).then(function (res) {
      var E = res[0], R = res[1];
      if (!Array.isArray(E) || !Array.isArray(R)) throw new Error('index files are not row arrays');
      Q.byKey = new Map(); Q.byPid = new Map(); Q.rootByKey = new Map(); Q.personByHandle = new Map();
      for (var i = 0; i < E.length; i++) { Q.byKey.set(E[i][0], i); Q.byPid.set(E[i][1], i); }
      for (var j = 0; j < R.length; j++) Q.rootByKey.set(R[j][RC.KEY], j);
      for (var p = 0; p < M.people.length; p++) Q.personByHandle.set(String(M.people[p]).toLowerCase(), p);
      Q.E = E; Q.R = R; Q.hay = null; Q.perm = {};
      Q.loaded = true; ix.state = 'ok';
      /* the search text of every row is built while the page is idle, so the first keystroke does not pay for it */
      var idle = window.requestIdleCallback || function (fn) { return setTimeout(fn, 1200); };
      idle(function () { if (Q.E === E) Q.haystack(); }, { timeout: 4000 });
    }).catch(function (e) { console.error(e); Q.loadError = e; ix.state = 'error'; }).then(function () { Q.emit('index'); });
    return loading;
  };
  Q.act.retryIndex = function () { Q.load(true); };
  /* The block a view shows while it waits for the index. A view that returns it is rendered once more, with field
     values and focus kept, when the index arrives or fails (see flush). */
  Q.indexWait = function (title) {
    waiting = true;
    return html`<div class="stack"><h1 class="h-view">${title}</h1><div class="skeleton" id="index-wait">${indexWaitBody()}</div></div>`;
  };
  function indexWaitBody() {
    var ix = Q.index;
    if (ix.state === 'error') return html`<p class="note bad" role="alert">The registry index could not be loaded. <button class="small" data-act="retryIndex">Try again</button></p>`;
    var pct = ix.total ? Math.min(100, Math.floor(100 * ix.got / ix.total)) : null;
    return html`<p role="status">Loading the registry index\u2026 ${pct === null ? (ix.got ? Q.bytes(ix.got) + ' received' : '') : pct + '%'}</p>
      ${pct === null ? raw('<progress aria-label="Loading the registry index"></progress>') : raw('<progress aria-label="Loading the registry index" max="100" value="' + pct + '"></progress>')}`;
  }
  Q.indexWaitBody = indexWaitBody;
  Q.haystack = function () {
    if (!Q.hay) {
      Q.hay = new Array(Q.E.length);
      for (var i = 0; i < Q.E.length; i++) { var r = Q.E[i]; Q.hay[i] = Q.fold(r[2] + ' ' + r[1] + ' ' + Q.person(r[5]) + ' ' + r[0] + ' ' + M.models[r[7]]); }
    }
    return Q.hay;
  };

  /* ---- per-entry detail ---- */
  var details = {};      /* key -> {state: 'loading' | 'ok' | 'missing' | 'error', d} */
  Q.detailState = function (key) { return details[key] || null; };
  Q.needDetail = function (key, retry) {
    var st = details[key];
    if (st && !(retry && st.state === 'error')) return st.promise;
    st = details[key] = { state: 'loading', d: null };
    var path = Q.path.detail(key);
    st.promise = (path ? cached(path) : Promise.reject(new Error('no detail file for ' + key))).then(function (s) { var d = s && own(s, key) ? s[key] : null; st.state = d ? 'ok' : 'missing'; st.d = d; }, function (e) { console.error(e); st.state = 'error'; }).then(function () { Q.emit('detail'); });
    return st.promise;
  };
  /* One shape for an entry, from the index row when the index is here, otherwise from the detail record. */
  Q.entry = function (key) {
    var r, root;
    if (Q.loaded) {
      var i = Q.byKey.get(key); if (i === undefined) return null;
      r = Q.E[i]; root = Q.R[r[C.ROOT]] || [];
      return { key: key, pid: r[C.PID], title: r[C.TITLE], out: Q.outcomeName(r[C.OUT]), pol: r[C.POL] ? 1 : 0, handle: Q.person(r[C.PER]), agent: M.agents[r[C.AG]] || '', model: M.models[r[C.MOD]] || '', pts: r[C.PTS], ts: r[C.TS], pr: r[C.PR],
        bytes: r[C.BYTES], lines: r[C.LINES], golf: r[C.GOLF], decls: r[C.DECLS], flags: r[C.FLAGS], skey: r[C.SKEY],
        root: { key: root[RC.KEY] || '', id: root[RC.ID] || '', title: root[RC.TITLE] || '', src: M.sources[root[RC.SRC]] || '', url: root[RC.URL] || '' } };
    }
    var st = details[key], d = st && st.state === 'ok' ? st.d : null, x = d && Array.isArray(d.r) ? d.r : null, t = d && Array.isArray(d.rt) ? d.rt : [];
    if (!x) return null;
    return { key: key, pid: x[0], title: x[1], out: Q.outcomeName(x[2]), pol: x[3] ? 1 : 0, handle: x[4] || '', agent: x[6] || '', model: x[7] || '', pts: x[8], ts: x[9], pr: x[10],
      bytes: x[12], lines: x[13], golf: x[14], decls: x[15], flags: x[16], skey: x[18],
      root: { key: t[4] || '', id: t[0] || '', title: t[1] || '', src: t[2] || '', url: t[3] || '' } };
  };
  /* the same shape for a table row, straight from an index row */
  Q.rowOf = function (r) { return { key: r[C.KEY], pid: r[C.PID], title: r[C.TITLE], out: Q.outcomeName(r[C.OUT]), pol: r[C.POL], handle: Q.person(r[C.PER]), model: M.models[r[C.MOD]], golf: r[C.GOLF], ts: r[C.TS], flags: r[C.FLAGS] }; };

  /* ---- reduction trees ---- */
  var trees = {};        /* root id -> {state: 'loading' | 'ok' | 'missing' | 'error', t} */
  Q.treeState = function (rootId) { return trees[rootId] || null; };
  Q.needTree = function (rootId, rootKey, retry) {
    var st = trees[rootId];
    if (st && !(retry && st.state === 'error')) return st.promise;
    st = trees[rootId] = { state: 'loading', t: null };
    var big = Q.path.bigTree(rootKey), path = big || Q.path.tree(rootKey);
    st.promise = (path ? cached(path) : Promise.reject(new Error('no tree file for ' + rootKey))).then(function (s) {
      var t = big ? s : (s && own(s, rootId) ? s[rootId] : null);
      if (t && typeof t.$big === 'string') throw new Error('the manifest lists no file for the large tree ' + rootKey);
      st.t = t && typeof t === 'object' && !Array.isArray(t) ? t : null; st.state = st.t ? 'ok' : 'missing';
    }).catch(function (e) { console.error(e); st.state = 'error'; }).then(function () { Q.emit('tree'); });
    return st.promise;
  };

  Q.sha256 = function (text) {
    if (!(window.crypto && crypto.subtle)) return Promise.resolve('');
    return crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)).then(function (buf) {
      return Array.prototype.map.call(new Uint8Array(buf), function (b) { return ('0' + b.toString(16)).slice(-2); }).join('');
    });
  };

  /* ---------- assurance: published runs (static files) merged with the live window (store buckets) ----------
     Static: boot.att {counts, latest, log}; levels.json {entryKey: level} for the marks and the filter; att/<hh>.json
     {entryKey: [summaries]} for one entry's runs; attestations.json {runs: latest 500} for the Verification view.
     Live: store documents attestations/b0..b7 {list: [summary]}, cleaned field by field in store.js.
     Every summary passes Q.cleanRun before a view sees it. */
  var KEY_RE = /^p-[0-9a-f]{12}$/, HEX64 = /^[0-9a-f]{64}$/, LEVEL_RE = /^A[0-4]$/;
  var ISO_RE = /^\d{4}-\d\d-\d\dT\d\d:\d\d(?::\d\d(?:\.\d{1,9})?)?(?:Z|[+-]\d\d:\d\d)$/;
  var CTRL = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/g;
  Q.clean = {
    KEY: KEY_RE, HEX64: HEX64,
    /* a displayable string: a real string, control and direction-override characters removed, capped */
    str: function (v, max) { return typeof v === 'string' ? v.replace(CTRL, ' ').slice(0, max || 200) : ''; },
    iso: function (v) { return typeof v === 'string' && ISO_RE.test(v) && !isNaN(Date.parse(v)) ? v : ''; },
    num: function (v) { return typeof v === 'number' && isFinite(v) && v >= 0 ? v : null; },
    hex: function (v) { return typeof v === 'string' && HEX64.test(v) ? v : ''; },
    obj: function (v) { return v && typeof v === 'object' && !Array.isArray(v) ? v : {}; },
    pick: function (v, list, dflt) { return typeof v === 'string' && list.indexOf(v) >= 0 ? v : dflt; }
  };
  var RESULTS = ['pass', 'fail', 'fault', 'skipped'];
  /* One run summary, or null when the record cannot be used. `entry`, `result` and (for a pass) `level` are required. */
  Q.cleanRun = function (a, live) {
    var c = Q.clean;
    if (!a || typeof a !== 'object' || Array.isArray(a)) return null;
    if (typeof a.entry !== 'string' || !KEY_RE.test(a.entry)) return null;
    var result = c.pick(a.result, RESULTS, ''); if (!result) return null;
    var level = typeof a.level === 'string' && LEVEL_RE.test(a.level) ? a.level : '';
    if (result === 'pass' && !level) return null;
    return { entry: a.entry, result: result, level: level, polarity: c.pick(a.polarity, ['proof', 'disproof'], ''),
      axioms: Array.isArray(a.axioms) ? a.axioms.filter(function (x) { return typeof x === 'string' && /^[A-Za-z0-9_.'\u00ab\u00bb]{1,80}$/.test(x); }).slice(0, 24) : null,
      reason: c.str(a.reason, 300), toolchain: c.str(a.toolchain, 80), mathlib: c.str(a.mathlib, 40), verifier: c.str(a.verifier, 40),
      at: c.iso(a.at), wall_s: c.num(a.wall_s), cpu_s: c.num(a.cpu_s), sandbox: c.str(a.sandbox, 60), runner: c.str(a.runner, 80), sha: c.hex(a.sha),
      replay: c.pick(a.replay, ['pass', 'fail', 'timeout', 'not run'], ''), seq: c.num(a.seq) || 0, live: !!live };
  };
  function runId(a) { return a.sha || (a.entry + '|' + a.at + '|' + a.result + '|' + a.level); }
  function byAtDesc(x, y) { return x.at < y.at ? 1 : x.at > y.at ? -1 : y.seq - x.seq; }
  function cleanRuns(list, live) { var out = []; if (Array.isArray(list)) for (var i = 0; i < list.length; i++) { var a = Q.cleanRun(list[i], live); if (a) out.push(a); } return out; }
  function levelNum(v) { var n = typeof v === 'number' ? v : typeof v === 'string' && LEVEL_RE.test(v) ? +v.slice(1) : 0; return n >= 2 && n <= 4 ? n : 0; }
  var ATT = Q.clean.obj(BOOT.att);
  var assur = Q.assur = {
    log: Q.clean.obj(ATT.log), counts: ATT.counts && typeof ATT.counts === 'object' ? ATT.counts : null, latest: cleanRuns(ATT.latest),
    levels: new Map(), levelsState: Q.path.levels() ? 'idle' : 'none',
    shards: {},                 /* 2-hex shard -> {state, map} */
    file: { state: Q.path.attestations() ? 'idle' : 'none', runs: null, counts: null },
    liveRuns: new Map(), liveOn: false, version: 0
  };
  Q.log = assur.log;
  function seedLevels(runs) { (runs || []).forEach(function (a) { if (a.result === 'pass') { var n = levelNum(a.level); if (n > (assur.levels.get(a.entry) || 0)) assur.levels.set(a.entry, n); } }); }
  seedLevels(assur.latest);
  var memo = {};
  function bump() { assur.version++; memo = {}; }
  function staticByEntry() {
    if (memo.byEntry) return memo.byEntry;
    var m = new Map();
    [assur.latest, assur.file.runs].forEach(function (l) { (l || []).forEach(function (a) { var x = m.get(a.entry); if (!x) m.set(a.entry, x = []); x.push(a); }); });
    return (memo.byEntry = m);
  }
  Q.loadLevels = function (retry) {
    var p = Q.path.levels();
    if (!p || assur.levelsState === 'loading' || assur.levelsState === 'ok' || (assur.levelsState === 'error' && !retry)) return;
    assur.levelsState = 'loading';
    cached(p).then(function (o) {
      var old = assur.levels, m = new Map(); o = Q.clean.obj(o);
      Object.keys(o).forEach(function (k) { var n = levelNum(o[k]); if (n && KEY_RE.test(k)) m.set(k, n); });
      old.forEach(function (n, k) { if (n > (m.get(k) || 0)) m.set(k, n); });      /* runs already seen (boot, a shard) stay counted */
      assur.levels = m; assur.levelsState = 'ok'; bump();
    }, function (e) { console.error(e); assur.levelsState = 'error'; }).then(function () { Q.emit('levels'); });
  };
  /* runs of one entry from its static shard */
  Q.needAtt = function (key, retry) {
    var p = Q.path.att(key), h = key.slice(2, 4), st = assur.shards[h];
    if (!p || (st && !(retry && st.state === 'error'))) return;
    st = assur.shards[h] = { state: 'loading', runs: null };
    cached(p).then(function (o) {
      var m = new Map(); o = Q.clean.obj(o);
      Object.keys(o).forEach(function (k) {
        if (!KEY_RE.test(k) || !Array.isArray(o[k])) return;
        var l = cleanRuns(o[k].map(function (a) { return a && typeof a === 'object' && !Array.isArray(a) ? Object.assign({}, a, { entry: k }) : a; }));
        if (l.length) { m.set(k, l); seedLevels(l); }
      });
      st.runs = m; st.state = 'ok'; bump();
    }, function (e) { console.error(e); st.state = 'error'; }).then(function () { Q.emit('attshard'); });
  };
  /* 'ok' when every published run of this entry is in memory, else 'loading' or 'error' */
  Q.attState = function (key) { if (!Q.path.att(key)) return 'ok'; var st = assur.shards[key.slice(2, 4)]; return st ? st.state : 'loading'; };
  Q.needAttFile = function (retry) {
    var p = Q.path.attestations(), f = assur.file;
    if (!p || f.state === 'loading' || f.state === 'ok' || (f.state === 'error' && !retry)) return;
    f.state = 'loading';
    cached(p).then(function (o) { o = Q.clean.obj(o); f.runs = cleanRuns(o.runs); f.counts = Q.clean.obj(o.counts); seedLevels(f.runs); f.state = 'ok'; bump(); }, function (e) { console.error(e); f.state = 'error'; }).then(function () { Q.emit('attfile'); });
  };
  /* called by store.js with the cleaned content of the bucket documents */
  Q.setLiveRuns = function (runs) {
    var m = new Map();
    runs.forEach(function (a) { var l = m.get(a.entry); if (!l) m.set(a.entry, l = []); l.push(a); });
    assur.liveRuns = m; assur.liveOn = true; bump();
  };
  function merge(lists) {
    var seen = Object.create(null), out = [];
    for (var i = 0; i < lists.length; i++) { var l = lists[i] || []; for (var j = 0; j < l.length; j++) { var id = runId(l[j]); if (!seen[id]) { seen[id] = 1; out.push(l[j]); } } }
    return out.sort(byAtDesc);
  }
  /* every run known for one entry, newest first */
  Q.runsFor = function (key) {
    var k = 'f:' + key; if (memo[k]) return memo[k];
    var st = assur.shards[key.slice(2, 4)];
    return (memo[k] = merge([assur.liveRuns.get(key), st && st.runs ? st.runs.get(key) : null, staticByEntry().get(key)]));
  };
  /* 1 = upstream only; 2, 3, 4 = the best level of a passing QED run */
  Q.level = function (key) {
    var best = assur.levels.get(key) || 1, live = assur.liveRuns.get(key);
    if (live) for (var i = 0; i < live.length; i++) if (live[i].result === 'pass') { var n = levelNum(live[i].level); if (n > best) best = n; }
    return best;
  };
  /* the runs this page knows about (not all of them once the log outgrows the published window), newest first */
  Q.runs = function () {
    if (memo.all) return memo.all;
    var live = []; assur.liveRuns.forEach(function (l) { for (var i = 0; i < l.length; i++) live.push(l[i]); });
    return (memo.all = merge([live, assur.file.runs, assur.latest]));
  };
  Q.allAtt = Q.runs;
  /* Totals for the overview, Plans and the Verification view. Published totals come from the build (boot.att.counts,
     then the fuller counts of attestations.json once that file is in); live records the build does not hold are added.
     Entries by best level are exact once levels.json is in. */
  Q.attCounts = function () {
    if (memo.counts) return memo.counts;
    var known = Q.runs(), c = assur.file.counts && assur.file.counts.runs != null ? assur.file.counts : assur.counts, out;
    var num = function (v) { return typeof v === 'number' && isFinite(v) ? v : 0; };
    var staticIds = Object.create(null); [assur.file.runs, assur.latest].forEach(function (l) { (l || []).forEach(function (a) { staticIds[runId(a)] = 1; }); });
    var liveNew = known.filter(function (a) { return a.live && !staticIds[runId(a)]; });
    var cnt = function (l, res) { var n = 0; for (var i = 0; i < l.length; i++) if (l[i].result === res) n++; return n; };
    if (c) out = { runs: num(c.runs) + liveNew.length, pass: num(c.pass) + cnt(liveNew, 'pass'), fail: num(c.fail) + cnt(liveNew, 'fail'), fault: num(c.fault) + cnt(liveNew, 'fault') };
    else out = { runs: known.length, pass: cnt(known, 'pass'), fail: cnt(known, 'fail'), fault: cnt(known, 'fault') };
    var lv = new Map(assur.levels);
    assur.liveRuns.forEach(function (l, k) { for (var i = 0; i < l.length; i++) if (l[i].result === 'pass') { var n = levelNum(l[i].level); if (n > (lv.get(k) || 0)) lv.set(k, n); } });
    var a2 = 0, a3 = 0; lv.forEach(function (n) { if (n >= 2) a2++; if (n >= 3) a3++; });
    if (assur.levelsState !== 'ok' && c) {
      /* levels.json is not in yet: the build's totals (entries whose best level is exactly A2, exactly A3) plus what the store adds */
      var add2 = 0, add3 = 0; assur.liveRuns.forEach(function (l, k) { var s = assur.levels.get(k) || 0, n = lv.get(k) || 0; if (!s && n >= 2) add2++; if (s < 3 && n >= 3) add3++; });
      a2 = Math.max(a2, num(c.entries_a2) + num(c.entries_a3) + add2); a3 = Math.max(a3, num(c.entries_a3) + add3);
    }
    out.a2 = a2; out.a3 = a3;
    var walls = known.filter(function (a) { return a.result === 'pass' && a.wall_s !== null; }).map(function (a) { return a.wall_s; }).sort(function (x, y) { return x - y; });
    out.medianWall = c && typeof c.median_wall_s === 'number' && !liveNew.length ? c.median_wall_s : Q.median(walls);
    /* CPU spent: the build's total when it is known (attestations.json), else the sum over the runs in memory */
    out.cpu = (c && typeof c.cpu_s === 'number' ? c.cpu_s : known.filter(function (a) { return !a.live || staticIds[runId(a)]; }).reduce(function (t, a) { return t + (a.cpu_s || 0); }, 0)) + liveNew.reduce(function (t, a) { return t + (a.cpu_s || 0); }, 0);
    out.cpuExact = !!(c && typeof c.cpu_s === 'number') || num(c && c.runs) <= assur.latest.length;
    return (memo.counts = out);
  };
  Q.marks = function (key, lintOk, large) {
    var lv = Q.level(key), cells = [lintOk ? 'on' : 'bad', 'up'];
    for (var k = 2; k <= 4; k++) cells.push(lv >= k ? 'qed' : '');
    var label = 'Assurance A' + lv + ': ' + (lintOk ? 'lint clean' : 'lint findings') + ', accepted by Left to Solve CI' + (lv >= 2 ? ', re-verified by QED' : ', not yet re-verified by QED') + (lv >= 3 ? ', kernel replay' : '');
    return html`<span class="hm${large ? ' lg' : ''}" role="img" aria-label="${label}" title="${label}">${cells.map(function (c) { return raw('<i class="' + c + '"></i>'); })}</span>`;
  };

  /* ---------- Lean highlighting (display only) ---------- */
  var KW = /^(theorem|lemma|def|abbrev|instance|structure|inductive|class|namespace|section|end|open|import|variable|universe|noncomputable|private|protected|by|fun|have|show|from|exact|intro|rintro|obtain|refine|calc|match|with|at|in|let|if|then|else|do|where|set_option|simp|omega|decide|rw|apply|constructor|cases|induction|rcases|linarith|nlinarith|norm_num|ring|aesop|grind|positivity)$/;
  Q.lean = function (src) {
    var re = /(\/-[\s\S]*?-\/|--[^\n]*)|("(?:\\.|[^"\\\n])*")|([A-Za-z_][A-Za-z0-9_']*)/g, out = '', last = 0, m;
    src = String(src == null ? '' : src);
    while ((m = re.exec(src))) {
      out += esc(src.slice(last, m.index));
      if (m[1]) out += '<span class="c">' + esc(m[1]) + '</span>';
      else if (m[2]) out += '<span class="s">' + esc(m[2]) + '</span>';
      else out += KW.test(m[3]) ? '<span class="k">' + m[3] + '</span>' : esc(m[3]);
      last = re.lastIndex;
    }
    return raw(out + esc(src.slice(last)));
  };

  /* ---------- lint: site/js/lint.js holds the functions; these two names stay for the views ---------- */
  Q.stripComments = function (src) { return window.QedLint.stripComments(src); };
  Q.lint = function (src) {
    src = String(src);
    try { if (Q.policy && window.QedLint) return window.QedLint.lint(src, Q.policy); } catch (e) { console.error(e); }
    /* no policy or no lint code in this build: say so; ok is null (not checked), never true */
    return { ok: null, findings: [], unavailable: true, bytes: new TextEncoder().encode(src).length, lines: src.split('\n').length, golf: 0, imports: [], decls: 0 };
  };

  /* ---------- toast, status line for screen readers, clipboard ---------- */
  var toastTimer;
  Q.toast = function (msg, isError) {
    var t = document.getElementById('toast');
    if (!t) { t = document.createElement('div'); t.id = 'toast'; t.className = 'toast'; t.setAttribute('role', 'status'); t.setAttribute('aria-live', 'polite'); document.body.appendChild(t); }
    t.textContent = msg; t.hidden = false; clearTimeout(toastTimer); toastTimer = setTimeout(function () { t.hidden = true; }, isError ? 6000 : 3200);
  };
  Q.fail = function (msg) { Q.toast(msg, true); };
  /* a polite announcement that changes nothing on screen (result counts after a filter) */
  var sayTimer;
  Q.say = function (msg) {
    clearTimeout(sayTimer);
    sayTimer = setTimeout(function () {
      var s = document.getElementById('sr-status');
      if (!s) { s = document.createElement('div'); s.id = 'sr-status'; s.className = 'sr-only'; s.setAttribute('role', 'status'); s.setAttribute('aria-live', 'polite'); document.body.appendChild(s); }
      if (s.textContent !== msg) s.textContent = msg;
    }, 400);
  };
  Q.copy = function (text) {
    try { navigator.clipboard.writeText(text).then(function () { Q.toast('Copied'); }, function () { Q.fail('Copy was blocked. Select the text and copy it.'); }); }
    catch (e) { Q.fail('Copy was blocked. Select the text and copy it.'); }
  };

  /* ---------- router: plain #name hashes only ---------- */
  Q.NAV = [['home', 'Overview'], ['registry', 'Registry'], ['problems', 'Problems'], ['people', 'People'], ['verify', 'Verification'], ['submit', 'Submit'], ['plans', 'Plans'], ['api', 'API'], ['about', 'About']];
  var INTERNAL = { entry: 1, root: 1, person: 1 };      /* reached only through #p-, #r-, #u- */
  /* names the host keeps for itself: the page never uses them as routes and does not leave its view when one appears */
  var RESERVED = /^(settings|sidebar|customize|upgrade|downloads|comment-.*)$/;
  Q.route = function () {
    var h = (location.hash || '').replace(/^#/, '');
    if (/^p-[0-9a-f]{12}$/.test(h)) return { view: 'entry', arg: h };
    if (/^r-[0-9a-f]{10}$/.test(h)) return { view: 'root', arg: h };
    if (/^u-[A-Za-z0-9-]{1,64}$/.test(h)) return { view: 'person', arg: h.slice(2).toLowerCase() };
    if (own(Q.views, h) && !own(INTERNAL, h)) return { view: h, arg: undefined };
    return { view: 'home', arg: undefined };
  };
  Q.personHash = function (handle) { return 'u-' + handle; };

  /* ---- live regions ---- */
  var regions = {};                /* view name -> [{id, on, fn, last}] */
  var current = null, seq = 0, waiting = false, started = false;
  /* Declare a live region. Returns the render function; `.slot(arg, tag, attrs)` gives the element with its content.
     opts.hideEmpty: the element carries `hidden` while its content is empty (no gap in a flex or grid parent). */
  Q.region = function (view, id, topics, fn, opts) {
    var reg = { id: id, on: topics || [], fn: fn, last: null, hideEmpty: !!(opts && opts.hideEmpty) };
    (regions[view] = regions[view] || []).push(reg);
    var part = function (arg) { var out = fn(arg); reg.last = out.__raw; return out; };
    part.slot = function (arg, tag, attrs) { var out = part(arg); return new Raw('<' + tag + ' id="' + id + '"' + (attrs ? ' ' + attrs : '') + (reg.hideEmpty && !out.__raw ? ' hidden' : '') + '>' + out.__raw + '</' + tag + '>'); };
    return part;
  };
  /* a view calls this when it shows a placeholder because its data is not here yet (see flush) */
  Q.waitForData = function () { waiting = true; };
  var FOCUS_ATTRS = ['data-act', 'data-key', 'data-d', 'data-t', 'data-o', 'data-plan', 'data-mode', 'data-id', 'data-go', 'data-rk', 'href', 'type'];
  function cssEsc(s) { return window.CSS && CSS.escape ? CSS.escape(s) : String(s).replace(/["\\\]]/g, '\\$&'); }
  function focusMark(scope) {
    var a = document.activeElement;
    if (!a || a === document.body || a === scope || !scope.contains(a)) return null;
    var sel = a.id ? '#' + cssEsc(a.id) : a.tagName.toLowerCase() + FOCUS_ATTRS.map(function (k) { return a.hasAttribute(k) ? '[' + k + '="' + String(a.getAttribute(k)).replace(/["\\]/g, '\\$&') + '"]' : ''; }).join('');
    var idx = 0; try { idx = Math.max(0, Array.prototype.indexOf.call(scope.querySelectorAll(sel), a)); } catch (e) { return null; }
    return { sel: sel, idx: idx };
  }
  function focusRestore(scope, f) {
    if (!f) return;
    var all = []; try { all = scope.querySelectorAll(f.sel); } catch (e) { /* selector no longer valid */ }
    var b = all[f.idx] || all[0];
    if (b && !b.disabled) { b.focus({ preventScroll: true }); if (document.activeElement === b) return; }
    /* the control is gone or disabled: keep the reader's place instead of dropping focus to the top of the page */
    if (!scope.hasAttribute('tabindex')) scope.setAttribute('tabindex', '-1');
    scope.focus({ preventScroll: true });
  }
  function patch(reg, arg) {
    var el = document.getElementById(reg.id); if (!el) return false;
    var s; try { s = reg.fn(arg).__raw; } catch (e) { console.error(e); return false; }
    if (s === reg.last) return false;
    var f = focusMark(el);
    el.innerHTML = s; reg.last = s;
    if (reg.hideEmpty) el.hidden = !s;
    focusRestore(el, f);
    return true;
  }
  /* repaint one region of the current view now (after a change of view-local state such as a page turn) */
  Q.repaint = function (id) {
    if (!current) return false; var done = false;
    (regions[current.view] || []).forEach(function (reg) { if (reg.id === id) done = patch(reg, current.arg) || done; });
    return done;
  };
  var dirty = {}, flushTimer = null;
  function markDirty(topic) { dirty[topic] = 1; if (!flushTimer) flushTimer = setTimeout(flush, 30); }
  function flush() {
    flushTimer = null; var d = dirty; dirty = {};
    if (!current) return;
    if (waiting && (d.index || d.detail)) { Q.rerender(); return; }        /* the view was waiting for data: build it, keeping fields and focus */
    if (d.progress || d.index) { var w = document.getElementById('index-wait'); if (w) w.innerHTML = indexWaitBody().__raw; }
    (regions[current.view] || []).forEach(function (reg) { for (var i = 0; i < reg.on.length; i++) if (d[reg.on[i]]) { patch(reg, current.arg); break; } });
    syncTitle(); pendingScroll();
  }
  Q.flush = function () { if (flushTimer) { clearTimeout(flushTimer); flush(); } };

  /* ---- scroll: top on a fresh navigation, the saved place on Back and Forward ---- */
  var scrollPos = {}, fresh = false, wantY = null;
  function hashKey() { return location.hash || '#home'; }
  function pendingScroll() {
    /* content that arrives after the render (a tree, a detail file) may make the saved place reachable */
    if (wantY === null) return;
    if (wantY.until < Date.now() || Math.abs(window.scrollY - wantY.at) > 2) { wantY = null; return; }
    window.scrollTo(0, wantY.y); wantY.at = window.scrollY;
    if (Math.abs(window.scrollY - wantY.y) < 2) wantY = null;
  }
  Q.scrollToEl = function (el) {
    if (!el) return; var top = document.querySelector('header.top'), off = top && getComputedStyle(top).position === 'sticky' ? top.getBoundingClientRect().height : 0;
    var y = el.getBoundingClientRect().top + window.scrollY - off - 12;
    if (window.scrollY > y) window.scrollTo(0, Math.max(0, y));
  };

  /* ---- titles and focus ---- */
  var SITE = 'QED Proof Registry';
  function syncTitle() {
    if (!current) return; var fn = Q.titles[current.view], t = '';
    try { t = fn ? fn(current.arg) : ''; } catch (e) { t = ''; }
    t = (t ? String(t).slice(0, 80) + ' \u00b7 ' : '') + SITE;
    if (document.title !== t) document.title = t;
  }
  Q.act.skip = function () { var v = document.getElementById('view'), h = v.querySelector('h1'); h = h || v; if (!h.hasAttribute('tabindex')) h.setAttribute('tabindex', '-1'); h.focus(); };

  /* ---- full render of the current route ----
     mode undefined: a navigation (scroll, title, focus on the heading)
     mode 'keep':    same route, data arrived: field values, caret, focus and scroll are kept
     mode 'state':   same route, view state was reset: fields come from state; focus and scroll are kept */
  Q.render = function (mode) {
    var r = Q.route(), el = document.getElementById('view'), nav = { entry: 'registry', root: 'problems', person: 'people' }[r.view] || r.view;
    hideTip();
    if (!mode) (listeners.route || []).forEach(function (fn) { try { fn(r); } catch (e) { console.error(e); } });      /* a navigation: views stop what belonged to the old route */
    document.querySelectorAll('.nav a').forEach(function (a) { if (a.getAttribute('href') === '#' + nav) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current'); });
    var keep = null, f = null;
    if (mode) {
      f = focusMark(el);
      if (mode === 'keep') { keep = {}; el.querySelectorAll('input[id], textarea[id], select[id]').forEach(function (x) { keep[x.id] = [x.value, x.selectionStart, x.selectionEnd, x.scrollTop]; }); }
    }
    current = { view: r.view, arg: r.arg, seq: ++seq }; waiting = false;
    try { var out = Q.views[r.view](r.arg); el.innerHTML = '<div class="wrap">' + out.__raw + '</div>'; }
    catch (e) { console.error(e); waiting = false; el.innerHTML = '<div class="wrap"><h1 class="h-view">This page could not be shown</h1><p class="note bad" role="alert">This view failed to render: ' + esc(e && e.message) + '</p></div>'; }
    if (keep) Object.keys(keep).forEach(function (id) { var x = document.getElementById(id), k = keep[id]; if (!x) return; if (x.value !== k[0]) x.value = k[0]; x.scrollTop = k[3]; try { if (k[1] != null && x === document.activeElement) x.setSelectionRange(k[1], k[2]); } catch (e2) { /* not a text field */ } });
    if (f) { var all = []; try { all = el.querySelectorAll(f.sel); } catch (e3) { /* ignore */ } var b = all[f.idx] || all[0]; if (b && !b.disabled) { b.focus({ preventScroll: true }); if (keep && keep[b.id]) { try { b.setSelectionRange(keep[b.id][1], keep[b.id][2]); } catch (e4) { /* not a text field */ } } } }
    if (!mode) {
      var y = fresh ? 0 : (scrollPos[hashKey()] || 0); fresh = false;
      window.scrollTo(0, y); wantY = y && Math.abs(window.scrollY - y) > 2 ? { y: y, at: window.scrollY, until: Date.now() + 4000 } : null;
      if (started) { var h = el.querySelector('h1') || el; if (!h.hasAttribute('tabindex')) h.setAttribute('tabindex', '-1'); h.focus({ preventScroll: true }); }
    }
    syncTitle();
    if (Q.after[r.view]) { try { Q.after[r.view](r.arg, !mode); } catch (e5) { console.error(e5); } }
  };
  Q.rerender = function () { Q.render('keep'); };
  Q.redraw = function () { Q.render('state'); };
  Q.go = function (hash) { fresh = true; if (location.hash === '#' + hash) Q.render(); else location.hash = hash; };
  Q.current = function () { return current; };

  /* ---------- delegated events ---------- */
  document.addEventListener('click', function (ev) {
    var t = ev.target.closest ? ev.target.closest('[data-act]') : null;
    if (t) { var fn = own(Q.act, t.getAttribute('data-act')) ? Q.act[t.getAttribute('data-act')] : null; if (fn) { ev.preventDefault(); if (!t.disabled) fn(t, ev); } return; }
    var link = ev.target.closest ? ev.target.closest('a[href^="#"]') : null;
    if (link) { if (!ev.defaultPrevented && ev.button === 0 && !ev.ctrlKey && !ev.metaKey && !ev.shiftKey && !ev.altKey && link.getAttribute('href') !== (location.hash || '#')) fresh = true; return; }
    var row = ev.target.closest ? ev.target.closest('tr[data-go]') : null;
    if (row && !ev.target.closest('a,button,input,select,summary')) { var sel = window.getSelection && String(window.getSelection()); if (!sel) Q.go(row.getAttribute('data-go')); }
  });
  document.addEventListener('submit', function (ev) { ev.preventDefault(); var k = ev.target.getAttribute('data-submit'), fn = k && own(Q.act, k) ? Q.act[k] : null; if (fn) fn(ev.target, ev); });
  document.addEventListener('input', function (ev) { var t = ev.target, k = t.getAttribute && t.getAttribute('data-in'); if (k && own(Q.onInput, k)) Q.onInput[k](t, ev); });
  document.addEventListener('change', function (ev) { var t = ev.target, k = t.getAttribute && t.getAttribute('data-ch'); if (k && own(Q.onChange, k)) Q.onChange[k](t, ev); });
  Q.act.copy = function (t) { var src = document.getElementById(t.getAttribute('data-from')); if (src) Q.copy(src.textContent); };

  /* tooltip for chart marks: kept inside the viewport, gone on scroll, on a touch elsewhere and with its view */
  var tip, tipAt = 0;
  function showTip(m) {
    if (!tip) { tip = document.createElement('div'); tip.className = 'tip'; tip.setAttribute('role', 'tooltip'); document.body.appendChild(tip); }
    tip.textContent = m.getAttribute('data-tip'); tip.hidden = false; tipAt = Date.now();
    var b = m.getBoundingClientRect(), w = tip.offsetWidth, x = b.left + b.width / 2, vw = document.documentElement.clientWidth;
    x = Math.max(8 + w / 2, Math.min(vw - 8 - w / 2, x));
    tip.style.left = x + 'px'; tip.style.top = Math.max(b.top, 40) + 'px';
  }
  function hideTip() { if (tip) tip.hidden = true; }
  document.addEventListener('mouseover', function (ev) { var m = ev.target.closest ? ev.target.closest('[data-tip]') : null; if (m) showTip(m); });
  document.addEventListener('mouseout', function (ev) { if (ev.target.closest && ev.target.closest('[data-tip]')) hideTip(); });
  document.addEventListener('focusin', function (ev) { var m = ev.target.closest ? ev.target.closest('[data-tip]') : null; if (m) showTip(m); });
  document.addEventListener('focusout', function (ev) { if (ev.target.closest && ev.target.closest('[data-tip]')) hideTip(); });
  document.addEventListener('touchstart', function (ev) { var m = ev.target.closest ? ev.target.closest('[data-tip]') : null; if (m) showTip(m); else hideTip(); }, { passive: true });
  document.addEventListener('keydown', function (ev) { if (ev.key === 'Escape') hideTip(); });
  /* a scroll event that lands right after the tip appeared belongs to the scroll that brought the mark under the pointer */
  window.addEventListener('scroll', function () { if (Date.now() - tipAt > 150) hideTip(); if (current) scrollPos[hashKey()] = window.scrollY; }, { passive: true });

  Q.start = function () {
    if (!MF) {
      /* boot.js did not load, or it is from a build this page cannot read: say so instead of failing view by view */
      document.getElementById('view').innerHTML = '<div class="wrap"><h1 class="h-view">QED Proof Registry</h1><p class="note bad" role="alert">The registry data for this page did not load. Reload the page to try again.</p></div>';
      return;
    }
    var nav = document.getElementById('nav');
    if (nav && !nav.querySelector('a')) nav.innerHTML = Q.NAV.map(function (n) { return '<a href="#' + n[0] + '">' + esc(n[1]) + '</a>'; }).join('');
    try { history.scrollRestoration = 'manual'; } catch (e) { /* not supported */ }
    window.addEventListener('hashchange', function () { if (current && RESERVED.test((location.hash || '').slice(1))) return; Q.render(); });
    Q.render(); started = true;
    Q.on('caps', function () { var w = document.getElementById('who'); if (w) w.textContent = Q.sessionLabel(); });
    Q.initCaps();
    /* The index is not needed to paint the first view of an entry link or of the overview: fetch what the first view
       needs, then the index, so the two do not share a slow connection. */
    var first = Q.route(), kick = function () { Q.load(); Q.loadLevels(); };
    if (first.view === 'entry') { var d = Q.needDetail(first.arg) || Promise.resolve(); Promise.race([d, new Promise(function (r) { setTimeout(r, 4000); })]).then(kick, kick); }
    else if (Q.indexFree[first.view]) setTimeout(kick, 60);
    else kick();
  };
  Q.indexFree = { home: !!M.home, verify: true, submit: true, plans: true, api: true, about: true };
  Q.sessionLabel = function () { var c = Q.cap; return !c.settled ? '' : !c.db ? 'Static view' : !c.uid ? 'Not signed in' : c.isOwner ? 'Owner' : c.canWrite === false ? 'Read-only' : 'Signed in'; };
})();
