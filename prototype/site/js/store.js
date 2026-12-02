/* QED live store: Claude capabilities, snapshots, the write queue. Loaded after core.js.
 *
 * Trust boundary. Everything that comes out of the store is written by other people. A snapshot never reaches a view
 * as it arrived: each collection is rebuilt here, field by field, into the shapes below, and anything else is dropped.
 *   Q.live.requests     {uid: {entryKey: {at, pid}}}
 *   Q.live.flags        {uid: {entryKey: {kind, note, at}}}
 *   Q.live.submissions  {uid: {sid: {title, url, agent, model, licence, ssha, psha, bytes, lint_ok, at, claim}}}
 *   Q.live.claims       {uid: {cid: {commit, at, revealed, sid, salt, revealed_at}}}
 *   Q.live.verdicts     {sid: {result, level, reason, at, uid, ssha, psha}}
 *   Q.live.stars        {entryKey: at}            (the viewer's own, private)
 *   Q.live.waitlist     {plan: at}                (the viewer's own)
 *   attestations/b0..b7 {list: [summary]} -> Q.setLiveRuns(cleaned summaries)
 * The outer maps have no prototype, so a document named like an Object.prototype member is just a key.
 * Ids come from the document path and the item key, never from a field inside the item.
 *
 * Writes. Every write goes through Q.serial(path, fn): one write at a time per document, read-modify-write inside the
 * queue, one retry on `unavailable`. Nothing here writes from a snapshot callback.
 */
