// The course pages (/learn, /certificates). Pages are the same for everyone and cached; this
// script adds the visitor's progress, sends proofs to be checked and plays videos. Every form
// still works without it.
(function () {
  "use strict";
  var root = document.getElementById("qed-learn");
  if (!root || !window.fetch) return;
  var $ = function (s, el) { return (el || document).querySelector(s); };
  var all = function (s, el) { return Array.prototype.slice.call((el || document).querySelectorAll(s)); };
  var course = root.getAttribute("data-course");
  var base = "/learn/" + course;
  var json = { Accept: "application/json" };

  function post(url, fields) {
    var body = new URLSearchParams();
    Object.keys(fields).forEach(function (k) { body.append(k, fields[k]); });
    return fetch(url, { method: "POST", credentials: "same-origin", headers: json, body: body })
      .then(function (r) {
        return r.json().catch(function () { return {}; }).then(function (j) { j.status = r.status; return j; });
      });
  }
  function store(key, value) {
    try { if (value === null) localStorage.removeItem(key); else localStorage.setItem(key, value); } catch (e) {}
  }
  function stored(key) { try { return localStorage.getItem(key); } catch (e) { return null; } }

  // Sign-in from a course page comes back to it.
  var signIn = $('header nav a[href="/auth"]');
  if (signIn && /^\/[A-Za-z0-9\/._@~-]{1,79}$/.test(location.pathname))
    signIn.setAttribute("href", "/auth?next=" + location.pathname);

  // Certificates: copy and print.
  all("[data-copy]").forEach(function (b) {
    if (!navigator.clipboard) return;
    b.hidden = false;
    b.addEventListener("click", function () {
      navigator.clipboard.writeText(b.getAttribute("data-copy")).then(function () {
        b.textContent = "Link copied";
        setTimeout(function () { b.textContent = "Copy link"; }, 2500);
      });
    });
  });
  all("[data-print]").forEach(function (b) {
    b.hidden = false;
    b.addEventListener("click", function () { window.print(); });
  });
  if (!course) return;

  // ------------------------------------------------------------------------------------------
  // Progress.

  var progress = { watched: [], solved: [], done: [], open: [], quizzes: [], parts: [], signed_in: false };
  var episode = root.getAttribute("data-episode");

  function taskCount(code) {
    var row = $('[data-ep="' + code + '"][data-tasks]');
    return row ? Number(row.getAttribute("data-tasks")) : 0;
  }
  function solvedIn(code) {
    return progress.done.filter(function (t) { return t.slice(0, t.lastIndexOf(".")) === code; }).length;
  }
  function state(code) {
    var n = taskCount(code), s = solvedIn(code), w = progress.watched.indexOf(code) >= 0;
    if (code === episode) n = Number(root.getAttribute("data-tasks"));
    if ((n > 0 && s === n) || (n === 0 && w)) return "done";
    return s > 0 || w ? "part" : "";
  }
  function paint() {
    var some = progress.done.length + progress.watched.length > 0;
    all("[data-ep]").forEach(function (a) {
      var code = a.getAttribute("data-ep"), st = state(code), sq = $(".lr-sq", a);
      // The course page shows a square only for an episode done or started.
      var row = a.classList.contains("lr-row");
      if (row && st && !sq) {
        sq = node("span", "lr-sq");
        sq.setAttribute("aria-hidden", "true");
        $(".lr-code", a).insertBefore(sq, $(".lr-code", a).firstChild);
      }
      if (row && !st && sq) { sq.parentNode.removeChild(sq); sq = null; }
      if (sq) sq.className = "lr-sq" + (st ? " " + st : "");
      var label = $(".lr-state", a);
      if (!label) { label = node("span", "sr-only lr-state"); (row ? $(".lr-t", a) : a).appendChild(label); }
      label.textContent = st === "done" ? ", done" : st === "part" ? ", started" : "";
    });
    // A task's row: the square filled and Solved in place of the stars.
    all("[data-task]").forEach(function (t) {
      var done = solved(t);
      var mark = $("[data-mark]", t), note = $("[data-solved]", t), stars = $("[data-stars]", t), then = $("[data-then]", t);
      if (mark) mark.className = "lr-sq" + (done ? " done" : "");
      if (note) note.hidden = !done;
      if (stars) stars.hidden = done;
      if (then) then.hidden = !done;
    });
    all("[data-github]").forEach(function (g) { g.hidden = !!progress.github; });
    // The last episode leads to the certificate once the course is done.
    var last = $("[data-last]"), course0 = progress.parts.filter(function (x) { return x.id === "course"; })[0];
    if (last && progress.certificate_open && course0 && course0.tasks > 0 &&
        course0.solved === course0.tasks && course0.passed === course0.quizzes) {
      $("[data-last-text]", last).textContent = "You finished the course";
      var claim = $("[data-last-go]", last);
      claim.textContent = "Claim your certificate";
      claim.setAttribute("href", base + "/certificate");
    }
    var watched = $("[data-watched]");
    if (watched) {
      var on = progress.watched.indexOf(episode) >= 0, b = $("button", watched);
      $('input[name="watched"]', watched).value = on ? "0" : "1";
      b.setAttribute("aria-pressed", on ? "true" : "false");
      b.textContent = on ? "Watched" : "Mark as watched";
    }
    if (some && $("[data-cert]")) courseHero();
    if (progress.merged) {
      var claimed = $("[data-claimed]");
      if (claimed) claimed.hidden = false;
    }
  }
  // The course page with progress: the count, Continue, the Up next row and the certificate as
  // it stands. The server draws the first visit; nothing here runs before there is progress.
  function courseHero() {
    // Continue follows the certificate's path, as the server's Start does; optional modules are
    // listed but never chosen.
    var rows = all(".lr-mod:not([data-optional]) a.lr-row[data-ep]"), next = null, part = progress.parts[0];
    for (var i = 0; i < rows.length && !next; i++) if (state(rows[i].getAttribute("data-ep")) !== "done") next = rows[i];
    all(".lr-eps").forEach(function (l) { l.classList.add("has"); });
    all(".lr-row.next").forEach(function (r) {
      r.classList.remove("next");
      all(".lr-up, .lr-go", r).forEach(function (x) { x.parentNode.removeChild(x); });
    });
    var go = $("[data-go]");
    if (next) {
      var st = $(".lr-st", next), video = st.classList.contains("v"), min = /min$/.test(st.textContent);
      next.classList.add("next");
      var t = $(".lr-t", next);
      t.insertBefore(node("span", "lr-up", "Up next"), $(".lr-state", t));
      next.appendChild(node("span", "lr-go" + (video ? " v" : ""), video ? (min ? "Play, " + st.textContent : "Play") : "Start"));
      if (go) {
        go.setAttribute("href", next.getAttribute("href"));
        go.textContent = "Continue with " + next.getAttribute("data-ep");
      }
    }
    if (go) go.hidden = !next;
    var solved = part ? part.solved + " of " + part.tasks + (part.tasks === 1 ? " task" : " tasks") : "";
    if (part) {
      $("[data-qual]").textContent = solved + " done";
      $("[data-count]").textContent = solved + " solved";
    }
    var holder = $("[data-holder]"), name = progress.signed_in && progress.name;
    holder.textContent = name || "Your name";
    holder.classList.toggle("lr-anon", !name);
    var mods = progress.modules || [], bar = $("[data-bar]"), done = 0;
    bar.textContent = "";
    mods.forEach(function (m) { if (m.done) done++; bar.appendChild(node("i", m.done ? "d" : "")); });
    bar.hidden = !mods.length;
    var cid = $("[data-cid]"), claimed = progress.certificate;
    if (claimed) cid.textContent = cid.textContent.replace(/[^\/]*$/, claimed);
    $("[data-sample]").hidden = !!claimed;
    $("[data-cert]").setAttribute("aria-label", (claimed ? "Your certificate: " : "Sample certificate: ") +
      holder.textContent + ", " + $("#lr-title").textContent + (part ? ", " + solved + " solved" : "") +
      (mods.length ? ", " + done + " of " + mods.length + " modules done" : ""));
  }
  function solved(t) { return progress.done.indexOf(t.getAttribute("data-task")) >= 0; }

  // The episode's tasks fold to their rows: one open at a time when the page loads, the first
  // unsolved one, unless the address names a task or the learner already opened one.
  // What this browser last knew was solved, so the rows fold right the first time; /progress
  // corrects it, and nothing moves once the learner has opened a row or entered one.
  var DONE = "qed-learn:" + course + ":done";
  try { progress.done = JSON.parse(stored(DONE) || "[]") || []; } catch (e) {}
  var rows = all(".lr-tasks details.lr-fold"), touched = false;
  rows.forEach(function (d) {
    d.addEventListener("click", function (ev) { if (ev.target.closest("summary")) touched = true; });
    d.addEventListener("focusin", function () { touched = true; });
  });
  function target() {
    var m = /^#task-(\d+)/.exec(location.hash), t = m && document.getElementById("task-" + m[1]);
    return t && $("details.lr-fold", t);
  }
  function openOnly(d) { rows.forEach(function (r) { r.open = r === d; }); }
  function arrange() {
    if (!rows.length || touched) return;
    var named = target();
    if (named) { openOnly(named); return; }
    var first = rows.filter(function (d) { return !solved(d.parentNode); })[0] || null;
    openOnly(first);
  }
  window.addEventListener("hashchange", function () {
    var d = target();
    if (d) { d.open = true; touched = true; d.parentNode.scrollIntoView({ block: "start" }); }
  });
  arrange();

  function load() {
    // Only the course page shows the holder's name and certificate, so only it asks for them.
    return fetch(base + "/progress" + ($("[data-cert]") ? "?hero=1" : ""), { credentials: "same-origin", headers: json })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (p) {
        if (!p) return p;
        p.done = p.done || p.solved || [];
        // Only a loaded answer says who this is: the guest's note waits for it.
        p.loaded = true;
        progress = p;
        store(DONE, JSON.stringify(p.done));
        paint();
        arrange();
        return p;
      })
      .catch(function () {});
  }
  load().then(function (p) {
    // A check that was running when the page was left is picked up again.
    (p && p.open || []).forEach(function (o) {
      var t = $('[data-task="' + o.task + '"]');
      if (t && t.follow) t.follow(base + "/checks/" + o.id);
    });
  });

  // Watched.
  var watchedForm = $("[data-watched]");
  if (watchedForm) watchedForm.addEventListener("submit", function (ev) {
    ev.preventDefault();
    var on = $('input[name="watched"]', watchedForm).value === "1";
    markWatched(on);
  });
  function markWatched(on) {
    return post(base + "/watched", { episode: episode, watched: on ? "1" : "0" }).then(function (j) {
      if (j.status !== 200) return;
      var i = progress.watched.indexOf(episode);
      if (on && i < 0) progress.watched.push(episode);
      if (!on && i >= 0) progress.watched.splice(i, 1);
      paint();
    });
  }

  // ------------------------------------------------------------------------------------------
  // Checks.

  // The Lean playground's share links: #code= holds the file, #codez= the file compressed with
  // LZ-String's URI encoding.
  var KEY = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-$";
  function unlz(input) {
    input = input.replace(/ /g, "+");
    var get = function (i) { return KEY.indexOf(input.charAt(i)); };
    var dict = [0, 1, 2], enlarge = 4, size = 4, nbits = 3, out = [], w, c, entry;
    var d = { val: get(0), pos: 32, index: 1 };
    function bits(n) {
      var b = 0, max = Math.pow(2, n), power = 1;
      while (power !== max) {
        var r = d.val & d.pos;
        d.pos >>= 1;
        if (d.pos === 0) { d.pos = 32; d.val = get(d.index++); }
        b |= (r > 0 ? 1 : 0) * power;
        power <<= 1;
      }
      return b;
    }
    switch (bits(2)) {
      case 0: c = String.fromCharCode(bits(8)); break;
      case 1: c = String.fromCharCode(bits(16)); break;
      default: return "";
    }
    dict[3] = c; w = c; out.push(c);
    for (;;) {
      if (d.index > input.length) return "";
      c = bits(nbits);
      if (c === 0 || c === 1) {
        dict[size++] = String.fromCharCode(bits(c === 0 ? 8 : 16));
        c = size - 1;
        enlarge--;
      } else if (c === 2) {
        return out.join("");
      }
      if (enlarge === 0) { enlarge = Math.pow(2, nbits); nbits++; }
      if (dict[c]) entry = dict[c];
      else if (c === size) entry = w + w.charAt(0);
      else return null;
      out.push(entry);
      dict[size++] = w + entry.charAt(0);
      enlarge--;
      w = entry;
      if (enlarge === 0) { enlarge = Math.pow(2, nbits); nbits++; }
    }
  }
  function fromPlayground(text) {
    var m = /^\s*https:\/\/live\.lean-lang\.org\/?#(code|codez)=([^\s&]+)\s*$/.exec(text);
    if (!m) return text;
    try { return m[1] === "code" ? decodeURIComponent(m[2]) : (unlz(m[2]) || text); } catch (e) { return text; }
  }

  function node(tag, cls, text) { var e = document.createElement(tag); if (cls) e.className = cls; if (text) e.textContent = text; return e; }
  function show(el, nodes) { el.textContent = ""; nodes.forEach(function (n) { if (n) el.appendChild(n); }); edges(el); }
  // Lean that runs past the right edge fades there until it is scrolled to its end.
  function edge(p) { p.classList.toggle("lr-more", p.scrollWidth - p.scrollLeft - p.clientWidth > 2); }
  function edges(el) { all("pre", el).forEach(edge); }
  edges(root);
  window.addEventListener("resize", function () { edges(root); });
  document.addEventListener("scroll", function (ev) { if (ev.target.tagName === "PRE") edge(ev.target); }, true);
  function para(cls, parts) {
    var p = node("p", cls);
    parts.forEach(function (x) { p.appendChild(typeof x === "string" ? document.createTextNode(x) : x); });
    return p;
  }
  function code(text) { return node("code", "", text); }
  function labelled(label, text, cls) {
    var id = "lr-x" + Math.random().toString(36).slice(2, 9);
    var l = node("p", "lr-fixed", label); l.id = id;
    var pre = node("pre", "lr-code" + (cls ? " " + cls : ""), text);
    pre.tabIndex = 0; pre.setAttribute("aria-labelledby", id);
    return [l, pre];
  }
  function clock(iso) {
    var d = iso ? new Date(iso) : new Date();
    return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  // One message per change of state, never per poll: the region is read only when it changes.
  function say(t, text) {
    var live = $("[data-live]", t);
    if (live && live.textContent !== text) live.textContent = text;
  }
  // After a guest's first solved task in this browser, once, under its result: where it is kept.
  var NOTE = "qed-learn:" + course + ":signin-note";
  function markDone(id, t, after) {
    if (progress.done.indexOf(id) < 0) progress.done.push(id);
    store(DONE, JSON.stringify(progress.done));
    paint();
    if (!t || !after || !progress.loaded || progress.signed_in !== false || stored(NOTE)) return;
    store(NOTE, "1");
    var a = node("a", "", "Sign in");
    a.href = "/auth?next=" + location.pathname;
    after.parentNode.insertBefore(para("lr-p lr-keep", ["Saved in this browser. ", a, " to keep it on every device."]), after.nextSibling);
  }
  // On the episode page a solved task opens the next one not solved yet.
  function openNext(t) {
    var later = rows.filter(function (d) { return !solved(d.parentNode) && (t.compareDocumentPosition(d) & 4); })[0];
    if (later) later.open = true;
  }

  // The steps of a run as the learner reads them, in order, each with its state in words.
  var PHASES = [["build", "Build the file"], ["export", "Export what Lean checked"], ["kernel:", "Replay in each kernel"], ["analy", "Read the theorems"]];
  function phases(c) {
    return PHASES.map(function (p) {
      var mine = (c.steps || []).filter(function (s) { return s.name.indexOf(p[0]) === 0; });
      var st = !mine.length ? "waiting"
        : mine.some(function (s) { return s.status === "failed" || s.status === "no verdict"; }) ? "stopped"
        : mine.some(function (s) { return s.status === "running"; }) ? "running"
        : mine.every(function (s) { return s.status !== "pending" && s.status !== "queued"; }) ? "done" : "waiting";
      return [p[1], st];
    });
  }

  // What QED checked, without praise: the Lean version and what it built, the kernels, the
  // axioms and the log entry.
  // What the task asks for, in full, under the result line: the task's own list, as words.
  function asked(t) {
    var items = all("[aria-labelledby^='lr-r'] li", t);
    if (!items.length) return null;
    var p = node("p", "lr-small lr-asked", "To solve it: ");
    items.forEach(function (li, i) {
      if (i) p.appendChild(document.createTextNode(" · "));
      Array.prototype.forEach.call(li.childNodes, function (n) { p.appendChild(n.cloneNode(true)); });
    });
    return p;
  }
  function solvedNodes(t, c) {
    var names = c.theorems || [], shown = names.slice(0, 6);
    var built = para("lr-p", [c.lean + " built "]);
    if (!shown.length) built.appendChild(document.createTextNode("your code"));
    shown.forEach(function (n, i) { if (i) built.appendChild(document.createTextNode(", ")); built.appendChild(code(n)); });
    if (names.length > shown.length) built.appendChild(document.createTextNode(" and " + (names.length - shown.length) + " more"));
    built.appendChild(document.createTextNode("."));
    var box = node("div", "lr-solved");
    box.appendChild(node("p", "lr-lead lr-ok", "Solved."));
    var wants = asked(t);
    if (wants) box.appendChild(wants);
    box.appendChild(built);
    if (c.marks && c.marks.length) {
      var strip = node("span", "strip");
      strip.setAttribute("role", "img");
      strip.setAttribute("aria-label", c.kernels_text);
      c.marks.forEach(function (k) { strip.appendChild(node("i", "k " + k.class + (k.advisory ? " adv" : ""))); });
      box.appendChild(para("lr-ev", [strip, " " + c.accepted + "."]));
    }
    if (c.axioms_text) box.appendChild(node("p", "lr-p", c.axioms_text));
    if (c.log) {
      var a = node("a", "", "Log entry " + c.log.seq);
      a.href = c.log.url;
      box.appendChild(para("lr-p", [a]));
    }
    // QED checked the statement as written; what it means is the learner's to read.
    var href = root.getAttribute("data-statements"), words = ["QED checked the Lean statement as written. Whether it says what you meant is for you to read"];
    if (href) { var ep = node("a", "", "episode 4.1"); ep.href = href; words.push(" (", ep, ")"); }
    words.push(".");
    box.appendChild(para("lr-small", words));
    var out = [box];
    if (c.outputs && c.outputs.length) out = out.concat(labelled("What #eval printed", c.outputs.join("\n")));
    return out;
  }
  function failedNodes(t, c, sent) {
    var e = c.error, out;
    if (c.outcome === "fault") {
      out = [node("p", "lr-lead", "QED could not finish this check. Your code is saved in this browser. Try again in a minute.")];
      if (c.detail) out.push(node("p", "lr-p", c.detail));
      return out;
    }
    if (!e) return [node("p", "lr-lead lr-bad", "Not solved. " + (c.detail || "")), asked(t)];
    out = [node("p", "lr-lead lr-bad", "Not solved. " + e.plain), asked(t)];
    // The learner's lines without blank ones at the end: around the error's line, or the last
    // three when the error is next to the end of their code.
    var lines = (c.region || sent || "").replace(/\s+$/, "").split("\n");
    // An empty region has nothing to show, as on the server.
    var written = lines.some(function (x) { return x.trim() !== ""; });
    var from = 0, to = -1;
    if (e.at_end && written) { from = Math.max(1, lines.length - 2); to = lines.length; }
    else if (e.line && lines.length >= e.line) { from = Math.max(1, e.line - 2); to = Math.min(lines.length, e.line + 2); }
    if (to >= from && from > 0) {
      var id = "lr-x" + Math.random().toString(36).slice(2, 9);
      var l = node("p", "lr-fixed", e.at_end ? "The end of your code" : "Your code"); l.id = id;
      var pre = node("pre", "lr-code lr-lines"); pre.tabIndex = 0; pre.setAttribute("aria-labelledby", id);
      for (var n = from; n <= to; n++) {
        var hit = !e.at_end && n === e.line;
        var row = hit ? node("mark") : document.createDocumentFragment();
        var ln = node("span", "lr-ln");
        if (hit) ln.appendChild(node("span", "sr-only", "Error on line "));
        ln.appendChild(document.createTextNode(String(n)));
        row.appendChild(ln);
        row.appendChild(document.createTextNode(lines[n - 1]));
        pre.appendChild(row);
        pre.appendChild(document.createTextNode("\n"));
      }
      out.push(l, pre);
    }
    // For "unsolved goals" the message ends with the goal: show it once.
    var inMessage = e.goal && e.message.replace(/\s+$/, "").slice(-e.goal.length) === e.goal;
    out = out.concat(labelled("Lean's message" + (inMessage ? ", with the goal still to prove" : ""), e.message, "lr-err"));
    if (e.goal && !inMessage) out = out.concat(labelled("Still to prove", e.goal));
    return out;
  }

  function lean(t) {
    var form = $("[data-check]", t);
    if (!form) return;
    var id = t.getAttribute("data-task"), n = t.id.replace("task-", "");
    var area = $("textarea", form), link = $("[data-playground]", form), button = $("[data-send]", form);
    var out = $("[data-result]", form);
    var key = "qed-learn:" + course + ":" + id, starter = area.value;
    var saved = stored(key);
    if (saved && saved !== starter) area.value = saved;
    var sent = null, last = "", timer = null, ticking = null;
    try { sent = JSON.parse(stored(key + ":sent") || "null"); } catch (e) {}
    var stale = node("p", "lr-small");
    function sync() {
      var text = fromPlayground(area.value);
      var file = /^\s*(import|theorem|--)/.test(text) ? text : area.getAttribute("data-header") + "\n" + text + "\n";
      link.setAttribute("href", "https://live.lean-lang.org/#code=" + encodeURIComponent(file));
      stale.textContent = sent && out.childNodes.length && fromPlayground(area.value) !== sent.text
        ? "You changed the code since then. Check again to test the new version." : "";
    }
    // The field grows with the code, up to 40 lines; it never shrinks below the rows it started with.
    function grow() {
      var lines = area.value.split("\n").length + 2;
      area.rows = Math.max(min, Math.min(lines, 40));
    }
    var min = area.rows || 8;
    grow();
    area.addEventListener("input", function () {
      grow();
      clearTimeout(timer);
      timer = setTimeout(function () { store(key, area.value === starter ? null : area.value); sync(); }, 300);
    });
    sync();
    function busy(on) {
      button.setAttribute("aria-disabled", on ? "true" : "false");
      button.textContent = on ? "Checking…" : "Check with QED";
      if (!on) { clearInterval(ticking); ticking = null; }
    }
    function render(c) {
      if (c.state !== "done") {
        var word = c.state === "queued" ? "waits for a sandbox" : "is being checked";
        if (last !== c.state) say(t, "Task " + n + " " + word + ".");
        last = c.state;
        var since = Date.parse(c.created_at) || Date.now();
        var head = para("lr-p", [node("span", "lr-ld"), " Task " + n + " " + word + ". "]);
        head.firstChild.setAttribute("aria-hidden", "true");
        var secs = node("span", "", "");
        head.appendChild(secs);
        head.appendChild(document.createTextNode((c.state === "queued" && c.ahead_text ? " " + c.ahead_text : "") + " You can keep editing."));
        var list = node("ol", "lr-steps");
        phases(c).forEach(function (p) {
          var li = node("li", p[1] === "running" ? "now" : "");
          li.appendChild(node("span", "", p[0]));
          li.appendChild(document.createTextNode(" "));
          li.appendChild(node("span", "lr-code", p[1]));
          list.appendChild(li);
        });
        var tick = function () { secs.textContent = Math.max(0, Math.round((Date.now() - since) / 1000)) + " s so far."; };
        tick();
        clearInterval(ticking);
        ticking = setInterval(tick, 1000);
        show(out, [head, list]);
        return;
      }
      busy(false);
      var ok = c.outcome === "solved";
      var nodes = ok ? solvedNodes(t, c) : failedNodes(t, c, sent && sent.text);
      if (!ok) {
        var foot = para("lr-small", ["Checked the version you sent at " + clock(c.created_at) + "."]);
        if (c.log) {
          var a = node("a", "", "QED log entry " + c.log.seq);
          a.href = c.log.url;
          foot.appendChild(document.createTextNode(" "));
          foot.appendChild(a);
        }
        nodes.push(foot);
      }
      nodes.push(stale);
      var next = t.nextElementSibling;
      if (ok && next && next.matches("[data-task]")) {
        var go = node("a", "", "Next: task " + next.id.replace("task-", ""));
        go.href = "#" + next.id;
        nodes.push(para("lr-p", [go]));
      }
      show(out, nodes);
      sync();
      var first = last !== "done";
      if (first) say(t, "Task " + n + ": " + (ok ? "solved." : nodes[0].textContent));
      last = "done";
      if (ok) { markDone(id, t, first && out); if (first) openNext(t); }
    }
    // Polls until the check is done. A server error or a lost connection is tried again, more
    // slowly each time; a check the server no longer knows, or one that never ends, is let go
    // with a message, and the button works again.
    function lost() {
      busy(false);
      var p = node("p", "lr-bad", "QED lost track of this check. Your code is still in the field. Check again.");
      show(out, [p]);
      last = "";
      say(t, "Task " + n + ": " + p.textContent);
    }
    // The check's changes arrive as server-sent events from its `/events`. Without EventSource,
    // or once the stream fails before the check is done, the page asks every few seconds.
    function follow(url) {
      busy(true);
      if (!window.EventSource) { ask(url); return; }
      var done = false;
      var events = new EventSource(url + "/events");
      events.addEventListener("check", function (e) {
        var c;
        try { c = JSON.parse(e.data); } catch (x) { return; }
        render(c);
        if (c.state === "done") { done = true; events.close(); }
      });
      events.onerror = function () {
        events.close();
        if (!done) ask(url);
      };
    }
    function ask(url) {
      var wait = 1200, tries = 0;
      var again = function (slow) {
        if (tries++ >= 400) { lost(); return; }
        setTimeout(poll, wait = Math.min(wait * (slow ? 2 : 1.3), slow ? 30000 : 5000));
      };
      var poll = function () {
        fetch(url, { credentials: "same-origin", headers: json })
          .then(function (r) {
            if (r.ok) return r.json();
            throw r.status >= 500 || r.status === 429 ? "retry" : "gone";
          })
          .then(function (c) {
            render(c);
            if (c.state !== "done") again(false);
          })
          .catch(function (why) { if (why === "gone") lost(); else again(true); });
      };
      poll();
    }
    t.follow = follow;
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      if (button.getAttribute("aria-disabled") === "true") return;
      var text = fromPlayground(area.value);
      sent = { text: text };
      store(key + ":sent", JSON.stringify(sent));
      last = "";
      busy(true);
      show(out, [node("p", "lr-p", "Sending your code to QED.")]);
      say(t, "Sending task " + n + " to QED.");
      post(base + "/checks", { task: id, proof: text }).then(function (j) {
        if (j.status !== 202) {
          busy(false);
          show(out, [node("p", "lr-bad", (j.message || "That did not work.") + " " + (j.next || ""))]);
          say(t, "Task " + n + ": " + out.textContent);
          return;
        }
        follow(j.url);
      }, function () {
        busy(false);
        show(out, [node("p", "lr-bad", "QED could not be reached. Check your connection and try again.")]);
        say(t, "Task " + n + ": QED could not be reached.");
      });
    });
    // A project's file is too much work to keep only in this browser.
    var file = $("[data-file]", form);
    if (file && window.Blob && window.FileReader) {
      file.hidden = false;
      $("[data-save]", file).addEventListener("click", function () {
        var a = node("a");
        a.href = URL.createObjectURL(new Blob([area.value], { type: "text/plain" }));
        a.download = "task-" + id.replace(/\./g, "-") + ".lean";
        document.body.appendChild(a); a.click(); a.remove();
      });
      $("[data-load]", file).addEventListener("change", function (ev) {
        var f = ev.target.files[0];
        if (!f) return;
        var r = new FileReader();
        r.onload = function () { area.value = String(r.result); store(key, area.value); grow(); sync(); area.focus(); };
        r.readAsText(f);
      });
    }
  }

  // Questions: feedback under each question, and a summary that links to those to look at again.
  function questions(t) {
    var form = $("[data-answers]", t);
    if (!form) return;
    var id = t.getAttribute("data-task"), sets = all("fieldset[data-q]", form), summary = $("[data-summary]", form);
    sets.forEach(function (f) {
      f.addEventListener("change", function () { var w = $("[data-why]", f); w.hidden = true; w.textContent = ""; });
    });
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      var fields = { task: id }, chosen = [];
      sets.forEach(function (f, i) {
        var c = $("input:checked", f);
        chosen.push(c ? Number(c.value) : null);
        if (c) fields["q" + i] = c.value;
      });
      post(base + "/answers", fields).then(function (j) {
        if (!j.results) { show(summary, [node("p", "lr-bad", (j.message || "That did not work.") + " " + (j.next || ""))]); summary.hidden = false; summary.focus(); return; }
        var again = [];
        j.results.forEach(function (r, i) {
          var why = $("[data-why]", sets[i]);
          why.hidden = false;
          if (chosen[i] === null) { show(why, [node("p", "lr-bad", "Choose an answer.")]); again.push(i); return; }
          if (!r.right) { show(why, [node("p", "lr-bad", "Not this one.")]); again.push(i); return; }
          var lines = [node("p", "lr-ok", "Right." + (r.explanation ? " " + r.explanation : ""))];
          var mine = r.options && r.options[chosen[i]];
          if (mine) lines.push(node("p", "lr-small", mine));
          show(why, lines);
        });
        var right = j.results.length - again.length, s = node("p", again.length ? "" : "lr-ok");
        s.appendChild(document.createTextNode(right + " of " + j.results.length + " right." + (again.length ? " " : " It counts toward the certificate.")));
        if (again.length) {
          s.appendChild(document.createTextNode("Look again at "));
          again.forEach(function (i, k) {
            if (k) s.appendChild(document.createTextNode(k === again.length - 1 ? " and " : ", "));
            var a = node("a", "", "question " + (i + 1)); a.href = "#" + sets[i].id; s.appendChild(a);
          });
          s.appendChild(document.createTextNode("."));
        }
        show(summary, [s]);
        summary.hidden = false;
        summary.focus();
        if (j.right) { markDone(id, t, summary); openNext(t); }
      });
    });
  }

  // Registry traces and pull requests: the answers stay in this browser while the learner looks.
  function finding(t) {
    var form = $("[data-finding]", t);
    if (!form) return;
    var id = t.getAttribute("data-task"), n = t.id.replace("task-", ""), out = $("[data-result]", form);
    var key = "qed-learn:" + course + ":" + id + ":fields";
    var keep = all("[data-keep]", form);
    var saved = {};
    try { saved = JSON.parse(stored(key) || "{}") || {}; } catch (e) {}
    keep.forEach(function (el, i) {
      var v = saved[i];
      if (v === undefined) return;
      if (el.type === "checkbox" || el.type === "radio") el.checked = !!v; else el.value = v;
    });
    form.addEventListener("change", function () {
      var v = {};
      keep.forEach(function (el, i) { v[i] = el.type === "checkbox" || el.type === "radio" ? el.checked : el.value; });
      store(key, JSON.stringify(v));
    });
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      var button = $("[data-send]", form);
      if (button.getAttribute("aria-disabled") === "true") return;
      var body = new URLSearchParams(new FormData(form));
      button.setAttribute("aria-disabled", "true");
      show(out, [node("p", "lr-p", t.getAttribute("data-kind") === "pullrequest" ? "Asking GitHub." : "Comparing with QED's record.")]);
      fetch(base + "/findings", { method: "POST", credentials: "same-origin", headers: json, body: body })
        .then(function (r) { return r.json().catch(function () { return {}; }).then(function (j) { j.status = r.status; return j; }); })
        .then(function (j) {
          button.setAttribute("aria-disabled", "false");
          var p;
          if (j.status !== 200) p = node("p", "lr-bad", (j.message || "That did not work.") + " " + (j.next || ""));
          else if (j.state === "solved") p = node("p", "lr-ok", "Solved. " + (j.detail || ""));
          else if (j.state === "waiting") p = node("p", "lr-p", j.detail || "");
          else p = node("p", "lr-bad", "Not right yet. " + (j.detail || ""));
          show(out, [p]);
          say(t, "Task " + n + ": " + p.textContent);
          if (j.state === "solved") { markDone(id, t, out); openNext(t); }
        }, function () {
          button.setAttribute("aria-disabled", "false");
          show(out, [node("p", "lr-bad", "QED could not be reached. Check your connection and try again.")]);
        });
    });
  }

  // Hints open in order; the rungs a learner opened stay open on the episode and the task page.
  function hints(t) {
    var key = "qed-learn:" + course + ":" + t.getAttribute("data-task") + ":hints";
    var rungs = all("details[data-hint]", t), opened = Number(stored(key)) || 0;
    rungs.forEach(function (d) {
      if (Number(d.getAttribute("data-hint")) <= opened) d.open = true;
      d.addEventListener("toggle", function () {
        var deepest = rungs.filter(function (r) { return r.open; }).length;
        store(key, deepest ? String(deepest) : null);
      });
    });
  }
  all("[data-task]").forEach(function (t) { lean(t); questions(t); finding(t); hints(t); });
  // A note on a prompt stays in this browser; QED never reads it.
  all("[data-note]").forEach(function (a) {
    var key = "qed-learn:" + course + ":note:" + a.id;
    a.value = stored(key) || "";
    a.addEventListener("input", function () { store(key, a.value || null); });
  });

  // ------------------------------------------------------------------------------------------
  // Quizzes.

  all("[data-quiz]").forEach(function (form) {
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      var sets = all("fieldset[data-q]", form);
      var answers = sets.map(function (f) { var c = $("input:checked", f); return c ? c.value : ""; });
      post(base + "/quiz", { module: form.getAttribute("data-quiz"), answers: answers.join(",") }).then(function (j) {
        if (!j.results) return;
        j.results.forEach(function (r, i) {
          var why = $("[data-why]", sets[i]);
          why.hidden = false;
          why.className = "lr-small " + (r.right ? "lr-ok" : "lr-bad");
          why.textContent = r.right ? "Right. " + r.explanation : "Not right yet. Try another answer.";
        });
        $("[data-quiz-result]", form).textContent = j.passed ? "Passed. Every answer is right." : "Not passed yet. Change your answers and check again.";
        if (j.passed && progress.quizzes.indexOf(j.module) < 0) progress.quizzes.push(j.module);
      });
    });
  });

  // ------------------------------------------------------------------------------------------
  // Video: YouTube loads on the first press of play, not before.

  var YT = "https://www.youtube-nocookie.com";
  var box = $("[data-yt]"), frame = null, marked = false, page = $(".lr-page");
  var wide = window.matchMedia("(min-width:1200px)");
  function command(func, args) {
    if (frame) frame.contentWindow.postMessage(JSON.stringify({ event: "command", func: func, args: args || [] }), YT);
  }
  function play(start) {
    if (frame) { command("seekTo", [start, true]); command("playVideo"); return; }
    var id = box.getAttribute("data-yt");
    if (!/^[A-Za-z0-9_-]{11}$/.test(id)) return;
    frame = document.createElement("iframe");
    frame.src = YT + "/embed/" + id + "?autoplay=1&rel=0&enablejsapi=1&origin=" +
      encodeURIComponent(location.origin) + (start ? "&start=" + start : "");
    frame.title = box.getAttribute("data-title");
    frame.allow = "autoplay; encrypted-media; picture-in-picture; fullscreen";
    frame.allowFullscreen = true;
    frame.addEventListener("load", function () {
      frame.contentWindow.postMessage(JSON.stringify({ event: "listening", id: 1, channel: "widget" }), YT);
    });
    box.textContent = "";
    box.appendChild(frame);
    frame.focus();
  }

  // Side by side, on wide screens: the video stays beside the tasks. The choice holds for every
  // episode. Without a script, or below 1200 px, the page is stacked.
  var LAYOUT = "qed-learn:layout";
  function sideBySide() { return !!page && page.classList.contains("lr-sbs") && wide.matches; }
  if (page && $(".lr-tasks")) {
    var group = node("span", "lr-lay"), choices = [["stacked", "Stacked"], ["side", "Side by side"]];
    group.setAttribute("role", "group");
    group.setAttribute("aria-label", "Layout");
    var lay = function (v) {
      page.classList.toggle("lr-sbs", v === "side");
      all("button", group).forEach(function (b) { b.setAttribute("aria-pressed", String(b.value === v)); });
      place();
    };
    choices.forEach(function (c) {
      var b = node("button", "", c[1]);
      b.type = "button"; b.value = c[0];
      b.addEventListener("click", function () { store(LAYOUT, c[0]); lay(c[0]); });
      group.appendChild(b);
    });
    $(".lr-pn").appendChild(group);
    lay(stored(LAYOUT) === "side" ? "side" : "stacked");
  }

  // The corner player. While the video plays and its place has scrolled out of view, the same
  // player is fixed in the lower right corner: the iframe never moves in the document, which
  // would reload it. Its place keeps the height. "Playing" is the player's own state, which the
  // embed reports through the iframe API's messages. Stacked layout only.
  var spot = null, bar = null, playing = false, away = false, held = false, floating = false, before = null;
  function mmss(t) { t = Math.floor(t || 0); return Math.floor(t / 60) + ":" + ("0" + t % 60).slice(-2); }
  function lift() {
    if (floating) return;
    spot.style.height = spot.offsetHeight + "px";
    box.classList.add("lr-float");
    bar.hidden = false;
    floating = true;
  }
  // While it floats, the page ends with room for it, so the last button and the footer can
  // scroll clear of it, and focus scrolls them clear.
  function room(px) {
    root.style.paddingBottom = px ? px + "px" : "";
    document.documentElement.style.scrollPaddingBottom = px ? px + "px" : "";
  }
  function drop() {
    if (!floating) return;
    box.classList.remove("lr-float");
    spot.style.height = "";
    bar.hidden = true;
    floating = false;
    room(0);
    // Focus on the bar goes back to where the learner was, not to the top of the page.
    if (bar.contains(document.activeElement)) (before && document.contains(before) ? before : frame).focus({ preventScroll: true });
  }
  // Above the safe area (in CSS), above an open on-screen keyboard, and never over the Check
  // button of the task the learner is in: it moves up, or back into its place if it cannot.
  function raise(up) { root.style.setProperty("--lr-up", up + "px"); }
  function avoid() {
    var vv = window.visualViewport, keys = vv ? Math.max(0, window.innerHeight - vv.height - vv.offsetTop) : 0;
    raise(keys);
    var a = document.activeElement, t = a && a.closest && a.closest("[data-task]"), b = t && $("[data-send]", t);
    if (!b || !b.getClientRects().length) return true;
    var r = b.getBoundingClientRect(), v = box.getBoundingClientRect(), c = bar.getBoundingClientRect();
    if (r.right <= v.left || r.left >= v.right || r.bottom <= v.top || r.top >= c.bottom) return true;
    raise(keys + c.bottom - r.top + 8);
    return box.getBoundingClientRect().top >= (vv ? vv.offsetTop : 0) + 8;
  }
  function place() {
    if (!spot) return;
    if (frame && playing && away && !held && !sideBySide()) {
      lift();
      if (avoid()) room(Math.ceil(window.innerHeight - box.getBoundingClientRect().top) + 8);
      else drop();
    } else drop();
  }
  function close() {
    command("pauseVideo");
    playing = false;
    held = true;
    drop();
  }
  if (box) {
    spot = node("div", "lr-spot");
    box.parentNode.insertBefore(spot, box);
    spot.appendChild(box);
    bar = node("div", "lr-pip");
    bar.hidden = true;
    bar.setAttribute("role", "group");
    bar.setAttribute("aria-label", "Video player");
    var when = node("span", "lr-pt", episode);
    var back = node("button", "lr-link", "Back to video"), shut = node("button", "lr-x");
    back.type = shut.type = "button";
    shut.setAttribute("aria-label", "Close player");
    shut.innerHTML = '<svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M1 1l10 10M11 1L1 11" stroke="currentColor" stroke-width="1.6"/></svg>';
    bar.appendChild(when); bar.appendChild(back); bar.appendChild(shut);
    $("main").appendChild(bar);
    back.addEventListener("click", function () {
      held = true;
      drop();
      spot.scrollIntoView({ block: "center", behavior: matchMedia("(prefers-reduced-motion:reduce)").matches ? "auto" : "smooth" });
      frame.focus({ preventScroll: true });
    });
    shut.addEventListener("click", close);
    // Escape in a field leaves an IME or an autocomplete list; it does not stop the video.
    document.addEventListener("keydown", function (ev) {
      var field = ev.target.closest && ev.target.closest("input, textarea, select, [contenteditable]");
      if (floating && ev.key === "Escape" && !ev.isComposing && !ev.defaultPrevented && !field) close();
    });
    document.addEventListener("focusin", function (ev) { if (!bar.contains(ev.target)) before = ev.target; place(); });
    new IntersectionObserver(function (es) {
      away = !es[es.length - 1].isIntersecting;
      if (!away) held = false;
      place();
    }).observe(spot);
    var later = false;
    var soon = function () { if (!later) { later = true; requestAnimationFrame(function () { later = false; place(); }); } };
    window.addEventListener("scroll", soon, { passive: true });
    window.addEventListener("resize", soon);
    document.addEventListener("input", soon);
    document.addEventListener("toggle", soon, true);
    // The keyboard's height changes with the visual viewport's size, and its offset when iOS
    // pans it to the caret, which fires only its scroll event.
    if (window.visualViewport) ["resize", "scroll"].forEach(function (e) { window.visualViewport.addEventListener(e, soon); });
    if (wide.addEventListener) wide.addEventListener("change", soon);

    // From a task's page, "Shown in the video at m:ss": the player starts there.
    var at = /^#t=(\d{1,5})$/.exec(location.hash), start = at ? Number(at[1]) : 0;
    if (at) spot.scrollIntoView({ block: "center" });
    $("a", box).addEventListener("click", function (ev) { ev.preventDefault(); play(start); });
    all("[data-t]").forEach(function (a) {
      a.addEventListener("click", function (ev) { ev.preventDefault(); play(Number(a.getAttribute("data-t"))); spot.scrollIntoView({ block: "nearest" }); });
    });
    // The player reports its state and time; most of the way through counts as watched.
    window.addEventListener("message", function (ev) {
      if (ev.origin !== YT || !frame || ev.source !== frame.contentWindow || typeof ev.data !== "string") return;
      var m; try { m = JSON.parse(ev.data); } catch (e) { return; }
      var info = m && m.info, s = m && m.event === "onStateChange" ? info : info && info.playerState;
      if (typeof s === "number") {
        // 1 is playing and 3 buffering; paused (2), ended (0) and cued do not float.
        playing = s === 1 || s === 3;
        place();
      }
      if (!info || typeof info !== "object") return;
      if (typeof info.currentTime === "number") when.textContent = episode + " at " + mmss(info.currentTime);
      var ended = info.playerState === 0, near = info.duration > 0 && info.currentTime / info.duration > 0.9;
      if (!marked && (ended || near) && progress.watched.indexOf(episode) < 0) { marked = true; markWatched(true); }
    });
  }
})();
