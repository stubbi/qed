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

  var progress = { watched: [], solved: [], open: [], quizzes: [], parts: [], signed_in: false };
  var episode = root.getAttribute("data-episode");

  function taskCount(code) {
    var row = $('[data-ep="' + code + '"][data-tasks]');
    return row ? Number(row.getAttribute("data-tasks")) : 0;
  }
  function solvedIn(code) {
    return progress.solved.filter(function (t) { return t.slice(0, t.lastIndexOf(".")) === code; }).length;
  }
  function state(code) {
    var n = taskCount(code), s = solvedIn(code), w = progress.watched.indexOf(code) >= 0;
    if (code === episode) n = Number(root.getAttribute("data-tasks"));
    if ((n > 0 && s === n) || (n === 0 && w)) return "done";
    return s > 0 || w ? "part" : "";
  }
  function paint() {
    all("[data-ep]").forEach(function (a) {
      var code = a.getAttribute("data-ep"), st = state(code), sq = $(".lr-sq", a);
      if (sq) sq.className = "lr-sq" + (st ? " " + st : "");
      var label = $(".lr-state", a);
      if (!label) { label = node("span", "sr-only lr-state"); a.appendChild(label); }
      label.textContent = st === "done" ? ", done" : st === "part" ? ", started" : "";
    });
    all("[data-task]").forEach(function (t) {
      var done = progress.solved.indexOf(t.getAttribute("data-task")) >= 0;
      var mark = $("[data-mark]", t), note = $("[data-solved]", t);
      if (mark) mark.className = "lr-sq" + (done ? " done" : "");
      if (note) note.hidden = !done;
    });
    var watched = $("[data-watched]");
    if (watched) {
      var on = progress.watched.indexOf(episode) >= 0, b = $("button", watched);
      $('input[name="watched"]', watched).value = on ? "0" : "1";
      b.setAttribute("aria-pressed", on ? "true" : "false");
      b.textContent = on ? "Watched" : "Mark as watched";
    }
    var some = progress.solved.length + progress.watched.length > 0;
    all("[data-guest]").forEach(function (g) { g.hidden = progress.signed_in || !some; });
    var cont = $("[data-continue]");
    if (cont && some) {
      var rows = all("a.lr-row[data-ep]"), next = null;
      for (var i = 0; i < rows.length && !next; i++) if (state(rows[i].getAttribute("data-ep")) !== "done") next = rows[i];
      var part = progress.parts[0];
      if (next) {
        $("[data-continue-code]", cont).textContent = next.getAttribute("data-ep");
        $("[data-continue-title]", cont).textContent = $(".lr-t", next).firstChild.textContent;
        $("[data-continue-link]", cont).setAttribute("href", next.getAttribute("href"));
      }
      if (part) {
        $("[data-continue-count]", cont).textContent = part.solved + " of " + part.tasks + " tasks solved";
        $("[data-continue-note]", cont).textContent = progress.certificate_open
          ? "Solve them all for the certificate."
          : "Tasks you solve now count toward the certificate.";
      }
      cont.hidden = !next;
      all("[data-start]").forEach(function (s) { s.hidden = !!next; });
    }
    if (progress.merged) {
      var claimed = $("[data-claimed]");
      if (claimed) claimed.hidden = false;
    }
  }
  function load() {
    return fetch(base + "/progress", { credentials: "same-origin", headers: json })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (p) { if (p) { progress = p; paint(); } return p; })
      .catch(function () {});
  }
  load().then(function (p) {
    // A check that was running when the page was left is picked up again.
    (p && p.open || []).forEach(function (o) {
      var t = $('[data-task="' + o.task + '"]');
      if (t) follow(t, base + "/checks/" + o.id);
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

  var steps = { build: "building the file", export: "exporting it", analyze: "reading the theorems" };
  function stepText(c) {
    if (c.state === "queued") return "Waiting for a sandbox";
    var s = c.step || "";
    if (/^kernel:/.test(s)) return "replaying it through " + s.slice(7);
    return steps[s] || "checking it";
  }
  function show(el, html) { el.textContent = ""; html.forEach(function (n) { el.appendChild(n); }); }
  function node(tag, cls, text) { var e = document.createElement(tag); if (cls) e.className = cls; if (text) e.textContent = text; return e; }

  function render(t, c) {
    var out = $("[data-result]", t);
    if (c.state !== "done") {
      var p = node("p", "lr-small");
      p.appendChild(node("span", "lr-ld"));
      p.appendChild(document.createTextNode(" " + (c.state === "queued" ? "Waiting for a sandbox" : "QED is " + stepText(c)) + "."));
      show(out, [p]);
      return;
    }
    if (c.outcome === "solved") {
      var ok = node("p", "lr-ok");
      ok.appendChild(node("span", "lr-sq done"));
      ok.appendChild(document.createTextNode(" Solved. QED checked it with " + c.lean + "."));
      if (c.log) {
        ok.appendChild(document.createTextNode(" "));
        var a = node("a", "", "Log entry " + c.log.seq);
        a.href = c.log.url;
        ok.appendChild(a);
      }
      show(out, [ok]);
      if (progress.solved.indexOf(c.task) < 0) progress.solved.push(c.task);
      paint();
      return;
    }
    var head = { sorry: "Not solved yet: the proof still has sorry.", axioms: "Not solved: the proof uses an extra axiom.",
      missing: "Not solved: the theorem is missing.", fault: "QED could not finish the check." }[c.outcome] || "Not solved yet.";
    show(out, [node("p", "lr-bad", head), node("pre", "lr-err", c.detail || "")]);
  }
  function follow(t, url) {
    var wait = 1200, tries = 0;
    var tick = function () {
      fetch(url, { credentials: "same-origin", headers: json })
        .then(function (r) { return r.ok ? r.json() : null; })
        .then(function (c) {
          if (!c) return;
          render(t, c);
          if (c.state !== "done" && tries++ < 400) setTimeout(tick, wait = Math.min(wait * 1.3, 5000));
        })
        .catch(function () { setTimeout(tick, 5000); });
    };
    tick();
  }

  all("[data-check]").forEach(function (form) {
    var t = form.closest("[data-task]"), task = t.getAttribute("data-task");
    var area = $("textarea", form), link = $("[data-playground]", form), button = $('button[type="submit"]', form);
    var key = "qed-learn:" + course + ":" + task, starter = area.value;
    var saved = stored(key);
    if (saved && saved !== starter) area.value = saved;
    var sync = function () {
      var text = fromPlayground(area.value);
      var file = /^\s*(import|theorem|--)/.test(text) ? text : area.getAttribute("data-header") + "\n" + text + "\n";
      link.setAttribute("href", "https://live.lean-lang.org/#code=" + encodeURIComponent(file));
    };
    var timer;
    area.addEventListener("input", function () {
      clearTimeout(timer);
      timer = setTimeout(function () { store(key, area.value === starter ? null : area.value); sync(); }, 300);
    });
    sync();
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      button.disabled = true;
      var out = $("[data-result]", t);
      show(out, [node("p", "lr-small", "Sending the proof to QED.")]);
      post(base + "/checks", { task: task, proof: fromPlayground(area.value) }).then(function (j) {
        button.disabled = false;
        if (j.status !== 202) { show(out, [node("p", "lr-bad", (j.message || "That did not work.") + " " + (j.next || ""))]); return; }
        follow(t, j.url);
      }, function () {
        button.disabled = false;
        show(out, [node("p", "lr-bad", "QED could not be reached. Check your connection and try again.")]);
      });
    });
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

  var box = $("[data-yt]"), frame = null, marked = false;
  function command(func, args) {
    if (frame) frame.contentWindow.postMessage(JSON.stringify({ event: "command", func: func, args: args || [] }), "https://www.youtube-nocookie.com");
  }
  function play(start) {
    if (frame) { command("seekTo", [start, true]); command("playVideo"); return; }
    var id = box.getAttribute("data-yt");
    if (!/^[A-Za-z0-9_-]{11}$/.test(id)) return;
    frame = document.createElement("iframe");
    frame.src = "https://www.youtube-nocookie.com/embed/" + id + "?autoplay=1&rel=0&enablejsapi=1&origin=" +
      encodeURIComponent(location.origin) + (start ? "&start=" + start : "");
    frame.title = box.getAttribute("data-title");
    frame.allow = "autoplay; encrypted-media; picture-in-picture; fullscreen";
    frame.allowFullscreen = true;
    frame.addEventListener("load", function () {
      frame.contentWindow.postMessage(JSON.stringify({ event: "listening", id: 1, channel: "widget" }), "https://www.youtube-nocookie.com");
    });
    box.textContent = "";
    box.appendChild(frame);
    frame.focus();
  }
  if (box) {
    $("a", box).addEventListener("click", function (ev) { ev.preventDefault(); play(0); });
    all("[data-t]").forEach(function (a) {
      a.addEventListener("click", function (ev) { ev.preventDefault(); play(Number(a.getAttribute("data-t"))); box.scrollIntoView({ block: "nearest" }); });
    });
    // The player reports its time; most of the way through counts as watched.
    window.addEventListener("message", function (ev) {
      if (ev.origin !== "https://www.youtube-nocookie.com" || marked || typeof ev.data !== "string") return;
      var m; try { m = JSON.parse(ev.data); } catch (e) { return; }
      var info = m && m.info;
      if (!info) return;
      var ended = info.playerState === 0, near = info.duration > 0 && info.currentTime / info.duration > 0.9;
      if ((ended || near) && progress.watched.indexOf(episode) < 0) { marked = true; markWatched(true); }
    });
  }
})();