(function () {
  'use strict';
  var Q = window.Q, c = Q.clean, own = Q.own;
  var KEY = c.KEY, SID = /^x-[0-9a-f]{12}$/, CID = /^c-[0-9a-f]{12}$/, SALT = /^[0-9a-f]{32}$/, LEVEL = /^A[0-4]$/, BUCKET = /^b[0-7]$/;
  var SEG = /^[\p{L}\p{N}_\-.~:@+]{1,200}$/u;
  Q.LICENCES = ['Apache-2.0', 'MIT', 'CC-BY-4.0', 'CC0-1.0'];
  Q.PLAN_IDS = ['Credits', 'Pro', 'Lab', 'Judge', 'Sponsor'];
  Q.live = { requests: Object.create(null), flags: Object.create(null), submissions: Object.create(null), claims: Object.create(null), verdicts: Object.create(null),
    stars: {}, starsLoaded: false, waitlist: {}, waitlistLoaded: false, reachable: null,
    reqIndex: new Map(), flagIndex: new Map() };

  /* ---------- cleaning ---------- */
  function items(doc, keyRe, clean) {
    var out = {}, it = c.obj(c.obj(doc).items), keys = Object.keys(it), n = 0;
    for (var i = 0; i < keys.length && n < 5000; i++) { var k = keys[i]; if (!keyRe.test(k)) continue; var v = it[k]; if (!v || typeof v !== 'object' || Array.isArray(v)) continue; var x = clean(v, k); if (x) { out[k] = x; n++; } }
    return out;
  }
  function perUser(docs, keyRe, clean) {
    var out = Object.create(null);
    Object.keys(docs).forEach(function (u) { if (!SEG.test(u)) return; var it = items(docs[u], keyRe, clean); if (Object.keys(it).length) out[u] = it; });
    return out;
  }
  var CLEAN = {
    requests: function (docs) { return perUser(docs, KEY, function (v) { return { at: c.iso(v.at), pid: c.str(v.pid, 200) }; }); },
    flags: function (docs) { return perUser(docs, KEY, function (v) { var note = c.str(v.note, 400).trim(), kind = c.str(v.kind, 60).trim(); return kind || note ? { kind: kind, note: note, at: c.iso(v.at) } : null; }); },
    submissions: function (docs) {
      return perUser(docs, SID, function (v) {
        return { title: c.str(v.title, 200).trim(), url: Q.safeUrl(typeof v.url === 'string' ? v.url.slice(0, 300) : ''), agent: c.str(v.agent, 60), model: c.str(v.model, 80), licence: c.pick(v.licence, Q.LICENCES, ''),
          ssha: c.hex(v.ssha), psha: c.hex(v.psha), bytes: c.num(v.bytes), lint_ok: v.lint_ok === true, at: c.iso(v.at), claim: typeof v.claim === 'string' && CID.test(v.claim) ? v.claim : '' };
      });
    },
    claims: function (docs) {
      return perUser(docs, CID, function (v, cid) {
        var commit = c.hex(v.commit); if (!commit || cid !== 'c-' + commit.slice(0, 12)) return null;      /* the id is the start of the commitment, or the claim is not shown */
        var revealed = v.revealed === true && typeof v.sid === 'string' && SID.test(v.sid) && typeof v.salt === 'string' && SALT.test(v.salt);
        return { commit: commit, at: c.iso(v.at), revealed: revealed, sid: revealed ? v.sid : '', salt: revealed ? v.salt : '', revealed_at: revealed ? c.iso(v.revealed_at) : '' };
      });
    },
    verdicts: function (docs) {
      var out = Object.create(null);
      Object.keys(docs).forEach(function (sid) {
        var v = docs[sid]; if (!SID.test(sid) || !v || typeof v !== 'object') return;
        var result = c.pick(v.result, ['pass', 'fail', 'fault', 'skipped', 'running'], ''); if (!result) return;
        out[sid] = { result: result, level: typeof v.level === 'string' && LEVEL.test(v.level) ? v.level : '', reason: c.str(v.reason, 300), at: c.iso(v.at), uid: typeof v.uid === 'string' ? v.uid : '', ssha: c.hex(v.ssha), psha: c.hex(v.psha) };
      });
      return out;
    }
  };
  function cleanStars(doc) { var out = {}, s = c.obj(c.obj(doc).stars); Object.keys(s).forEach(function (k) { if (KEY.test(k)) out[k] = c.iso(s[k]) || '1'; }); return out; }
  function cleanWaitlist(doc) { var out = {}, s = c.obj(c.obj(doc).plans); Q.PLAN_IDS.forEach(function (k) { if (own(s, k)) out[k] = c.iso(s[k]) || '1'; }); return out; }
  /* A verdict belongs to a submission only when it names the same author, statement digest and proof digest. */
  Q.verdictFor = function (s) {
    var v = Q.live.verdicts[s.id];
    return v && s.psha && s.ssha && v.uid === s.u && v.psha === s.psha && v.ssha === s.ssha ? v : null;
  };
  /* submission id: both digests, so one proof text sent against two statements is two submissions */
  Q.submissionId = function (ssha, psha) { return Q.sha256(ssha + '\n' + psha).then(function (x) { return x ? 'x-' + x.slice(0, 12) : ''; }); };

  /* derived, once per snapshot (not once per render) */
  function indexRequests() {
    var m = new Map(), me = Q.cap.uid, R = Q.live.requests;
    Object.keys(R).forEach(function (u) { var it = R[u]; Object.keys(it).forEach(function (k) { var e = m.get(k); if (!e) m.set(k, e = { n: 0, newest: '', mine: false }); e.n++; if (it[k].at > e.newest) e.newest = it[k].at; if (u === me) e.mine = true; }); });
    Q.live.reqIndex = m;
  }
  function indexFlags() {
    var m = new Map(), F = Q.live.flags;
    Object.keys(F).forEach(function (u) { var it = F[u]; Object.keys(it).forEach(function (k) { var l = m.get(k); if (!l) m.set(k, l = []); l.push(it[k]); }); });
    m.forEach(function (l) { l.sort(function (a, b) { return a.at < b.at ? 1 : a.at > b.at ? -1 : 0; }); });
    Q.live.flagIndex = m;
  }

  /* ---------- capabilities ---------- */
  function use(name) {
    try { return window.claude && typeof window.claude.use === 'function' ? Promise.resolve(window.claude.use(name)).catch(function () { return null; }) : Promise.resolve(null); }
    catch (e) { return Promise.resolve(null); }
  }
  function subscribe(db, coll, apply) {
    try {
      db.collection(coll).onSnapshot(function (snap) {
        var docs = Object.create(null);
        try { snap.docs.forEach(function (d) { var v = d.data(); if (typeof d.id === 'string' && v && typeof v === 'object') docs[d.id] = v; }); } catch (e) { console.error(e); return; }
        if (snap.metadata && !snap.metadata.fromCache && Q.live.reachable !== true) { Q.live.reachable = true; Q.emit('reachable'); }
        try { apply(docs); } catch (e2) { console.error(e2); return; }
        Q.emit(coll);
      }, function (e) { console.error('store listener ' + coll, e && e.code); });
    } catch (e) { console.error(e); /* listener unavailable: static data only */ }
  }
  var subscribed = false, readyDone;
  /* resolves when the session is known (signed in, read-only or static); writes wait for it instead of refusing */
  Q.ready = new Promise(function (r) { readyDone = r; });
  function ask(fn) { try { return Promise.resolve(fn()).catch(function () { return null; }); } catch (e) { return Promise.resolve(null); } }
  function settle(db, user) {
    var cap = Q.cap; cap.db = db && typeof db.doc === 'function' && typeof db.collection === 'function' ? db : null; cap.user = user || null;
    var who = cap.user ? Promise.all([ask(function () { return cap.user.id(); }), ask(function () { return cap.user.isOwner(); }), ask(function () { return cap.user.can('data.write'); })]) : Promise.resolve([null, false, null]);
    return who.catch(function () { return [null, false, null]; }).then(function (r) {
      cap.uid = typeof r[0] === 'string' && SEG.test(r[0]) ? r[0] : null; cap.isOwner = r[1] === true; cap.canWrite = r[2] === true ? true : r[2] === false ? false : null;
      cap.settled = true;
      if (cap.db && !subscribed) {
        subscribed = true;
        setTimeout(function () { if (Q.live.reachable === null) { Q.live.reachable = false; Q.emit('reachable'); } }, 10000);
        subscribe(cap.db, 'attestations', function (docs) {
          var runs = [];
          Object.keys(docs).sort().forEach(function (id) { if (!BUCKET.test(id)) return; var l = docs[id].list; if (!Array.isArray(l)) return; for (var i = 0; i < l.length && i < 1000; i++) { var a = Q.cleanRun(l[i], true); if (a) runs.push(a); } });
          Q.setLiveRuns(runs);
        });
        subscribe(cap.db, 'requests', function (docs) { Q.live.requests = CLEAN.requests(docs); indexRequests(); });
        subscribe(cap.db, 'flags', function (docs) { Q.live.flags = CLEAN.flags(docs); indexFlags(); });
        subscribe(cap.db, 'submissions', function (docs) { Q.live.submissions = CLEAN.submissions(docs); });
        subscribe(cap.db, 'verdicts', function (docs) { Q.live.verdicts = CLEAN.verdicts(docs); });
        subscribe(cap.db, 'claims', function (docs) { Q.live.claims = CLEAN.claims(docs); });
      }
      if (cap.db && cap.uid) {
        indexRequests();
        /* the viewer's own two documents are read once; a failure here must never keep the session from settling */
        try {
          cap.db.doc('data/users/' + cap.uid + '/profile').get().then(function (s) { Q.live.stars = cleanStars(s.exists ? s.data() : null); Q.live.starsLoaded = true; Q.emit('stars'); }).catch(function () { /* stars stay unknown; a write still reads first */ });
          cap.db.doc('waitlist/' + cap.uid).get().then(function (s) { Q.live.waitlist = cleanWaitlist(s.exists ? s.data() : null); Q.live.waitlistLoaded = true; Q.emit('waitlist'); }).catch(function () { /* unknown until the viewer joins */ });
        } catch (e) { console.error(e); }
      }
      readyDone(); Q.emit('caps');
    });
  }
  Q.initCaps = function () {
    /* sample and downloads may answer late or never: nothing waits for them */
    use('sample').then(function (x) { Q.cap.sample = typeof x === 'function' ? x : null; if (x) Q.emit('caps'); });
    use('downloads').then(function (x) { Q.cap.downloads = x && typeof x.save === 'function' ? x : null; if (x) Q.emit('caps'); });
    /* db and user decide the session. If the host has not answered after 12 s the page settles as a static view;
       an answer that still arrives later is taken up then. */
    var done = false, late = setTimeout(function () { if (!done) settle(null, null); }, 12000);
    return Promise.all([use('db'), use('user')]).then(function (r) { done = true; clearTimeout(late); return settle(r[0], r[1]); });
  };

  /* ---------- writes ---------- */
  var chains = Object.create(null);
  function delay(ms) { return new Promise(function (r) { setTimeout(r, ms); }); }
  /* Run fn after every earlier call for the same document path has finished. One retry when the store is unavailable. */
  Q.serial = function (path, fn) {
    var run = function () { return Promise.resolve().then(fn).catch(function (e) { if (e && e.code === 'unavailable') return delay(700).then(fn); throw e; }); };
    var p = (chains[path] || Promise.resolve()).then(run, run);
    chains[path] = p.catch(function () { /* the caller reports it */ });
    return p;
  };
  /* Why the viewer cannot write, as a sentence, or '' when a write may be tried. */
  Q.writeBlock = function (signInText) {
    var cap = Q.cap;
    if (!cap.settled) return 'Still connecting to your Claude session. Try again in a few seconds.';
    if (!cap.db || !cap.uid) return signInText || 'Live features need you to be signed in to Claude.';
    if (cap.canWrite === false) return 'This page is read-only for you. The owner can share it with you as a Contributor.';
    return '';
  };
  Q.canWriteHint = function () {
    var cap = Q.cap;
    if (!cap.settled) return '';
    if (!cap.db || !cap.uid) return 'Live features need you to be signed in to Claude.';
    if (cap.canWrite === false) return 'You have view access. Ask the owner for Contributor access to submit or request checks.';
    return '';
  };
  function refuse(msg) { return Promise.reject({ code: 'no_store', message: msg }); }
  /* Read one document of the viewer, change it, write it back, all inside that document's queue. */
  var SIGN_IN = 'Sign in to Claude with write access to this page to do this.';
  function docRef(path, signInText) {
    return Q.ready.then(function () {
      var block = Q.writeBlock(signInText || SIGN_IN); if (block) return refuse(block);
      try { return Q.cap.db.doc(typeof path === 'function' ? path() : path); } catch (e) { return refuse('The store does not accept this address.'); }
    });
  }
  Q.modify = function (path, change, signInText) {
    return docRef(path, signInText).then(function (ref) {
      return Q.serial(ref.path || String(typeof path === 'function' ? path() : path), function () {
        return ref.get().then(function (s) {
          var next = change(s.exists ? (s.data() || {}) : null);
          return next === undefined ? null : ref.set(next);
        });
      });
    });
  };
  /* merge one item into the viewer's own document under a {self} collection; value null removes it */
  Q.putOwn = function (coll, id, value) {
    return Q.modify(function () { return coll + '/' + Q.cap.uid; }, function (doc) {
      var mine = Q.live[coll] && Q.live[coll][Q.cap.uid];
      if (!doc && mine && Object.keys(mine).length) throw { code: 'unavailable', message: 'the document did not read back' };     /* never rebuild a list from an empty read */
      var cur = Object.assign({}, c.obj(c.obj(doc).items));
      if (value === null) { if (!own(cur, id)) return undefined; delete cur[id]; } else cur[id] = value;
      return { items: cur };
    });
  };
  /* write one whole document of the viewer (a file of a submission, a sealed text) */
  Q.setDoc = function (path, value, signInText) {
    return docRef(path, signInText).then(function (ref) { return Q.serial(ref.path || String(typeof path === 'function' ? path() : path), function () { return ref.set(value); }); });
  };
  Q.getDoc = function (path) { return Q.ready.then(function () { if (!Q.cap.db) return refuse('The live store is not available in this view.'); return Q.cap.db.doc(typeof path === 'function' ? path() : path).get(); }); };
  /* The saved stars are read inside the queue, so a star set before they have loaded cannot erase them. */
  Q.toggleStar = function (key) {
    var result = null;
    return Q.modify(function () { return 'data/users/' + Q.cap.uid + '/profile'; }, function (doc) {
      var d = Object.assign({}, c.obj(doc)), stars = Object.assign({}, c.obj(d.stars));
      if (stars[key]) delete stars[key]; else stars[key] = new Date().toISOString();
      d.stars = stars; result = d; return d;
    }, 'Sign in to Claude to keep stars.').then(function () { Q.live.stars = cleanStars(result); Q.live.starsLoaded = true; Q.emit('stars'); });
  };
  Q.setWaitlist = function (plan, on) {
    if (Q.PLAN_IDS.indexOf(plan) < 0) return refuse('Unknown plan.');
    var result = null;
    return Q.modify(function () { return 'waitlist/' + Q.cap.uid; }, function (doc) {
      var d = Object.assign({}, c.obj(doc)), plans = Object.assign({}, c.obj(d.plans));
      if (on) plans[plan] = plans[plan] || new Date().toISOString(); else { if (!own(plans, plan)) { result = d; return undefined; } delete plans[plan]; }
      d.plans = plans; result = d; return d;
    }, 'Live features need you to be signed in to Claude.').then(function () { Q.live.waitlist = cleanWaitlist(result); Q.live.waitlistLoaded = true; Q.emit('waitlist'); });
  };
  /* show the viewer's own write at once; the next snapshot carries the same item and replaces this copy */
  Q.localPut = function (coll, id, value) {
    var u = Q.cap.uid, docs = {}, it = {}; if (!u || !own(CLEAN, coll)) return;
    it[id] = value; docs[u] = { items: it };
    var cleaned = CLEAN[coll](docs)[u]; if (!cleaned) return;
    var live = Q.live[coll]; live[u] = Object.assign({}, live[u], cleaned);
    if (coll === 'requests') indexRequests(); if (coll === 'flags') indexFlags();
    Q.emit(coll); Q.flush();
  };
  Q.writeError = function (e) {
    var code = e && e.code;
    if (code === 'no_store') return e.message;
    if (code === 'invalid_argument') return Q.cap.canWrite === false ? 'This page is read-only for you. The owner can share it with you as a Contributor.' : 'The store refused this write. Your list here may be full. Tell the owner.';
    if (code === 'quota_exceeded') return 'The registry store is full. Tell the owner.';
    if (code === 'resource_exhausted') return 'Too many requests at once. Wait a minute and try again.';
    if (code === 'revoked' || code === 'not_granted') return 'This page no longer has access to its store. Reload it.';
    return 'The live store did not answer. Try again in a moment.';
  };
  /* one action at a time per name: a double click or a second Enter does nothing while the first is in flight */
  var busy = Object.create(null);
  Q.once = function (name, control, fn) {
    if (busy[name]) return null;
    busy[name] = true; if (control) control.disabled = true;
    var done = function () { delete busy[name]; if (control && control.isConnected) control.disabled = false; };
    var p; try { p = Promise.resolve(fn()); } catch (e) { p = Promise.reject(e); }
    p.then(done, done);
    return p;
  };
  Q.isBusy = function (name) { return !!busy[name]; };
})();
