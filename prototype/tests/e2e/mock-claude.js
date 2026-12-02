/* Mock of the Claude artifact host runtime for local end-to-end tests of the QED site.
 *
 * Inject BEFORE the page's own scripts (Playwright: page.add_init_script(path=...)). It defines
 * window.claude = { use(name) } with the capabilities `db`, `user`, `sample` and `downloads`.
 * Dependency-free; nothing here ships with the site.
 *
 * Configure by setting window.__MOCK before this script runs (an earlier init script), or leave the
 * defaults (an owner with an empty store):
 *
 *   window.__MOCK = {
 *     role: 'owner' | 'admin' | 'interact' | 'view' | 'signedout',   // 'interact' = Contributor
 *     uid: 'u-owner',            // ignored for 'signedout' (id() resolves null)
 *     latencyMs: 5,              // every store operation and snapshot takes this long
 *     failWrites: false,         // true or an error code ('unavailable', 'quota_exceeded', ...) rejects all writes
 *     failWritesCount: 0,        // if > 0, only that many writes are rejected (with failWrites' code), then writes work again
 *     seed: { 'attestations/b0': {list: [{entry: 'p-0123456789ab', result: 'pass', level: 'A2', ...}]}, ... },  // documents present at start
 *                                // store shapes the page reads: attestations/b0..b7 {list: [summary]}; verdicts/<sid> {uid, ssha, psha,
 *                                // result, level, reason, at}; requests|flags|submissions|claims/<uid> {items: {...}};
 *                                // data/users/<uid>/profile {stars}; data/users/<uid>/profile/sealed/<cid>; waitlist/<uid> {plans}
 *     absent: [],                // capability names for which use() resolves null
 *     capDelayMs: 0,             // number, or {db: 0, sample: 9000}: how long use(name) takes to resolve
 *     offline: false,            // snapshots report fromCache:true, writes reject 'unavailable'
 *     sampleText: '...', sampleChunkMs: 15, sampleFail: null,       // 'rate_limited' | 'not_granted'
 *     failDownload: false,
 *     persistKey: null           // if set, the store survives reloads in sessionStorage under this key
 *   };
 *
 * Test hooks (all on window.__MOCK after load):
 *   dump()                      deep copy of every document, {path: data}
 *   get(path)                   deep copy of one document or null
 *   adminSet(path, data), adminUpdate(path, data), adminDelete(path)
 *                               a write made by "someone else with admin rights": bypasses the rules,
 *                               delivers snapshots; returns a Promise
 *   idle()                      Promise that resolves when no store operation or snapshot is pending
 *   writes                      [{op, path, ok, code, t, overlapped, inSnapshot}] every write the page attempted
 *   reads                       [{op, path, t}]
 *   violations                  [{type, path, detail}] host-contract violations made by the page:
 *                               'write_in_snapshot', 'concurrent_write', 'too_many_subscriptions',
 *                               'duplicate_subscription', 'sample_without_click', 'undefined_field'
 *   subs                        number of live subscriptions; subLog: [{path, kind}]
 *   saved                       [{filename, data}] from downloads.save
 *   sampleCalls                 [{input, userActive, modelTier, hasSignal}]
 *   useCalls                    [name, ...]
 */
