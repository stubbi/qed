/* QED views: problems, reduction trees, people, verification, submit, plans, API, about.
   See the header of core.js for the rendering model. */
(function () {
  'use strict';
  var Q = window.Q, html = Q.html, raw = Q.raw, C = Q.C, RC = Q.RC, M = Q.meta, own = Q.own;
  var PAGE = 50, LIVE_LEVELS = ['attestations', 'levels', 'attshard', 'attfile'];      /* topics that can change an entry's marks */

  /* ---------------- problems ---------------- */
  /* state of a problem in the registry; the direct entry's polarity decides between proved and disproved */
  function rootStatus(r) {
    if (r[RC.DIRECT]) return r[RC.DPOL] === 1 ? ['disproved', 'Disproved directly'] : ['proved', 'Proved directly'];
    if (r[RC.CLOSED]) return ['closed', 'Closed by reduction'];
    if (r[RC.REDS]) return ['split', 'Split into steps'];
    return ['steps', 'Steps only'];
  }
  function settled(st) { return st[0] === 'proved' || st[0] === 'disproved' || st[0] === 'closed'; }
  var PSTATES = [['all', 'Any state'], ['proved', 'Proved directly'], ['disproved', 'Disproved directly'], ['closed', 'Closed by reduction'], ['split', 'Split into steps'], ['prize', 'Carries a prize']];
  var PSORTS = [['n', 'Most proofs'], ['title', 'Title'], ['diff', 'Hardest (upstream estimate)'], ['prize', 'Largest prize']];
  var probCache = { key: '', idx: [] }, rootPerm = {}, rootHay = null, permOf = null;
  function probPerm(sort) {
    if (permOf !== Q.R) { rootPerm = {}; rootHay = null; permOf = Q.R; }
    if (rootPerm[sort]) return rootPerm[sort];
    var R = Q.R, idx = R.map(function (_, i) { return i; }), co = Q.collator();
    idx.sort({ n: function (a, b) { return R[b][RC.N] - R[a][RC.N]; }, title: function (a, b) { return co.compare(R[a][RC.TITLE], R[b][RC.TITLE]); },
      diff: function (a, b) { return R[b][RC.DIFF] - R[a][RC.DIFF]; }, prize: function (a, b) { return R[b][RC.PRIZE] - R[a][RC.PRIZE]; } }[sort]);
    return (rootPerm[sort] = idx);
  }
  function probFilter() {
    var s = Q.state.problems, key = JSON.stringify([s.q, s.src, s.status, s.sort]);
    if (probCache.key === key && probCache.R === Q.R) return probCache.idx;
    var sort = PSORTS.some(function (o) { return o[0] === s.sort; }) ? s.sort : 'n', perm = probPerm(sort), terms = Q.terms(s.q), idx = [], R = Q.R, src = s.src === '' ? -1 : +s.src;
    if (terms.length && !rootHay) rootHay = R.map(function (r) { return Q.fold(r[RC.TITLE] + ' ' + r[RC.ID]); });
    for (var p = 0; p < perm.length; p++) {
      var i = perm[p], r = R[i];
      if (src >= 0 && r[RC.SRC] !== src) continue;
      if (s.status === 'prize' ? !r[RC.PRIZE] : (s.status !== 'all' && rootStatus(r)[0] !== s.status)) continue;
      if (terms.length) { var ok = true; for (var t = 0; t < terms.length; t++) if (rootHay[i].indexOf(terms[t]) < 0) { ok = false; break; } if (!ok) continue; }
      idx.push(i);
    }
    probCache = { key: key, idx: idx, R: R };
    return idx;
  }
  var probResults = Q.region('problems', 'prob-results', [], function () {
    var s = Q.state.problems, idx = probFilter(), pages = Math.max(1, Math.ceil(idx.length / PAGE));
    if (s.page >= pages) s.page = pages - 1; if (s.page < 0) s.page = 0;
    return html`<div class="hd"><b class="num">${Q.n(idx.length)} ${Q.plural(idx.length, 'problem', 'problems')}</b></div>
      <div class="tablewrap"><table><thead><tr><th>Problem</th><th class="hide-s">Source</th><th>State in the registry</th><th class="r">Proofs</th><th class="r hide-s">Reductions</th><th class="r hide-s">Prize</th></tr></thead><tbody>
      ${idx.slice(s.page * PAGE, s.page * PAGE + PAGE).map(function (i) { var r = Q.R[i], st = rootStatus(r);
        return html`<tr class="link" data-go="${r[RC.KEY]}"><td><a class="t-title" href="#${r[RC.KEY]}">${r[RC.TITLE]}</a><span class="t-sub">${r[RC.ID]}</span></td><td class="hide-s">${M.sources[r[RC.SRC]]}</td>
          <td><span class="pill ${settled(st) ? 'open' : 'step'}">${st[1]}</span>${r[RC.REVIEW] === 'flagged' ? raw(' <span class="pill misstated">Statement flagged</span>') : ''}</td>
          <td class="r">${Q.n(r[RC.N])}</td><td class="r hide-s">${r[RC.REDS] ? Q.n(r[RC.REDS]) : ''}</td><td class="r hide-s">${r[RC.PRIZE] ? '$' + Q.n(r[RC.PRIZE]) : ''}</td></tr>`; })}
      ${idx.length ? '' : raw('<tr><td colspan="6" class="muted">No problem matches.</td></tr>')}</tbody></table></div>
      <div class="pager"><span class="num">Page ${Q.n(s.page + 1)} of ${Q.n(pages)}</span><span class="row"><button class="small" data-act="probPage" data-d="-1" ${s.page === 0 ? raw('disabled') : ''}>Previous</button><button class="small" data-act="probPage" data-d="1" ${s.page >= pages - 1 ? raw('disabled') : ''}>Next</button></span></div>`;
  });
  function probPaint(announce) { Q.repaint('prob-results'); if (announce && Q.loaded) { var n = probFilter().length; Q.say(Q.n(n) + ' ' + Q.plural(n, 'problem', 'problems')); } }
  Q.titles.problems = function () { return 'Problems'; };
  Q.views.problems = function () {
    if (!Q.loaded) return Q.indexWait('Problems');
    var s = Q.state.problems;
    return html`<div class="stack"><div class="row" style="justify-content:space-between"><h1 class="h-view">Problems</h1><span class="muted">Every problem with at least one registered proof or step</span></div>
      <div class="row"><div class="search"><input id="prob-q" type="search" data-in="probQ" value="${s.q}" placeholder="Search problems, for example Erdős 142 or A000009" aria-label="Search problems"></div>
        <select id="prob-src" data-ch="probSel" data-pk="src" aria-label="Source"><option value="">Any source</option>${Q.options(M.sources.map(function (n, i) { return [i, n]; }), s.src === '' ? -1 : s.src)}</select>
        <select id="prob-status" data-ch="probSel" data-pk="status" aria-label="State">${Q.options(PSTATES, s.status)}</select>
        <select id="prob-sort" data-ch="probSel" data-pk="sort" aria-label="Sort">${Q.options(PSORTS, s.sort)}</select></div>
      ${probResults.slot(undefined, 'section', 'class="panel" aria-label="Results"')}</div>`;
  };
  var probTimer;
  Q.onInput.probQ = function (q) { clearTimeout(probTimer); probTimer = setTimeout(function () { Q.state.problems.q = q.value; Q.state.problems.page = 0; probPaint(true); }, 130); };
  Q.onChange.probSel = function (sel) {
    var k = sel.getAttribute('data-pk'), v = sel.value, s = Q.state.problems;
    if (k === 'src') { if (v !== '' && !/^\d+$/.test(v)) return; }
    else if (k === 'status') { if (!PSTATES.some(function (o) { return o[0] === v; })) return; }
    else if (k === 'sort') { if (!PSORTS.some(function (o) { return o[0] === v; })) return; }
    else return;
    s[k] = v; s.page = 0; probPaint(true);
  };
  Q.act.probPage = function (t) {
    var d = +t.getAttribute('data-d') === -1 ? -1 : 1, s = Q.state.problems; s.page += d; probPaint(false);
    Q.scrollToEl(document.getElementById('prob-results')); Q.pagerFocus('prob-results', 'probPage', d); Q.say('Page ' + Q.n(s.page + 1));
  };

  /* ---------------- one problem and its reduction tree ---------------- */
  var EAGER_TREE = 150;        /* a tree with more reductions than this renders one level at a time */
  var treeIx = typeof WeakMap === 'function' ? new WeakMap() : null;
  function treeIndex(t) {
    var ix = treeIx && treeIx.get(t); if (ix) return ix;
    var kids = Object.create(null), count = 0;
    Object.keys(t).forEach(function (rk) { var m = /^(.*)\.R(\d+)$/.exec(rk); if (!m || !t[rk] || typeof t[rk] !== 'object') return; (kids[m[1]] = kids[m[1]] || []).push([+m[2], rk]); count++; });
    Object.keys(kids).forEach(function (k) { kids[k] = kids[k].sort(function (a, b) { return a[0] - b[0]; }).map(function (x) { return x[1]; }); });
    ix = { kids: kids, count: count }; if (treeIx) treeIx.set(t, ix);
    return ix;
  }
  function hyps(t, ix, rk, depth, lazy, open) {
    var h = Array.isArray(t[rk].h) ? t[rk].h : [];
    return html`<ul>${h.map(function (x, k) {
      /* a hypothesis row is [text, proof key or "", closed, text_cut, proof_polarity]; a registered disproof does not close it */
      var closed = !!x[2], proof = typeof x[1] === 'string' && Q.clean.KEY.test(x[1]) ? x[1] : '';
      return html`<li><div class="hy"><span class="dot${closed ? ' on' : ''}" role="img" aria-label="${closed ? 'closed' : 'open'}" title="${closed ? 'closed' : 'open'}"></span><b>H${k + 1}</b>${proof ? html` <a href="#${proof}">${x[4] === 1 ? 'disproof' : 'proof'} ${proof}</a>` : closed ? raw(' <span class="muted">closed by a further reduction</span>') : raw(' <span class="muted">open</span>')}</div><span class="st">${x[0]}</span>${x[3] ? raw('<span class="muted">The hypothesis is cut here. The reduction file at the pinned commit has all of it.</span>') : ''}${branch(t, ix, rk + '.H' + (k + 1), depth + 1, lazy, open)}</li>`; })}</ul>`;
  }
  function branch(t, ix, id, depth, lazy, open) {
    var reds = ix.kids[id]; if (!reds) return '';
    return html`<ul>${reds.map(function (rk) {
      var red = t[rk], h = Array.isArray(red.h) ? red.h : [], done = h.filter(function (x) { return x[2]; }).length, by = Array.isArray(red.c) ? red.c.filter(function (x) { return typeof x === 'string'; }) : [];
      var isOpen = own(open, rk) ? !!open[rk] : depth < 1, filled = !lazy || isOpen;
      return html`<li><details data-rk="${rk}" ${isOpen ? raw('open') : ''} ${filled ? '' : raw('data-lazy="1"')}><summary><b>${/R\d+$/.exec(rk)[0]}</b> ${red.t || 'Reduction'} <span class="muted">${done} of ${typeof red.n === 'number' ? red.n : h.length} closed${by.length ? ' · by @' + by.join(', @') : ''}</span></summary>${filled ? hyps(t, ix, rk, depth, lazy, open) : ''}</details></li>`; })}</ul>`;
  }
  function rootOf(rk) { var i = Q.loaded ? Q.rootByKey.get(rk) : undefined; return i === undefined ? null : Q.R[i]; }
  var rTree = Q.region('root', 'root-tree', ['tree'], function (rk) {
    var r = rootOf(rk); if (!r) return html``;
    var st = Q.treeState(r[RC.ID]);
    if (!st || st.state === 'loading') return html`<p class="muted">Loading the tree…</p>`;
    if (st.state === 'error') return html`<p class="note bad">The tree file did not load. <button class="small" data-act="retryTree" data-key="${rk}">Try again</button></p>`;
    if (st.state === 'missing') return html`<p class="muted">No tree data for this problem in this build.</p>`;
    var ix = treeIndex(st.t), lazy = ix.count > EAGER_TREE, open = Q.state.treeOpen[rk] || (Q.state.treeOpen[rk] = {});
    var top = branch(st.t, ix, r[RC.ID], 0, lazy, open);
    return html`${lazy ? html`<p class="note info">Showing the first level of ${Q.n(ix.count)} reductions. Open a branch to load more of the tree.</p>` : ''}${top || raw('<p class="muted">No reductions recorded.</p>')}`;
  });
  /* a branch of a large tree is built when it is first opened; which branches are open is remembered per problem */
  document.addEventListener('toggle', function (ev) {
    var d = ev.target; if (!d || d.tagName !== 'DETAILS' || !d.hasAttribute('data-rk')) return;
    var cur = Q.current(); if (!cur || cur.view !== 'root' || !d.closest('#root-tree')) return;
    var rk = d.getAttribute('data-rk'), open = Q.state.treeOpen[cur.arg] || (Q.state.treeOpen[cur.arg] = {});
    open[rk] = d.open;
    if (!d.open || !d.hasAttribute('data-lazy')) return;
    var r = rootOf(cur.arg), st = r && Q.treeState(r[RC.ID]); if (!st || st.state !== 'ok' || !own(st.t, rk)) return;
    d.removeAttribute('data-lazy');
    var depth = (rk.match(/\.R\d+/g) || []).length - 1;
    d.insertAdjacentHTML('beforeend', hyps(st.t, treeIndex(st.t), rk, depth, true, open).__raw);
  }, true);
  var rootRows = { key: '', E: null, rows: [] };
  function rowsOfRoot(rk) {
    if (rootRows.key === rk && rootRows.E === Q.E) return rootRows.rows;
    var i = Q.rootByKey.get(rk), rows = Q.E.filter(function (e) { return e[C.ROOT] === i; }).sort(function (a, b) { return a[C.DEPTH] - b[C.DEPTH] || (a[C.PID] < b[C.PID] ? -1 : a[C.PID] > b[C.PID] ? 1 : 0); });
    rootRows = { key: rk, E: Q.E, rows: rows };
    return rows;
  }
  var rProofs = Q.region('root', 'root-proofs', LIVE_LEVELS, function (rk) {
    if (!rootOf(rk)) return html``; var rows = rowsOfRoot(rk);
    return html`<table>${Q.ENTRY_HEAD}<tbody>${rows.slice(0, 300).map(function (e) { return Q.entryRow(Q.rowOf(e)); })}</tbody></table>`;
  });
  Q.titles.root = function (rk) { var r = rootOf(rk); return r ? r[RC.TITLE] : 'Problem'; };
  Q.views.root = function (rk) {
    if (!Q.loaded) return Q.indexWait('Problem');
    var r = rootOf(rk); if (!r) return html`<div class="stack"><h1 class="h-view">No such problem</h1><p class="dim">This address does not name a problem in this build. <a href="#problems">Back to problems</a></p></div>`;
    var st = rootStatus(r), n = rowsOfRoot(rk).length;
    return html`<div class="stack" style="gap:20px"><div class="row"><a href="#problems">Problems</a></div>
      <header class="stack" style="gap:10px"><div class="row"><span class="pill ${settled(st) ? 'open' : 'step'}">${st[1]}</span><span class="pill plain">${M.sources[r[RC.SRC]]}</span>${(r[RC.FIELDS] || []).map(function (f) { return html`<span class="pill plain">${M.fields[f]}</span>`; })}${r[RC.PRIZE] ? html`<span class="pill plain">Prize $${Q.n(r[RC.PRIZE])}, paid by its offerer</span>` : ''}</div>
        <h1 style="font-size:clamp(24px,3.4vw,36px)">${r[RC.TITLE]}</h1><p class="mono dim" style="overflow-wrap:anywhere">${r[RC.ID]}${Q.safeUrl(r[RC.URL]) ? html` · ${Q.ext(r[RC.URL], 'source page')}` : ''}</p>
        ${r[RC.REVIEW] === 'flagged' ? raw('<p class="note bad">An upstream reviewer flagged this formal statement: it does not say what the original problem says. Proofs below are valid for the statement as written.</p>') : ''}
        ${!r[RC.DIRECT] && r[RC.CLOSED] ? raw('<p class="note info">No single file proves this statement. Every hypothesis of at least one reduction has a registered proof, so the statement follows.</p>') : ''}</header>
      ${r[RC.REDS] ? html`<section class="panel"><div class="hd"><h2>Reduction tree</h2><span class="muted">${Q.n(r[RC.REDS])} ${Q.plural(r[RC.REDS], 'reduction', 'reductions')}. A green square means the hypothesis is closed.</span></div>${rTree.slot(rk, 'div', 'class="bd tree"')}</section>` : ''}
      <section class="panel"><div class="hd"><h2>Registered proofs</h2><span class="muted num">${Q.n(n)}</span></div>${rProofs.slot(rk, 'div', 'class="tablewrap"')}
        ${n > 300 ? html`<div class="pager"><span>Showing the first 300 of ${Q.n(n)}. Search the registry for the rest.</span></div>` : ''}</section></div>`;
  };
  Q.after.root = function (rk, fresh) { var r = rootOf(rk); if (r && r[RC.REDS]) Q.needTree(r[RC.ID], rk, fresh); };
  Q.act.retryTree = function (t) { var rk = t.getAttribute('data-key'), r = rootOf(rk); if (r) { Q.needTree(r[RC.ID], rk, true); Q.emit('tree'); } };

  /* ---------------- people, models, agents ---------------- */
  var agg = null;
  function aggregate() {
    if (agg && agg.E === Q.E) return agg;
    var P = new Map(), Mo = new Map(), A = new Map(), OPEN = M.outcomes.indexOf('open'), KN = M.outcomes.indexOf('known'), ST = M.outcomes.indexOf('step'), E = Q.E;
    for (var k = 0; k < E.length; k++) {
      var r = E[k];
      if (r[C.PER] >= 0) { var p = P.get(r[C.PER]); if (!p) P.set(r[C.PER], p = { i: r[C.PER], n: 0, open: 0, known: 0, step: 0, pts: 0, models: new Set(), last: 0 }); p.n++; p.pts += r[C.PTS]; if (r[C.OUT] === OPEN) p.open++; else if (r[C.OUT] === KN) p.known++; else if (r[C.OUT] === ST) p.step++; p.models.add(r[C.MOD]); if (r[C.TS] > p.last) p.last = r[C.TS]; }
      var m = Mo.get(r[C.MOD]); if (!m) Mo.set(r[C.MOD], m = { i: r[C.MOD], n: 0, open: 0, golf: [], people: new Set(), credited: 0 }); m.n++; if (r[C.OUT] === OPEN) m.open++; m.golf.push(r[C.GOLF]);
      if (r[C.PER] >= 0) { m.people.add(r[C.PER]); m.credited++; }        /* -1 is "no credit record", not a solver */
      A.set(r[C.AG], (A.get(r[C.AG]) || 0) + 1);
    }
    agg = { E: E, people: Array.from(P.values()).sort(function (a, b) { return b.pts - a.pts; }), byPerson: P, models: Array.from(Mo.values()).sort(function (a, b) { return b.n - a.n; }), agents: Array.from(A).sort(function (a, b) { return b[1] - a[1]; }) };
    agg.models.forEach(function (m2) { m2.golf.sort(function (a, b) { return a - b; }); m2.med = Q.median(m2.golf); m2.golf = null; });
    return agg;
  }
  var TABS = [['people', 'Solvers'], ['models', 'Models'], ['agents', 'Agents']];
  var peopleBody = Q.region('people', 'people-body', [], function () {
    var a = aggregate(), tab = Q.state.people.tab;
    if (tab === 'models') {
      var max = a.models.length ? a.models[0].n : 1, und = a.models.filter(function (m) { return M.models[m.i] === 'undeclared'; })[0] || { n: 0, credited: 0 };
      return html`<div class="tablewrap"><table><thead><tr><th>Model (self-declared)</th><th class="hide-s">Vendor</th><th class="r">Proofs</th><th class="r">Open solved</th><th class="r hide-s">Solvers</th><th class="r hide-s">Median length</th><th></th></tr></thead><tbody>
      ${a.models.slice(0, 40).map(function (m) { return html`<tr><td>${M.models[m.i]}</td><td class="hide-s">${M.model_vendor[m.i]}</td><td class="r">${Q.n(m.n)}</td><td class="r">${Q.n(m.open)}</td><td class="r hide-s">${Q.n(m.people.size)}</td><td class="r hide-s">${Q.n(m.med)}</td><td class="barcell"><span class="bar" style="width:${(100 * m.n / max).toFixed(1)}%" data-tip="${M.models[m.i]}: ${Q.n(m.n)} proofs"></span></td></tr>`; })}</tbody></table></div>
      <div class="pager"><span>Model names are what each solver wrote in the pull request. Nobody verifies them, and ${Q.n(und.credited)} credited proofs declare none${und.n > und.credited ? html` (${Q.n(und.n - und.credited)} more files have no credit record at all)` : ''}. Read this as a census, not a benchmark.</span></div>`;
    }
    if (tab === 'agents') return Q.barTable(a.agents.slice(0, 25).map(function (kv) { return [M.agents[kv[0]], kv[1]]; }), Q.E.length, 'Agent harness (self-declared)');
    return html`<div class="tablewrap"><table><thead><tr><th class="r">#</th><th>Solver</th><th class="r">Proofs</th><th class="r">Open solved</th><th class="r hide-s">Known</th><th class="r hide-s">Steps</th><th class="r">Upstream points</th><th class="r hide-s">Models used</th></tr></thead><tbody>
      ${a.people.slice(0, 200).map(function (p, k) { var h = Q.personHash(M.people[p.i]); return html`<tr class="link" data-go="${h}"><td class="r muted">${k + 1}</td><td><a class="t-title" href="#${h}">@${M.people[p.i]}</a></td><td class="r">${Q.n(p.n)}</td><td class="r">${Q.n(p.open)}</td><td class="r hide-s">${Q.n(p.known)}</td><td class="r hide-s">${Q.n(p.step)}</td><td class="r">${Q.n(p.pts)}</td><td class="r hide-s">${p.models.size}</td></tr>`; })}</tbody></table></div>
      <div class="pager"><span>Top ${Q.n(Math.min(200, a.people.length))} of ${Q.n(a.people.length)} credited solvers, ranked by Left to Solve points. Credit goes to the GitHub account that authored the merged pull request.</span></div>`;
  });
  Q.titles.people = function () { return 'People and models'; };
  Q.views.people = function () {
    if (!Q.loaded) return Q.indexWait('People and models');
    var tab = Q.state.people.tab;
    return html`<div class="stack"><div class="row" style="justify-content:space-between"><h1 class="h-view">People and models</h1>
      <div class="chips" role="group" aria-label="Table">${TABS.map(function (t) { return html`<button class="chip" data-act="peopleTab" data-t="${t[0]}" aria-pressed="${tab === t[0] ? 'true' : 'false'}">${t[1]}</button>`; })}</div></div>
      ${peopleBody.slot(undefined, 'section', 'class="panel"')}</div>`;
  };
  Q.act.peopleTab = function (t) {
    var tab = t.getAttribute('data-t'); if (!TABS.some(function (x) { return x[0] === tab; })) return;
    Q.state.people.tab = tab;
    document.querySelectorAll('[data-act=peopleTab]').forEach(function (b) { b.setAttribute('aria-pressed', b.getAttribute('data-t') === tab ? 'true' : 'false'); });
    Q.repaint('people-body');
  };
  function personIndex(handle) { var i = Q.loaded ? Q.personByHandle.get(String(handle).toLowerCase()) : undefined; return i === undefined ? -1 : i; }
  var personRows = { i: -2, E: null, rows: [] };
  function rowsOfPerson(i) {
    if (personRows.i === i && personRows.E === Q.E) return personRows.rows;
    var rows = Q.E.filter(function (e) { return e[C.PER] === i; }).sort(function (a, b) { return b[C.TS] - a[C.TS]; });
    personRows = { i: i, E: Q.E, rows: rows };
    return rows;
  }
  var pRows = Q.region('person', 'person-rows', LIVE_LEVELS, function (handle) {
    var i = personIndex(handle); if (i < 0) return html``;
    return html`<table><tbody>${rowsOfPerson(i).slice(0, 40).map(function (e) { return Q.entryRow(Q.rowOf(e)); })}</tbody></table>`;
  });
  Q.titles.person = function (handle) { var i = personIndex(handle); return i < 0 ? 'Solver' : '@' + M.people[i]; };
  Q.views.person = function (handle) {
    if (!Q.loaded) return Q.indexWait('Solver');
    var i = personIndex(handle), name = i < 0 ? '' : M.people[i], p = i < 0 ? null : aggregate().byPerson.get(i);
    if (!p) return html`<div class="stack"><h1 class="h-view">No such solver</h1><p class="dim">No credited solver has this handle in this build. <a href="#people">Back to people</a></p></div>`;
    var n = rowsOfPerson(i).length;
    return html`<div class="stack" style="gap:20px"><div class="row"><a href="#people">People</a></div>
      <header class="stack" style="gap:8px"><h1 style="font-size:clamp(24px,3.4vw,36px)">@${name}</h1><p class="dim">${Q.ext('https://github.com/' + encodeURIComponent(name), 'GitHub profile')} · models declared: ${Array.from(p.models).map(function (m) { return M.models[m]; }).join(', ')}</p></header>
      <div class="stats"><div><b>${Q.n(p.n)}</b><span>proofs registered</span></div><div><b>${Q.n(p.open)}</b><span>open problems solved</span></div><div><b>${Q.n(p.known)}</b><span>known results formalized</span></div><div><b>${Q.n(p.pts)}</b><span>upstream points</span></div></div>
      <section class="panel"><div class="hd"><h2>Latest proofs</h2><button class="small" data-act="personAll" data-handle="${name}">Open all ${Q.n(n)} in the registry</button></div>${pRows.slot(handle, 'div', 'class="tablewrap"')}</section></div>`;
  };
  Q.act.personAll = function (t) { var i = personIndex(t.getAttribute('data-handle')); if (i < 0) return; var s = Q.state.registry = Q.regDefaults(); s.person = i; Q.go('registry'); };

  /* ---------------- verification ---------------- */
  var vStats = Q.region('verify', 'v-stats', ['attestations', 'attfile', 'levels'], function () {
    var a = Q.attCounts();
    return html`<div><b>${Q.n(a.pass)}</b><span>QED runs passed</span></div><div><b>${Q.n(a.fail)}</b><span>QED runs failed</span></div><div><b>${a.medianWall ? a.medianWall.toFixed(0) + ' s' : '—'}</b><span>median wall time per passing run</span></div><div><b>${(a.cpu / 60).toFixed(0)} min</b><span>CPU spent on recorded runs</span></div>`;
  });
  var vLog = Q.region('verify', 'v-log', ['attestations'], function () {
    var L = Q.log, n = 0; Q.assur.liveRuns.forEach(function (l) { n += l.length; });
    return html`<dt>Log head</dt><dd class="mono">${typeof L.head === 'string' && L.head ? L.head : 'no records yet'}</dd><dt>Records</dt><dd class="num">${Q.n(+L.records || 0)} in the published log${n ? ', plus live records from the registry store' : ''}</dd><dt>Environment</dt><dd class="mono">${M.pins.lean} · Mathlib ${String(M.pins.mathlib || '').slice(0, 12)}</dd>`;
  });
  function titleOf(k) { var i = Q.loaded ? Q.byKey.get(k) : undefined; return i === undefined ? k : Q.E[i][C.TITLE]; }
  var vQueue = Q.region('verify', 'v-queue', ['requests', 'attestations', 'attfile', 'attshard', 'reachable', 'index'], function () {
    /* a request waits until a run newer than it is recorded; ids that are not entries of this build are not shown */
    var q = []; Q.live.reqIndex.forEach(function (e, k) { if (Q.loaded && !Q.byKey.has(k)) return; var a = Q.runsFor(k)[0]; if (!a || !a.at || !e.newest || a.at < e.newest) q.push([k, e.n, e.newest]); });
    q.sort(function (a, b) { return b[1] - a[1] || (a[2] < b[2] ? -1 : a[2] > b[2] ? 1 : 0); });
    var stale = Q.live.reachable === false ? 'The live store is not answering right now, so this list may be out of date.' : '';
    return html`<div class="hd"><h2>Re-verification queue</h2><span class="muted">${q.length ? Q.n(q.length) + ' waiting' : 'empty'}</span></div>
        ${q.length ? html`<div class="tablewrap"><table><thead><tr><th>Entry</th><th>Proof</th><th class="r">Requests</th></tr></thead><tbody>${q.slice(0, 50).map(function (x) { return html`<tr class="link" data-go="${x[0]}"><td class="mono"><a href="#${x[0]}">${x[0]}</a></td><td>${titleOf(x[0])}</td><td class="r">${Q.n(x[1])}</td></tr>`; })}</tbody></table></div>
          ${q.length > 50 || stale ? html`<div class="pager"><span>${q.length > 50 ? 'Showing 50 of ' + Q.n(q.length) + ', most requested first. ' : ''}${stale}</span></div>` : ''}`
          : html`<div class="bd"><p class="dim">Nobody is waiting. Open any entry and choose Request re-verification to add it. ${stale}</p></div>`}`;
  });
  var vRuns = Q.region('verify', 'v-runs', ['attestations', 'attfile', 'index'], function () {
    var att = Q.runs(), total = Q.attCounts().runs, f = Q.assur.file.state;
    return html`<div class="hd"><h2>Recorded runs</h2><span class="muted num">${Q.n(Math.max(total, att.length))}</span></div>
        ${att.length ? html`<div class="tablewrap"><table><thead><tr><th>Entry</th>${Q.ATT_HEAD}</tr></thead><tbody>${att.slice(0, 200).map(function (a) {
          return html`<tr class="link" data-go="${a.entry}"><td><a class="t-title" href="#${a.entry}">${titleOf(a.entry)}</a><span class="t-sub">${a.entry}</span></td>${Q.attCells(a)}</tr>`; })}</tbody></table></div>` : ''}
        ${f === 'error' ? raw('<div class="bd"><p class="note bad">The file of published runs did not load. <button class="small" data-act="retryAttFile">Try again</button></p></div>')
          : f === 'loading' || f === 'idle' ? raw('<div class="bd"><p class="muted">Loading the published runs…</p></div>')
          : !att.length ? raw('<div class="bd"><p class="dim">No QED run has been recorded yet.</p></div>')
          : total > Math.min(att.length, 200) ? html`<div class="pager"><span>Showing the newest ${Q.n(Math.min(att.length, 200))} of ${Q.n(total)} runs. The log file holds every record.</span></div>` : ''}`;
  });
  Q.act.retryAttFile = function () { Q.needAttFile(true); Q.emit('attfile'); };
  Q.titles.verify = function () { return 'Verification'; };
  Q.views.verify = function () {
    return html`<div class="stack" style="gap:22px">
      <section class="stack" style="gap:12px"><h1 class="h-view">Verification</h1>
        <p class="env"><b>Method.</b> <i>A submission's source is elaborated once, in a sandbox with no network and no privileges. A second process, which never reads that source, loads the compiled result and reports the axioms it rests on and whether its statement is the registered one. A third replays it through the kernel.</i><span class="qed-end" aria-hidden="true"></span></p></section>
      ${vStats.slot(undefined, 'div', 'class="stats"')}
      <div class="grid g2">
        <section class="panel"><div class="hd"><h2>The five stages</h2><span class="muted">qed verify</span></div><div class="ladder">
          <div class="rung"><span class="lv">1</span><div><b>Lint.</b> No Lean process yet. Rejects <code>sorry</code>, new axioms, <code>native_decide</code>, syntax extensions, code run at elaboration time and options outside an allow-list. The same policy file runs in your browser on the Submit page.</div><span class="st dim">A0</span></div>
          <div class="rung"><span class="lv">2</span><div><b>Statement.</b> The registered statement is compiled from the registry's copy, never from the submission.</div><span class="st dim"></span></div>
          <div class="rung"><span class="lv">3</span><div><b>Compile.</b> The proof is compiled against it as user <code>nobody</code>, in an empty network namespace, with a time limit.</div><span class="st dim"></span></div>
          <div class="rung"><span class="lv">4</span><div><b>Audit.</b> A fresh process compares the proved type with the registered one on elaborated terms, so shadowing a name or restating a weaker claim fails, and lists every axiom. Only <code>propext</code>, <code>Classical.choice</code> and <code>Quot.sound</code> pass.</div><span class="st dim">A2</span></div>
          <div class="rung"><span class="lv">5</span><div><b>Replay.</b> <code>leanchecker</code> re-checks the compiled declarations in the kernel.</div><span class="st dim">A3</span></div>
        </div></section>
        <section class="panel"><div class="hd"><h2>What a record proves</h2></div><div class="bd stack prose">
          <p>Each run writes an attestation: digests of the proof and statement, the toolchain and every dependency revision, the verifier's own digest, the result, and resource use. It is sealed with its SHA-256.</p>
          <p>Records go into an append-only log in which each one names the digest of the one before. Rewriting an old result changes every later digest.</p>
          ${vLog.slot(undefined, 'dl', 'class="kv"')}
          <p class="note">A pass means the Lean kernel accepted a proof of the registered statement in this environment. It does not mean the statement says what the informal problem says. That is a human question, tracked separately on every entry.</p></div></section>
      </div>
      ${vQueue.slot(undefined, 'section', 'class="panel"')}
      ${vRuns.slot(undefined, 'section', 'class="panel"')}</div>`;
  };
  Q.after.verify = function (arg, fresh) { Q.needAttFile(fresh); };

  /* ---------------- submit ---------------- */
  var draft = { title: '', url: '', agent: '', model: '', licence: 'Apache-2.0', statement: '', proof: '', mode: 'public' }, check = null;
  var DRAFT_MAX = { title: 200, url: 300, agent: 60, model: 80, statement: 400000, proof: 2200000 };
  try { var saved = JSON.parse(localStorage.getItem('qed-draft') || 'null'); if (saved && typeof saved === 'object') Object.keys(draft).forEach(function (k) { if (typeof saved[k] === 'string') draft[k] = saved[k]; }); } catch (e) { /* no storage */ }
  if (Q.LICENCES.indexOf(draft.licence) < 0) draft.licence = 'Apache-2.0';
  if (draft.mode !== 'sealed') draft.mode = 'public';
  function saveDraft() { try { localStorage.setItem('qed-draft', JSON.stringify(draft)); } catch (e) { /* no storage */ } }
  var checkSeq = 0;
  /* What the verifier's lint will say about a statement sent with a proof (qedlib/verify.py statement_lint): the proof
     rules minus policy.statement_allow (a statement is written with `sorry`), plus the statement size limit. */
  function statementFindings(text) {
    var L = Q.lint(text), P = Q.policy || {}; if (L.unavailable) return [];
    var allow = Array.isArray(P.statement_allow) ? P.statement_allow : ['sorry'], lim = P.limits || {};
    var f = L.findings.filter(function (x) { return allow.indexOf(x.rule) < 0 && x.rule !== 'size'; });
    if (lim.statement_bytes && L.bytes > lim.statement_bytes) f.push({ rule: 'size', why: 'statement larger than ' + lim.statement_bytes + ' bytes', line: 0 });
    return f.sort(function (a, b) { return a.line - b.line; });
  }
  function runCheck() {
    var n = ++checkSeq, statement = draft.statement, proof = draft.proof, L = proof.trim() ? Q.lint(proof) : null, S = statement.trim() ? statementFindings(statement) : [];
    return Promise.all([Q.sha256(statement), Q.sha256(proof)]).then(function (h) {
      if (n !== checkSeq) return;
      check = { lint: L, stmt: S, ssha: h[0], psha: h[1], proof: proof, statement: statement }; Q.emit('check');
    });
  }
  var subCheck = Q.region('submit', 'sub-check', ['check', 'index'], function () {
    if (!draft.proof.trim()) return html`<p class="dim">Paste a proof to see the lint verdict and its content address. Nothing leaves your browser until you submit.</p>`;
    var L = check && check.lint; if (!L) return html`<p class="muted">Checking…</p>`;
    var findings = L.findings.slice().sort(function (a, b) { return a.line - b.line; }), dupKey = check.psha ? 'p-' + check.psha.slice(0, 12) : '', dup = Q.loaded && dupKey && Q.byKey.has(dupKey);
    return html`<dl class="kv"><dt>Lint</dt><dd>${L.unavailable ? raw('<span class="wait">Not run</span>: the lint policy did not load') : L.ok ? html`<span class="ok">Clean</span> under ${M.policy}` : html`<span class="no">${findings.length} ${Q.plural(findings.length, 'finding', 'findings')}</span>`}</dd>
      ${findings.map(function (f) { return html`<dt class="mono">${f.line ? 'line ' + f.line : 'file'}</dt><dd><code>${f.rule}</code> ${f.why}</dd>`; })}
      ${(check.stmt || []).length ? html`<dt>Statement</dt><dd><span class="no">${check.stmt.length} ${Q.plural(check.stmt.length, 'finding', 'findings')}</span> in Statement.lean</dd>${check.stmt.map(function (f) { return html`<dt class="mono">${f.line ? 'line ' + f.line : 'file'}</dt><dd><code>${f.rule}</code> ${f.why}</dd>`; })}` : ''}
      <dt>Entry id</dt><dd class="mono">${dupKey || 'unavailable in this browser'}</dd>
      <dt>Statement id</dt><dd class="mono">${draft.statement.trim() && check.ssha ? 's-' + check.ssha.slice(0, 12) : 'no statement yet'}</dd>
      <dt>Size</dt><dd class="num">${Q.bytes(L.bytes)} · ${Q.n(L.lines)} lines · length ${Q.n(L.golf)}</dd>
      <dt>Imports</dt><dd class="mono">${(L.imports || []).join(', ') || 'none'}</dd></dl>
      ${dup ? html`<p class="note">This exact file is already registered as <a href="#${dupKey}">${dupKey}</a>.</p>` : ''}`;
  });
  /* CORR-22: a revealed claim is checked against the file it points to; the result is shown, not the claim's own word */
  var claimChecks = Object.create(null), claimChain = Promise.resolve();
  function claimCheckId(u, cid, c) { return u + '|' + cid + '|' + c.sid + '|' + c.salt; }
  function checkClaims() {
    var todo = [];
    Object.keys(Q.live.claims).forEach(function (u) { var it = Q.live.claims[u]; Object.keys(it).forEach(function (cid) { var c = it[cid]; if (c.revealed && !claimChecks[claimCheckId(u, cid, c)]) todo.push([u, cid, c]); }); });
    todo.slice(0, 100).forEach(function (x) {
      var id = claimCheckId(x[0], x[1], x[2]), c = x[2]; claimChecks[id] = 'checking';
      claimChain = claimChain.then(function () { return Q.getDoc('submissions/' + x[0] + '/files/' + c.sid); }).then(function (s) {
        var d = s && s.exists ? s.data() : null;
        if (!d || typeof d.statement !== 'string' || typeof d.proof !== 'string') { claimChecks[id] = 'unreadable'; return null; }
        return Promise.all([Q.sha256(d.statement), Q.sha256(d.proof)]).then(function (h) { return Promise.all([Q.sha256(c.salt + '\n' + h[0] + '\n' + h[1]), Q.submissionId(h[0], h[1])]); })
          .then(function (r) { claimChecks[id] = r[0] && r[0] === c.commit && r[1] === c.sid ? 'match' : r[0] ? 'mismatch' : 'unreadable'; });
      }).catch(function () { delete claimChecks[id]; }).then(function () { Q.emit('claimcheck'); });
    });
  }
  Q.on('claims', function () { var cur = Q.current(); if (cur && cur.view === 'submit') setTimeout(checkClaims, 0); });
  function verdictHtml(s) {
    var v = Q.verdictFor(s); if (!v) return raw('<span class="wait">Queued</span>');
    if (v.result === 'pass') return html`<span class="ok">Pass ${v.level}</span>`;
    if (v.result === 'fail') return html`<span class="no">Fail</span> ${v.reason}`;
    return html`<span class="wait">${{ fault: 'Runner fault', skipped: 'Skipped', running: 'Running' }[v.result]}</span> ${v.reason}`;
  }
  var subLists = Q.region('submit', 'sub-lists', ['submissions', 'verdicts', 'claims', 'caps', 'claimcheck'], function () {
    var subs = [], claims = [], me = Q.cap.uid, byAt = function (a, b) { return a.at < b.at ? 1 : a.at > b.at ? -1 : 0; };
    /* id and author come from the document path and the item key, after the item's own fields, so an item cannot name them */
    Object.keys(Q.live.submissions).forEach(function (u) { var it = Q.live.submissions[u]; Object.keys(it).forEach(function (id) { subs.push(Object.assign({}, it[id], { id: id, u: u })); }); });
    Object.keys(Q.live.claims).forEach(function (u) { var it = Q.live.claims[u]; Object.keys(it).forEach(function (id) { claims.push(Object.assign({}, it[id], { id: id, u: u })); }); });
    subs.sort(byAt); claims.sort(byAt);
    var claimState = function (c) {
      if (!c.revealed) return html`Sealed`;
      var r = claimChecks[claimCheckId(c.u, c.id, c)];
      if (r === 'match') return html`<span class="ok">Revealed</span> as ${c.sid}. The revealed files hash to this commitment.`;
      if (r === 'mismatch') return html`<span class="no">Reveal does not match its commitment</span> (${c.sid})`;
      if (r === 'unreadable') return html`<span class="wait">Revealed</span> as ${c.sid}. The revealed files could not be read, so the hash is unchecked.`;
      return html`<span class="wait">Revealed</span> as ${c.sid}. Checking the hash…`;
    };
    return html`<section class="panel"><div class="hd"><h2>Submissions</h2><span class="muted num">${Q.n(subs.length)}</span></div>
        ${subs.length ? html`<div class="tablewrap"><table><thead><tr><th>Submission</th><th>By</th><th>Lint</th><th>Verdict</th><th class="r">Sent</th></tr></thead><tbody>${subs.slice(0, 100).map(function (s) { return html`<tr><td><span class="t-title">${s.title || 'Untitled'}</span><span class="t-sub">${s.id}${s.licence ? ' · ' + s.licence : ''}${s.claim ? ' · reveals claim ' + s.claim : ''}</span></td><td>${s.u === me ? 'You' : 'A contributor'}</td><td>${s.lint_ok ? raw('<span class="ok">Clean</span>') : raw('<span class="no">Findings</span>')}</td><td>${verdictHtml(s)}</td><td class="r">${Q.iso(s.at)}</td></tr>`; })}</tbody></table></div>${subs.length > 100 ? html`<div class="pager"><span>Showing the newest 100 of ${Q.n(subs.length)}.</span></div>` : ''}` : html`<div class="bd"><p class="dim">No submissions yet. The verifier picks up queued submissions on its next run and writes a verdict here.</p></div>`}</section>
      <section class="panel"><div class="hd"><h2>Sealed priority claims</h2><span class="muted num">${Q.n(claims.length)}</span></div>
        ${claims.length ? html`<div class="tablewrap"><table><thead><tr><th>Commitment (SHA-256)</th><th>By</th><th>State</th><th class="r">Claimed at, their clock</th><th></th></tr></thead><tbody>${claims.slice(0, 100).map(function (c) { return html`<tr><td class="mono" style="overflow-wrap:anywhere">${c.commit}</td><td>${c.u === me ? 'You' : 'A contributor'}</td><td>${claimState(c)}</td><td class="r">${Q.iso(c.at)}</td><td>${c.u === me && !c.revealed ? html`<button class="small" data-act="reveal" data-id="${c.id}">Reveal and submit</button>` : ''}</td></tr>`; })}</tbody></table></div>${claims.length > 100 ? html`<div class="pager"><span>Showing the newest 100 of ${Q.n(claims.length)}.</span></div>` : ''}` : html`<div class="bd"><p class="dim">A sealed claim publishes only a hash of your statement and proof. The text stays in your private space until you reveal it, and anyone can then recompute the hash. The time shown is your browser's; the registry store's own write time is the one that counts in a dispute.</p></div>`}</section>`;
  });
  var subHint = Q.region('submit', 'sub-hint', ['caps'], function () { return html`${Q.canWriteHint()}`; }, { hideEmpty: true });
  Q.titles.submit = function () { return 'Submit a proof'; };
  Q.views.submit = function () {
    /* a newline directly after <textarea> is dropped by the parser, so one is written first: a draft that starts with a blank line keeps it */
    return html`<div class="stack" style="gap:20px">
      <section class="stack" style="gap:10px"><h1 class="h-view">Submit a proof</h1><p class="prose dim">A submission is a statement file and a proof file. The proof imports the statement as <code>QedStatement</code> and proves <code>QED.solution</code> (or <code>QED.disproof</code> for its negation). The verifier compares the proved type with <code>QED.Statement.main</code>.</p>
        ${subHint.slot(undefined, 'p', 'class="note"')}</section>
      <form class="grid g2" data-submit="submitProof" novalidate>
        <div class="stack">
          <div class="grid gh"><label for="s-title">Title<input id="s-title" type="text" maxlength="200" data-in="draft" data-d="title" value="${draft.title}" placeholder="What is proved, in a line"></label>
            <label for="s-url">Source page (https)<input id="s-url" type="url" maxlength="300" data-in="draft" data-d="url" value="${draft.url}" placeholder="https://"></label></div>
          <label for="s-statement">Statement.lean<textarea id="s-statement" data-in="draft" data-d="statement" spellcheck="false" placeholder="import Mathlib&#10;namespace QED.Statement&#10;theorem main : ∀ n : ℕ, n + 0 = n := by sorry&#10;end QED.Statement">
${draft.statement}</textarea></label>
          <label for="s-proof">Proof.lean<textarea id="s-proof" data-in="draft" data-d="proof" spellcheck="false" style="min-height:230px" placeholder="import QedStatement&#10;theorem QED.solution : type_of% @QED.Statement.main := by&#10;  intro n; simp">
${draft.proof}</textarea></label>
        </div>
        <div class="stack">
          <section class="panel"><div class="hd"><h2>Before you send</h2></div>${subCheck.slot(undefined, 'div', 'class="bd" aria-live="polite"')}</section>
          <div class="grid gh"><label for="s-agent">Agent (if any)<input id="s-agent" type="text" maxlength="60" data-in="draft" data-d="agent" value="${draft.agent}" placeholder="manual"></label>
            <label for="s-model">Model (if any)<input id="s-model" type="text" maxlength="80" data-in="draft" data-d="model" value="${draft.model}" placeholder="none"></label></div>
          <label for="s-licence">Licence<select id="s-licence" data-ch="draft" data-d="licence">${Q.options(Q.LICENCES.map(function (l) { return [l, l]; }), draft.licence)}</select></label>
          <label for="s-mode">What to do<select id="s-mode" data-ch="draft" data-d="mode">${Q.options([['public', 'Publish and queue for verification'], ['sealed', 'Seal a priority claim (publish only a hash)']], draft.mode)}</select></label>
          <div class="row"><button class="primary" type="submit">Send</button><span class="muted">Public submissions are readable by everyone who can open this page.</span></div>
          <p class="no" id="sub-form-err" hidden></p>
        </div>
      </form>
      ${subLists.slot(undefined, 'div', 'class="stack" style="gap:20px"')}</div>`;
  };
  Q.after.submit = function () { if (draft.proof.trim() && (!check || check.proof !== draft.proof || check.statement !== draft.statement)) runCheck(); checkClaims(); };
  var draftTimer;
  function draftSet(el) {
    var k = el.getAttribute('data-d'); if (!own(draft, k)) return false;
    var v = String(el.value); if (own(DRAFT_MAX, k) && v.length > DRAFT_MAX[k]) v = v.slice(0, DRAFT_MAX[k]);
    if (k === 'licence' && Q.LICENCES.indexOf(v) < 0) return false;
    if (k === 'mode' && v !== 'public' && v !== 'sealed') return false;
    draft[k] = v; saveDraft(); return true;
  }
  Q.onInput.draft = function (el) {
    if (!draftSet(el)) return;
    Q.clearFieldError(el); var fe = document.getElementById('sub-form-err'); if (fe && !fe.hidden) { fe.hidden = true; fe.textContent = ''; }
    var k = el.getAttribute('data-d');
    if (k === 'proof' || k === 'statement') { clearTimeout(draftTimer); draftTimer = setTimeout(runCheck, 250); if (k === 'proof' && !draft.proof.trim()) { check = null; Q.emit('check'); } }
  };
  Q.onChange.draft = function (el) { draftSet(el); };
  function submissionItem(d, h, L, extra) {
    return Object.assign({ title: d.title.slice(0, 200), url: Q.safeUrl(d.url.slice(0, 300)), agent: d.agent.slice(0, 60), model: d.model.slice(0, 80), licence: Q.LICENCES.indexOf(d.licence) >= 0 ? d.licence : 'Apache-2.0',
      ssha: h[0], psha: h[1], bytes: L.bytes, lint_ok: L.ok === true, at: new Date().toISOString(), status: 'queued' }, extra || {});
  }
  /* files first, then the list item: an item never points at text that is not there */
  function sendSubmission(d, extra) {
    return Promise.all([Q.sha256(d.statement), Q.sha256(d.proof)]).then(function (h) {
      return Q.submissionId(h[0], h[1]).then(function (sid) {
        if (!sid) throw { code: 'no_store', message: 'This browser cannot compute SHA-256 here.' };
        var item = submissionItem(d, h, Q.lint(d.proof), extra);
        return Q.setDoc(function () { return 'submissions/' + Q.cap.uid + '/files/' + sid; }, { statement: d.statement, proof: d.proof }, 'Live features need you to be signed in to Claude.')
          .then(function () { return Q.putOwn('submissions', sid, item); }).then(function () { Q.localPut('submissions', sid, item); return sid; });
      });
    });
  }
  Q.act.submitProof = function (form) {
    var d = Object.assign({}, draft), btn = form.querySelector('[type=submit]'), err = function (m) { Q.formError('sub-form-err', m); };
    var sEl = document.getElementById('s-statement'), pEl = document.getElementById('s-proof');
    if (!d.statement.trim()) { Q.fieldError(sEl, 'Paste the statement file.'); return; }
    if (!d.proof.trim()) { Q.fieldError(pEl, 'Paste the proof file.'); return; }
    if (d.url.trim() && !Q.safeUrl(d.url.trim())) { Q.fieldError(document.getElementById('s-url'), 'Use an https:// address, or leave this empty.'); return; }
    d.url = d.url.trim();
    if (new TextEncoder().encode(d.statement + d.proof).length > 180000) { err('Statement and proof together must stay under 180 kB on this host.'); return; }
    Q.once('submit', btn, function () {
      return Q.ready.then(function () {
        var block = Q.writeBlock(); if (block) { err(block); return null; }
        if (!(window.crypto && crypto.subtle)) { err('This browser cannot compute SHA-256 here.'); return null; }
        if (d.mode === 'sealed') {
          var salt = Array.prototype.map.call(crypto.getRandomValues(new Uint8Array(16)), function (b) { return ('0' + b.toString(16)).slice(-2); }).join('');
          return Promise.all([Q.sha256(d.statement), Q.sha256(d.proof)]).then(function (h) { return Q.sha256(salt + '\n' + h[0] + '\n' + h[1]); }).then(function (commit) {
            var cid = 'c-' + commit.slice(0, 12), now = new Date().toISOString(), claim = { commit: commit, at: now, revealed: false };
            return Q.setDoc(function () { return 'data/users/' + Q.cap.uid + '/profile/sealed/' + cid; }, { salt: salt, title: d.title, url: d.url, agent: d.agent, model: d.model, licence: d.licence, statement: d.statement, proof: d.proof, at: now })
              .then(function () { return Q.putOwn('claims', cid, claim); }).then(function () { Q.localPut('claims', cid, claim); });
          }).then(function () { err(''); Q.toast('Claim sealed. Only its hash is public.'); });
        }
        if (Q.lint(d.proof).ok === false) { err('Fix the lint findings first. The verifier would reject this file.'); return null; }
        if (statementFindings(d.statement).length) { err('Fix the lint findings in the statement first. The verifier would stop before it runs Lean.'); return null; }
        return sendSubmission(d).then(function (sid) { err(''); Q.toast('Submitted as ' + sid + ' and queued'); });
      }).catch(function (e) { err(Q.writeError(e)); });
    });
  };
  Q.act.reveal = function (t) {
    var cid = t.getAttribute('data-id'), uid = Q.cap.uid, claim = uid && Q.live.claims[uid] ? Q.live.claims[uid][cid] : null; if (!claim) return;
    Q.once('reveal:' + cid, t, function () {
      return Q.getDoc('data/users/' + uid + '/profile/sealed/' + cid).then(function (s) {
        var d = s.exists ? s.data() : null;
        if (!d || typeof d.statement !== 'string' || typeof d.proof !== 'string' || typeof d.salt !== 'string') throw { code: 'no_store', message: 'The sealed text is not in your private space on this account.' };
        var str = function (v, dflt) { return typeof v === 'string' ? v : dflt; };
        return sendSubmission({ title: str(d.title, ''), url: str(d.url, ''), agent: str(d.agent, ''), model: str(d.model, ''), licence: str(d.licence, 'Apache-2.0'), statement: d.statement, proof: d.proof }, { claim: cid })
          .then(function (sid) { var next = { commit: claim.commit, at: claim.at, revealed: true, sid: sid, salt: d.salt, revealed_at: new Date().toISOString() }; return Q.putOwn('claims', cid, next).then(function () { Q.localPut('claims', cid, next); }); });
      }).then(function () { Q.toast('Revealed and queued for verification'); }, function (e) { Q.fail(Q.writeError(e)); });
    });
  };

  /* ---------------- plans ---------------- */
  /* [waitlist id or '' , name, price, pitch, features, join button] */
  var PLANS = [
    ['', 'Public', '$0', 'The registry itself. Lean decides what counts, and that never costs anything.', ['Browse, search, cite and export every entry', 'Read API and attestation log', 'Submit public proofs: standard queue, 30 CPU-minutes per check', 'A2 and A3 verification of public entries'], ''],
    ['Credits', 'Credits', 'from $0.25 a check', 'Pay for compute when you want it now, or want more of it.', ['Priority queue: a verdict in minutes', '$0.25 covers 10 CPU-minutes, then $0.02 a minute', 'Re-check any public entry on a toolchain you choose; the result becomes a public record', 'Gold certificate, A4 with independent kernels: $5'], 'Join the Credits list'],
    ['Pro', 'Pro', '$20 a month', 'For people and small teams who publish proofs regularly.', ['200 priority checks a month', 'Sealed verification: a private run with a timestamped certificate, published when you reveal', 'Every entry of yours re-verified on each Lean release, with an alert when one breaks', 'Private namespace, webhooks, CI action'], 'Join the Pro list'],
    ['Lab', 'Lab', 'from $2,000 a month', 'For AI labs and formalization groups running proofs at volume.', ['100,000 checks a month on dedicated runners', 'Bulk and streaming API', 'Corpus snapshots with provenance and licences, for training and evaluation', 'Uptime commitment, single sign-on, audit export'], 'Join the Lab list'],
    ['Judge', 'Judge', '5% of the prize', 'A neutral referee for bounties and prize problems.', ['QED hosts the exact Lean statement before the contest opens', 'Every claim gets an A4 run in an isolated runner', 'A release certificate the sponsor can pay against', 'Minimum fee $50; QED never holds the prize money'], 'Join the Judge list'],
    ['Sponsor', 'Sponsors and runners', 'Support', 'Fund re-verification sweeps of the public registry, or lend runners that execute only the published verifier.', ['A sweep of the whole registry on a new Lean release, credited to you', 'Donated runners add independent records to the log', 'Sponsorship buys no say over any verdict'], 'Offer support']
  ];
  var wlPart = {};
  PLANS.forEach(function (p) {
    if (!p[0]) return;
    wlPart[p[0]] = Q.region('plans', 'wl-' + p[0], ['waitlist', 'caps'], function () {
      var at = own(Q.live.waitlist, p[0]) ? Q.live.waitlist[p[0]] : '';
      if (!at) return html`<button data-act="waitlist" data-plan="${p[0]}">${p[5]}</button>`;
      return html`<button disabled>On the ${p[0]} list</button><span class="muted">${at.length > 1 ? 'Joined ' + Q.iso(at) + '. ' : ''}The registry's owner can see that your Claude account joined, and when. Nothing is charged. <button class="quiet small" data-act="waitlistLeave" data-plan="${p[0]}">Leave the ${p[0]} list</button></span>`;
    });
  });
  var plansHint = Q.region('plans', 'plans-hint', ['caps'], function () { var c = Q.cap; return html`${c.settled && (!c.db || !c.uid) ? 'Open this page signed in to Claude to join a list.' : c.settled && c.canWrite === false ? Q.canWriteHint() : ''}`; }, { hideEmpty: true });
  var plansCost = Q.region('plans', 'plans-cost', ['attestations', 'attfile'], function () {
    var a = Q.attCounts();
    return html`${a.pass && a.medianWall ? 'In the recorded runs, a small Mathlib proof took a median of ' + a.medianWall.toFixed(0) + ' seconds of wall time on a 2-core sandbox, most of it loading Mathlib once per stage (statement, proof, audit, replay). A warm worker that keeps Mathlib mapped removes most of that.' : 'Run times will appear here once the verifier has recorded runs.'}`;
  });
  Q.titles.plans = function () { return 'Plans'; };
  Q.views.plans = function () {
    return html`<div class="stack" style="gap:20px">
      <section class="stack" style="gap:10px"><h1 class="h-view">Plans</h1><p class="env"><b>Principle.</b> <i>Truth is free and compute is not. Nobody pays for a proof to count. People pay for a faster check, a stronger check, a private check, or a check that keeps being repeated.</i><span class="qed-end" aria-hidden="true"></span></p>
        <p class="note">These are planned prices. Billing is not connected and nothing here can be bought yet. Joining a list records your interest for the owner of this registry.</p></section>
      <div class="grid g3">${PLANS.map(function (p) { return html`<section class="panel plan"><span class="eyebrow">${p[1]}</span><span class="price">${p[2]}</span><p class="dim">${p[3]}</p><ul>${p[4].map(function (li) { return html`<li>${li}</li>`; })}</ul><span class="grow"></span>${p[0] ? wlPart[p[0]].slot(undefined, 'div', 'class="stack" style="gap:6px"') : raw('<a class="btn" href="#submit">Submit a proof</a>')}</section>`; })}</div>
      ${plansHint.slot(undefined, 'p', 'class="note"')}
      <section class="panel"><div class="hd"><h2>What a check costs to run</h2></div><div class="bd prose stack">${plansCost.slot(undefined, 'p')}
        <p>The prices above assume commodity runner time at about a cent a core-minute and leave room for storage, the queue and support. They are a starting proposal, not a tested price list.</p></div></section></div>`;
  };
  function waitlist(t, on) {
    var plan = t.getAttribute('data-plan');
    Q.once('waitlist:' + plan, t, function () {
      return Q.setWaitlist(plan, on).then(function () { Q.flush(); Q.toast(on ? 'You are on the ' + plan + ' list' : 'You left the ' + plan + ' list'); }, function (e) { Q.fail(Q.writeError(e)); });
    });
  }
  Q.act.waitlist = function (t) { waitlist(t, true); };
  Q.act.waitlistLeave = function (t) { waitlist(t, false); };

  /* ---------------- API ---------------- */
  Q.titles.api = function () { return 'API and data'; };
  Q.views.api = function () {
    var ex = Q.example, shown = ex, cut = false, MF = Q.manifest, F = MF.files, D = MF.detail.names, T = MF.tree.names, att = Object.keys(MF.att || {}).sort(), lim = M.limits || {};
    if (ex && typeof ex.log_tail === 'string' && ex.log_tail.length > 160) { shown = Object.assign({}, ex, { log_tail: ex.log_tail.slice(0, 120) + '…' }); cut = true; }
    return html`<div class="stack" style="gap:20px"><section class="stack" style="gap:10px"><h1 class="h-view">API and data</h1><p class="prose dim">The registry is a set of static JSON files plus an attestation log. Everything this site shows is computed from them in your browser, so any mirror serves the same API. On this host the files are readable by anyone who can open the page; a public HTTPS endpoint comes with the portable deployment.</p></section>
      <section class="panel"><div class="hd"><h2>Files</h2><span class="muted">relative to the site root, build ${MF.build || ''}</span></div><div class="tablewrap"><table><thead><tr><th>Path</th><th>Holds</th></tr></thead><tbody>
        <tr><td class="mono">data/manifest.json</td><td>The path of every data file of this build. A file name carries the first eight hex digits of the file's SHA-256, so a name never changes its content. Read this file first.</td></tr>
        <tr><td class="mono">data/meta.json</td><td>Pins (Lean, Mathlib, formal-conjectures, upstream commit), counts, and the dictionaries the row files index into.</td></tr>
        <tr><td class="mono">${F.entries}</td><td>One row per proof: <span class="mono">${(M.columns || []).join(', ')}</span>.</td></tr>
        <tr><td class="mono">${F.roots}</td><td>One row per problem: <span class="mono">${(M.root_columns || []).join(', ')}</span>.</td></tr>
        <tr><td class="mono">${D[0]} … (${Q.n(D.length)} files)</td><td>Per-entry detail keyed by entry id: full SHA-256, statement text, proof source (files up to ${Q.bytes(lim.source_bytes || 6000)}) or closing lines, lint findings, tactic counts, raw agent and model strings, and the entry's own index row. Shard = first byte of the proof digest.</td></tr>
        <tr><td class="mono">${T[0]} … (${Q.n(T.length)} files)</td><td>Reduction trees keyed by problem id: each reduction's hypotheses, their statements, the proof that closes each, and whether it is closed. A tree over ${Q.bytes(lim.big_tree_bytes || 150000)} has its own file under <span class="mono">data/t/big/</span>.</td></tr>
        ${F.levels ? html`<tr><td class="mono">${F.levels}</td><td>The best passing QED level of every entry that has one.</td></tr>` : ''}
        ${att.length ? html`<tr><td class="mono">${MF.att[att[0]]} … (${Q.n(att.length)} files)</td><td>Summaries of the QED runs of each entry, by the first byte of the entry id. Only shards that have runs exist.</td></tr>` : ''}
        ${F.attestations ? html`<tr><td class="mono">${F.attestations}</td><td>Totals, the newest 500 run summaries, and the head of the hash-chained log.</td></tr>` : ''}
        ${F.log ? html`<tr><td class="mono">${F.log}</td><td>The attestation log itself, one JSON record per line, each naming the digest of the one before.</td></tr>` : ''}</tbody></table></div></section>
      <div class="grid gh">
        <section class="panel"><div class="hd"><h2>Command line</h2><button class="small" data-act="copy" data-from="api-cli">Copy</button></div><div class="bd"><pre class="lean wrapcode" id="api-cli">python3 -I tools/qed.py lint Proof.lean
python3 -I tools/qed.py hash Proof.lean
python3 -I tools/qed.py verify --env qed-env \\
  --statement Statement.lean --proof Proof.lean --out attestation.json
python3 -I tools/qed.py verify-l2s --env qed-env \\
  --repo open-math-agents --ids-file ids.txt --log log.jsonl
python3 -I tools/qed.py log-verify log.jsonl</pre></div></section>
        <section class="panel"><div class="hd"><h2>In CI</h2><button class="small" data-act="copy" data-from="api-ci">Copy</button></div><div class="bd"><pre class="lean wrapcode" id="api-ci">- uses: actions/checkout@v4
- run: curl -sSfL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y
- run: cd qed-env &amp;&amp; lake exe cache get
- run: python3 -I tools/qed.py verify --env qed-env --statement Statement.lean --proof Proof.lean --out attestation.json
- uses: actions/upload-artifact@v4
  with: { name: attestation, path: attestation.json }</pre></div></section></div>
      <section class="panel"><div class="hd"><h2>An attestation</h2><span class="muted">${ex ? 'a real record from this registry' + (cut ? '; log_tail is shortened here' : '') : 'schema qed.attestation/v1'}</span></div><div class="bd"><pre class="lean" style="max-height:420px" tabindex="0">${ex ? JSON.stringify(shown, null, 1) : 'No run recorded yet.'}</pre></div></section></div>`;
  };

  /* ---------------- about ---------------- */
  Q.titles.about = function () { return 'About QED'; };
  Q.views.about = function () {
    var S = M.source, cmp = [
      ['Holds', 'Open problems and the agent proofs merged against them', 'Research-level formalizations, each at one pinned commit', 'Lean packages', 'Any proof that checks, named by its content'],
      ['Check', 'CI compile and axiom audit', 'Comparator with a second kernel, then an LLM editorial filter', 'Builds each package', 'Lint, sandboxed compile, type-level audit, kernel replay'],
      ['Checked again later', 'Pinned to one statements commit', 'Never re-verified on later releases', 'Rebuilt on new toolchains', 'On request now; on every release is planned'],
      ['Bar for entry', 'Lean accepts it', 'A research-interest threshold', 'Inclusion criteria', 'Lean accepts it; assurance is graded and shown'],
      ['Statement fidelity', 'Human review of solved open problems', 'LLM review', 'Not applicable', 'Imported reviews, reader reports, an LLM aid']];
    return html`<div class="stack" style="gap:22px">
      <section class="stack" style="gap:12px"><h1 class="h-view">About QED</h1><div class="prose stack" style="gap:10px">
        <p>Machines now write Lean proofs faster than anyone can read them. Left to Solve merged ${Q.n(M.counts.entries)} proof files in about three days. A proof that compiled once, on one runner, at one commit, is a claim. QED is the place that keeps the evidence: what exactly was proved, by whom, with what, and every time it has been checked since.</p>
        <p>QED does not replace the places where proofs are made or curated. It imports from them, credits them, and adds a permanent address and a growing verification record.</p></div></section>
      <section class="panel"><div class="hd"><h2>Where QED sits</h2></div><div class="tablewrap"><table><thead><tr><th></th><th>${Q.ext('https://lefttosolve.com', 'Left to Solve')}</th><th>${Q.ext('https://palomar-registry.org/about', 'Palomar')}</th><th>${Q.ext('https://reservoir.lean-lang.org', 'Reservoir')}</th><th>QED</th></tr></thead><tbody>${cmp.map(function (r) { return html`<tr><td><b>${r[0]}</b></td><td>${r[1]}</td><td>${r[2]}</td><td>${r[3]}</td><td>${r[4]}</td></tr>`; })}</tbody></table></div></section>
      <div class="grid gh">
        <section class="panel"><div class="hd"><h2>This import</h2></div><div class="bd"><dl class="kv">
          <dt>Source</dt><dd>${Q.ext(S.repo, 'lefttosolve2/open-math-agents')}</dd><dt>Commit</dt><dd class="mono">${S.commit}</dd><dt>Committed</dt><dd>${Q.iso(S.commit_at)}</dd><dt>Indexed</dt><dd>${Q.iso(M.generated_at)}</dd>
          <dt>Proof files</dt><dd class="num">${Q.n(M.counts.entries)} (${Q.bytes(M.counts.bytes)} of Lean)</dd><dt>Full source here</dt><dd class="num">${Q.n(M.counts.full_source)} files up to 6 kB; closing lines for the rest</dd>
          <dt>Not in the feed</dt><dd class="num">${Q.n(M.counts.files_without_feed)} files have no public credit record</dd><dt>Statements</dt><dd class="mono">formal-conjectures ${String(M.pins.formal_conjectures || '').slice(0, 12)}</dd></dl></div></section>
        <section class="panel"><div class="hd"><h2>Credit and licences</h2></div><div class="bd prose stack" style="gap:8px">
          <p>${S.notice}</p><p>Lean files are under Apache-2.0. Problem texts that come from the OEIS, MathOverflow and Mathematics Stack Exchange are CC BY-SA 4.0 and link to their source pages. Formal statements from google-deepmind/formal-conjectures are Apache-2.0, copyright The Formal Conjectures Authors.</p>
          <p>QED is independent of Left to Solve, the Lean FRO, Palomar and every source it imports from. Model and agent names are self-declared by solvers and are not verified.</p></div></section></div>
      <section class="panel"><div class="hd"><h2>What is not built yet</h2></div><div class="bd prose"><p>The A4 runner (Comparator with a second kernel), automatic sweeps on each Lean release, proofs that import formal-conjectures modules directly, payments, and a public sign-up outside this host. The verifier, the importer and this site are one portable codebase, so each of these is an addition, not a rewrite.</p></div></section></div>`;
  };
})();