(function () {
  'use strict';
  var cfg = window.__MOCK = Object.assign({
    role: 'owner', uid: 'u-owner', latencyMs: 5, failWrites: false, failWritesCount: 0, seed: null, absent: [], capDelayMs: 0, offline: false,
    sampleText: 'The statement says every natural number satisfies the property. The proof goes by induction. Step one handles zero. Step two handles the successor.',
    sampleChunkMs: 15, sampleFail: null, sampleTruncated: false, failDownload: false, persistKey: null
  }, window.__MOCK || {});

  var LEVEL = { signedout: 0, view: 0, interact: 1, admin: 2, owner: 3 };
  var MAX_DOC = 256 * 1024, MAX_DOCS = 25000, MAX_SUBS = 64;
  var SEG = /^[\p{L}\p{N}_\-.~:@+]+$/u;
  var store = new Map();          // path -> plain data object
  var listeners = [];             // {kind: 'doc'|'query', path, q, next, error, last}
  var pending = 0, idleWaiters = [], inFlight = new Map(), dispatchDepth = 0, autoId = 0;

  cfg.writes = []; cfg.reads = []; cfg.violations = []; cfg.saved = []; cfg.sampleCalls = []; cfg.useCalls = []; cfg.subLog = []; cfg.subs = 0;

  function clone(v) { return v === undefined ? undefined : JSON.parse(JSON.stringify(v)); }
  function uid() { return cfg.role === 'signedout' ? null : (cfg.uid || null); }
  function level() { return LEVEL[cfg.role] === undefined ? 0 : LEVEL[cfg.role]; }
  function err(code, message) { return { code: code, message: message || code }; }
  function violation(type, path, detail) { cfg.violations.push({ type: type, path: path || '', detail: detail || '' }); }

  /* ---- persistence across reloads (optional) ---- */
  function persist() {
    if (!cfg.persistKey) return;
    try { var o = {}; store.forEach(function (v, k) { o[k] = v; }); sessionStorage.setItem(cfg.persistKey, JSON.stringify(o)); } catch (e) { /* ignore */ }
  }
  (function load() {
    var had = false;
    if (cfg.persistKey) { try { var o = JSON.parse(sessionStorage.getItem(cfg.persistKey) || 'null'); if (o) { had = true; Object.keys(o).forEach(function (k) { store.set(k, o[k]); }); } } catch (e) { /* ignore */ } }
    if (!had && cfg.seed) Object.keys(cfg.seed).forEach(function (k) { store.set(k, clone(cfg.seed[k])); });
  })();

  /* ---- path grammar ---- */
  function parse(path, wantDoc) {
    if (typeof path !== 'string' || !path) throw new TypeError('db: path must be a non-empty string');
    var segs = path.split('/');
    for (var i = 0; i < segs.length; i++) if (!SEG.test(segs[i])) throw new TypeError('db: illegal path segment ' + JSON.stringify(segs[i]) + ' in ' + JSON.stringify(path));
    if (wantDoc && segs.length % 2 !== 0) throw new TypeError('db.doc: a document path needs an even number of segments: ' + path);
    if (!wantDoc && segs.length % 2 !== 1) throw new TypeError('db.collection: a collection path needs an odd number of segments: ' + path);
    return segs;
  }

  /* ---- declared permission rules ---- */
  var SELF_COLLS = { requests: 1, submissions: 1, flags: 1, claims: 1 };
  function canRead(path) {
    var s = path.split('/'), me = uid();
    if (s[0] === 'data' && s[1] === 'users') return !!me && s[2] === me;
    if (s[0] === 'waitlist') return level() >= 2 || (!!me && s[1] === me && level() >= 1);
    return true;
  }
  function canWrite(path) {
    var s = path.split('/'), me = uid(), lv = level();
    if (s[0] === 'data' && s[1] === 'users') return !!me && s[2] === me && lv >= 1;
    if (SELF_COLLS[s[0]]) return lv >= 3 || (!!me && s[1] === me && lv >= 1);
    if (s[0] === 'waitlist') return !!me && s[1] === me && lv >= 1;
    return lv >= 2;
  }

  /* ---- scheduling ---- */
  function later(fn, ms) {
    pending++;
    setTimeout(function () {
      try { fn(); } finally { pending--; if (!pending) { var w = idleWaiters; idleWaiters = []; w.forEach(function (r) { r(); }); } }
    }, ms === undefined ? Math.max(0, +cfg.latencyMs || 0) : ms);
  }
  function op(fn) { return new Promise(function (resolve, reject) { later(function () { try { resolve(fn()); } catch (e) { reject(e); } }); }); }
  cfg.idle = function () { return new Promise(function (r) { if (!pending) setTimeout(function () { if (!pending) r(); else idleWaiters.push(r); }, 0); else idleWaiters.push(r); }); };

  /* ---- snapshots ---- */
  function meta() { return { fromCache: !!cfg.offline, hasPendingWrites: false }; }
  function docSnap(path) {
    var segs = path.split('/'), ok = store.has(path) && canRead(path), data = ok ? clone(store.get(path)) : undefined;
    return { id: segs[segs.length - 1], exists: ok, data: function () { return ok ? clone(data) : undefined; }, get: function (f) { return ok ? clone(data)[f] : undefined; }, metadata: meta(), ref: docRef(path) };
  }
  function cmp(a, b) { return a === b ? 0 : (a === undefined || a === null) ? -1 : (b === undefined || b === null) ? 1 : a < b ? -1 : a > b ? 1 : 0; }
  function runQuery(q) {
    var prefix = q.path + '/', depth = q.path.split('/').length + 1, rows = [];
    store.forEach(function (v, k) { if (k.indexOf(prefix) === 0 && k.split('/').length === depth && canRead(k)) rows.push(k); });
    rows = rows.filter(function (k) {
      var d = store.get(k);
      return q.wheres.every(function (w) {
        var x = d[w[0]], y = w[2];
        switch (w[1]) {
          case '==': return x === y; case '!=': return x !== y; case '<': return x < y; case '<=': return x <= y; case '>': return x > y; case '>=': return x >= y;
          case 'in': return Array.isArray(y) && y.indexOf(x) >= 0; case 'array-contains': return Array.isArray(x) && x.indexOf(y) >= 0;
          default: throw err('invalid_argument', 'unsupported operator ' + w[1]);
        }
      });
    });
    rows.sort(function (a, b) {
      for (var i = 0; i < q.orders.length; i++) { var o = q.orders[i], c = cmp(store.get(a)[o[0]], store.get(b)[o[0]]); if (c) return o[1] === 'desc' ? -c : c; }
      return a < b ? -1 : a > b ? 1 : 0;
    });
    if (q.lim != null) rows = rows.slice(0, q.lim);
    return rows;
  }
  function querySnap(q, prev) {
    var rows = runQuery(q), docs = rows.map(docSnap), now = {};
    rows.forEach(function (k) { now[k] = JSON.stringify(store.get(k)); });
    var changes = [];
    rows.forEach(function (k, i) { if (!prev || !(k in prev)) changes.push({ type: 'added', doc: docs[i] }); else if (prev[k] !== now[k]) changes.push({ type: 'modified', doc: docs[i] }); });
    if (prev) Object.keys(prev).forEach(function (k) { if (!(k in now)) { var segs = k.split('/'); changes.push({ type: 'removed', doc: { id: segs[segs.length - 1], exists: false, data: function () { return undefined; }, metadata: meta(), ref: docRef(k) } }); } });
    return { snap: { docs: docs, size: docs.length, empty: !docs.length, forEach: function (fn) { docs.forEach(fn); }, docChanges: function () { return changes; }, metadata: meta() }, state: now, changed: changes.length > 0 };
  }
  function call(l, snap) {
    dispatchDepth++;
    try { l.next(snap); } catch (e) { console.error('[mock-claude] snapshot callback threw:', e); cfg.violations.push({ type: 'snapshot_callback_threw', path: l.path, detail: String(e && e.message || e) }); }
    finally { dispatchDepth--; }
  }
  function deliver(l, first) {
    if (l.dead) return;
    if (l.kind === 'doc') {
      var cur = store.has(l.path) && canRead(l.path) ? JSON.stringify(store.get(l.path)) : null;
      if (!first && cur === l.last) return;
      l.last = cur; call(l, docSnap(l.path));
    } else {
      var r;
      try { r = querySnap(l.q, first ? null : l.last); } catch (e) { if (l.error) l.error(e); return; }
      if (!first && !r.changed) return;
      l.last = r.state; call(l, r.snap);
    }
  }
  function notify(path) {
    listeners.slice().forEach(function (l) {
      if (l.kind === 'doc' ? l.path === path : path.indexOf(l.path + '/') === 0) later(function () { deliver(l, false); }, 0);
    });
  }
  function subscribe(l) {
    if (typeof l.next !== 'function') throw new TypeError('onSnapshot needs a callback');
    if (listeners.some(function (x) { return !x.dead && x.kind === l.kind && x.path === l.path && JSON.stringify(x.q || null) === JSON.stringify(l.q || null); })) violation('duplicate_subscription', l.path, 'subscribe once per path');
    cfg.subLog.push({ path: l.path, kind: l.kind });
    if (cfg.subs >= MAX_SUBS) { violation('too_many_subscriptions', l.path); later(function () { if (l.error) l.error(err('resource_exhausted', 'more than ' + MAX_SUBS + ' subscriptions')); }); return function () {}; }
    listeners.push(l); cfg.subs++;
    later(function () { deliver(l, true); });
    return function () { if (!l.dead) { l.dead = true; cfg.subs--; var i = listeners.indexOf(l); if (i >= 0) listeners.splice(i, 1); } };
  }

  /* ---- writes ---- */
  function hasUndefined(v) {
    if (v === undefined) return true;
    if (v && typeof v === 'object') return (Array.isArray(v) ? v : Object.keys(v).map(function (k) { return v[k]; })).some(hasUndefined);
    return false;
  }
  function write(kind, path, data, asAdmin) {
    var rec = { op: kind, path: path, ok: null, code: '', t: Date.now(), overlapped: false, inSnapshot: dispatchDepth > 0 };
    if (!asAdmin) {
      cfg.writes.push(rec);
      if (dispatchDepth > 0) violation('write_in_snapshot', path, kind + ' called from inside a snapshot callback');
      if (inFlight.get(path)) { rec.overlapped = true; violation('concurrent_write', path, kind + ' started while another write to this document was in flight'); }
      inFlight.set(path, (inFlight.get(path) || 0) + 1);
    }
    var payload;
    if (kind !== 'delete') {
      if (data === null || typeof data !== 'object' || Array.isArray(data)) { payload = null; }
      else { if (!asAdmin && hasUndefined(data)) violation('undefined_field', path, 'a field value is undefined; it is dropped on the wire'); payload = clone(data); }
    }
    return op(function () {
      function fail(code, message) { if (!asAdmin) { rec.ok = false; rec.code = code; inFlight.set(path, inFlight.get(path) - 1); } throw err(code, message); }
      if (!asAdmin) {
        if (cfg.offline) fail('unavailable', 'the store is offline');
        if (cfg.failWrites && !(cfg.failWritesCount < 0)) {
          if (cfg.failWritesCount > 0) { cfg.failWritesCount--; if (!cfg.failWritesCount) cfg.failWritesCount = -1; }      /* -1: the budget of failures is spent */
          fail(typeof cfg.failWrites === 'string' ? cfg.failWrites : 'unavailable', 'write failed (mock failWrites)');
        }
        if (!canWrite(path)) fail('invalid_argument', 'write not permitted at ' + path);
      }
      if (kind !== 'delete') {
        if (payload === null) fail('invalid_argument', 'document data must be a plain object');
        var next = kind === 'update' ? null : payload;
        if (kind === 'update') { if (!store.has(path)) fail('invalid_argument', 'update: no document at ' + path); next = Object.assign({}, store.get(path), payload); }
        if (new TextEncoder().encode(JSON.stringify(next)).length > MAX_DOC) fail('invalid_argument', 'document larger than 256 KiB');
        if (!store.has(path) && store.size >= MAX_DOCS) fail('quota_exceeded', 'more than ' + MAX_DOCS + ' documents');
        store.set(path, next);
      } else store.delete(path);
      if (!asAdmin) { rec.ok = true; inFlight.set(path, inFlight.get(path) - 1); }
      persist(); notify(path);
      return undefined;
    });
  }

  /* ---- references ---- */
  function docRef(path) {
    var segs = path.split('/');
    return {
      id: segs[segs.length - 1], path: path,
      get: function () { cfg.reads.push({ op: 'get', path: path, t: Date.now() }); return op(function () { return docSnap(path); }); },
      set: function (obj) { return write('set', path, obj); },
      update: function (obj) { return write('update', path, obj); },
      delete: function () { return write('delete', path); },
      onSnapshot: function (next, error) { return subscribe({ kind: 'doc', path: path, next: next, error: error }); },
      collection: function (name) { return collRef(parse(path + '/' + name, false).join('/')); }
    };
  }
  function query(q) {
    return {
      where: function (f, o, v) { return query({ path: q.path, wheres: q.wheres.concat([[f, o, v]]), orders: q.orders, lim: q.lim }); },
      orderBy: function (f, dir) { return query({ path: q.path, wheres: q.wheres, orders: q.orders.concat([[f, dir === 'desc' ? 'desc' : 'asc']]), lim: q.lim }); },
      limit: function (n) { return query({ path: q.path, wheres: q.wheres, orders: q.orders, lim: n }); },
      get: function () { cfg.reads.push({ op: 'query', path: q.path, t: Date.now() }); return op(function () { return querySnap(q, null).snap; }); },
      onSnapshot: function (next, error) { return subscribe({ kind: 'query', path: q.path, q: q, next: next, error: error }); }
    };
  }
  function collRef(path) {
    var c = query({ path: path, wheres: [], orders: [], lim: null });
    var segs = path.split('/');
    c.id = segs[segs.length - 1]; c.path = path;
    c.doc = function (id) { if (id === undefined) id = 'auto' + (++autoId) + Date.now().toString(36); return docRef(parse(path + '/' + id, true).join('/')); };
    c.add = function (obj) { var ref = c.doc(); return ref.set(obj).then(function () { return ref; }); };
    return c;
  }
  var db = {
    doc: function (path) { return docRef(parse(path, true).join('/')); },
    collection: function (path) { return collRef(parse(path, false).join('/')); }
  };

  /* ---- user ---- */
  function soon(v) { return new Promise(function (r) { setTimeout(function () { r(typeof v === 'function' ? v() : v); }, 0); }); }
  var user = {
    id: function () { return soon(uid); },
    isOwner: function () { return soon(function () { return cfg.role === 'owner'; }); },
    canEdit: function () { return soon(function () { return level() >= 2; }); },
    can: function (what) { return soon(function () { return what === 'data.write' ? level() >= 1 : null; }); },
    profiles: function (ids) { return soon(function () { var o = {}; (ids || []).forEach(function (i) { o[i] = { id: i, name: 'User ' + String(i).slice(-4) }; }); return o; }); }
  };

  /* ---- sample ---- */
  function sample(input, opts) {
    opts = opts || {};
    var active = !!(navigator.userActivation && navigator.userActivation.isActive);
    cfg.sampleCalls.push({ input: String(input), userActive: active, modelTier: opts.modelTier || null, hasSignal: !!opts.signal });
    if (!active) violation('sample_without_click', '', 'sample() was called without a recent user gesture');
    return new Promise(function (resolve, reject) {
      if (cfg.sampleFail) { setTimeout(function () { reject(err(cfg.sampleFail)); }, 20); return; }
      var words = String(cfg.sampleText).split(/(?<= )/), i = 0, text = '';
      function step() {
        if (opts.signal && opts.signal.aborted) { reject(err('aborted', 'aborted')); return; }
        if (i >= words.length) { resolve({ text: text, truncated: !!cfg.sampleTruncated }); return; }
        var delta = words[i++]; text += delta;
        try { if (typeof opts.onText === 'function') opts.onText({ text: text, delta: delta }); } catch (e) { console.error('[mock-claude] onText threw:', e); }
        setTimeout(step, +cfg.sampleChunkMs || 0);
      }
      setTimeout(step, +cfg.sampleChunkMs || 0);
    });
  }

  /* ---- downloads ---- */
  var downloads = {
    save: function (o) {
      return new Promise(function (resolve, reject) {
        setTimeout(function () {
          if (cfg.failDownload) { reject(err('unavailable', 'download refused')); return; }
          if (!o || typeof o.filename !== 'string' || o.data === undefined) { reject(err('invalid_argument', 'downloads.save needs {filename, data}')); return; }
          cfg.saved.push({ filename: o.filename, data: o.data }); resolve({ filename: o.filename });
        }, 5);
      });
    }
  };

  /* ---- test hooks ---- */
  cfg.dump = function () { var o = {}; store.forEach(function (v, k) { o[k] = clone(v); }); return o; };
  cfg.get = function (path) { return store.has(path) ? clone(store.get(path)) : null; };
  cfg.adminSet = function (path, data) { parse(path, true); return write('set', path, data, true); };
  cfg.adminUpdate = function (path, data) { parse(path, true); return write('update', path, data, true); };
  cfg.adminDelete = function (path) { parse(path, true); return write('delete', path, undefined, true); };

  var caps = { db: db, user: user, sample: sample, downloads: downloads };
  var claude = {
    use: function (name) {
      cfg.useCalls.push(name);
      var d = typeof cfg.capDelayMs === 'object' && cfg.capDelayMs ? (+cfg.capDelayMs[name] || 0) : (+cfg.capDelayMs || 0);
      return new Promise(function (resolve) {
        setTimeout(function () { resolve((cfg.absent || []).indexOf(name) >= 0 || !caps[name] ? null : caps[name]); }, d);
      });
    }
  };
  Object.defineProperty(window, 'claude', { value: Object.freeze(claude), writable: false, configurable: true });
})();
