// QED: the one script. Copy buttons, find-in-log, search as you type, and live run updates.
// Every page works without it.
(function () {
  "use strict";
  var $ = function (s, r) { return (r || document).querySelector(s); };
  var all = function (s, r) { return Array.prototype.slice.call((r || document).querySelectorAll(s)); };

  // Copy buttons: <button data-copy="id"> copies the text of #id.
  var initCopy = function (root) {
    all("button[data-copy]", root).forEach(function (b) {
      var target = document.getElementById(b.getAttribute("data-copy"));
      if (!target || !navigator.clipboard) return;
      b.hidden = false;
      var label = b.textContent, name = b.getAttribute("aria-label");
      var say = function (t) { b.textContent = t; if (name) b.setAttribute("aria-label", t); };
      b.addEventListener("click", function () {
        var text = target.classList.contains("log")
          ? all(".ln > span", target).map(function (s) { return s.textContent; }).join("\n")
          : target.textContent;
        navigator.clipboard.writeText(text).then(function () {
          say("Copied");
          setTimeout(function () { b.textContent = label; if (name) b.setAttribute("aria-label", name); }, 1600);
        }, function () { say("Copy failed"); });
      });
    });
  };

  // Find in a log: highlights matching lines and jumps to the first.
  var initFind = function (root) {
    all("input[data-find]", root).forEach(function (inp) {
      var log = document.getElementById(inp.getAttribute("data-find"));
      if (!log) return;
      inp.hidden = false;
      var t;
      inp.addEventListener("input", function () {
        clearTimeout(t);
        t = setTimeout(function () {
          var q = inp.value.toLowerCase();
          var first = null;
          all(".ln", log).forEach(function (ln) {
            var hit = q.length > 1 && ln.textContent.toLowerCase().indexOf(q) >= 0;
            ln.classList.toggle("hit", hit);
            if (hit && !first) first = ln;
          });
          if (first) log.scrollTop = first.offsetTop - log.offsetTop - 40;
        }, 150);
      });
    });
  };
  initCopy(document);
  initFind(document);

  // Keep the section index in step with reading position. Native links work without this.
  var index = $("[data-section-index]");
  if (index) {
    var sections = all('a[href^="#"]', index).map(function (link) {
      return { link: link, heading: document.getElementById(link.hash.slice(1)) };
    }).filter(function (section) { return section.heading; });
    var current = -1, pending = false;
    var update = function () {
      pending = false;
      var next = 0, limit = Math.min(120, window.innerHeight / 3);
      sections.forEach(function (section, i) {
        if (section.heading.getBoundingClientRect().top <= limit) next = i;
      });
      // The last heading might never reach the reading line in a tall window.
      var end = document.documentElement.scrollHeight;
      if (end > window.innerHeight && window.scrollY + window.innerHeight >= end - 2)
        next = sections.length - 1;
      if (next === current) return;
      current = next;
      sections.forEach(function (section, i) {
        if (i === current) section.link.setAttribute("aria-current", "location");
        else section.link.removeAttribute("aria-current");
      });
    };
    var schedule = function () {
      if (pending) return;
      pending = true;
      window.requestAnimationFrame(update);
    };
    if (sections.length) {
      window.addEventListener("scroll", schedule, { passive: true });
      window.addEventListener("resize", schedule);
      window.addEventListener("hashchange", schedule);
      window.addEventListener("pageshow", schedule);
      document.addEventListener("toggle", schedule, true);
      if (document.fonts) document.fonts.ready.then(schedule);
      update();
    }
  }

  // Open the step a line anchor points into (#step-4-L120).
  var m = location.hash.match(/^#step-(\d+)(-L\d+)?$/);
  if (m) {
    var li = document.getElementById("step-" + m[1]);
    var d = li && $("details", li);
    if (d) d.open = true;
    var el = document.getElementById(location.hash.slice(1));
    if (el) el.scrollIntoView({ block: "center" });
  }

  // Search as you type on /search: replaces the results region, keeps the address in step.
  var live = $("input[data-live]");
  if (live && window.fetch) {
    var region = document.getElementById(live.getAttribute("data-live"));
    var form = live.form, timer, last = live.value;
    var run = function () {
      var params = new URLSearchParams(new FormData(form));
      var qs = params.toString();
      if (qs === last) return;
      last = qs;
      fetch("/search?" + qs + "&partial=1", { headers: { Accept: "text/html" } })
        .then(function (r) { return r.ok ? r.text() : null; })
        .then(function (html) {
          if (html === null) return;
          region.innerHTML = html;
          history.replaceState(null, "", "/search?" + qs);
          var count = $(".count", region), status = document.getElementById("results-status");
          if (status) status.textContent = count ? count.textContent : "";
        })
        .catch(function () {});
    };
    live.addEventListener("input", function () { clearTimeout(timer); timer = setTimeout(run, 220); });
    all("select", form).forEach(function (s) { s.addEventListener("change", run); });
  }

  // A run in progress: follow its steps through server-sent events. Steps that start later are
  // added to the list. When QED has recorded the run, its page replaces this one in place.
  var runEl = $("[data-live-run]");
  if (runEl && window.EventSource) {
    var es = new EventSource(runEl.getAttribute("data-live-run"));
    var said = $("#run-live");
    var list = $("ol.steps", runEl), count = $("#run-steps", runEl);
    if (said) said.textContent = "This run is in progress. This page follows it and shows the result when QED has recorded it.";
    var el = function (tag, cls, text) {
      var e = document.createElement(tag);
      if (cls) e.className = cls;
      if (text) e.textContent = text;
      return e;
    };
    var addStep = function (s) {
      var li = el("li"), d = el("details"), sum = el("summary"), meta = el("span", "smeta");
      var k = el("i", "k " + s["class"]);
      k.setAttribute("aria-hidden", "true");
      li.id = "step-" + s.index;
      meta.appendChild(el("span", "sstatus", s.status));
      sum.appendChild(k);
      sum.appendChild(el("span", "sname", s.index + ". " + s.name));
      sum.appendChild(el("span", "sdur", s.duration));
      sum.appendChild(meta);
      var body = el("div", "stepbody stack");
      body.appendChild(el("p", "small muted", "This step's log shows here once QED has recorded the run."));
      d.appendChild(sum);
      d.appendChild(body);
      li.appendChild(d);
      list.appendChild(li);
      var empty = document.getElementById("steps-empty");
      if (empty) empty.remove();
      return li;
    };
    es.addEventListener("steps", function (e) {
      var data = JSON.parse(e.data || "{}");
      (data.steps || []).forEach(function (s) {
        var li = document.getElementById("step-" + s.index);
        var added = !li && list;
        if (added) li = addStep(s);
        if (!li) return;
        var k = $(".k", li), st = $(".sstatus", li), name = $(".sname", li), dur = $(".sdur", li);
        if (st && (added || st.textContent !== s.status)) {
          st.textContent = s.status;
          if (said && name) said.textContent = name.textContent + ": " + s.status + ".";
        }
        if (k) k.className = "k " + s["class"];
        if (dur && s.duration) dur.textContent = s.duration;
      });
      if (count && data.total !== undefined) count.textContent = data.passed + " of " + data.total + " steps passed";
    });
    var finished = function (url) {
      if (!said) return;
      said.textContent = "The run has finished. ";
      var a = el("a", "", "Open its result and logs.");
      a.href = url;
      said.appendChild(a);
    };
    es.addEventListener("done", function (e) {
      es.close();
      var data = JSON.parse(e.data || "{}");
      var url = data.url || location.pathname;
      if (!window.fetch || !window.DOMParser) return finished(url);
      if (said) said.textContent = "The run has finished. Loading its result.";
      fetch(url, { headers: { Accept: "text/html" } })
        .then(function (r) { return r.ok ? r.text().then(function (t) { return [r.url, t]; }) : null; })
        .then(function (res) {
          var doc = res && new DOMParser().parseFromString(res[1], "text/html");
          var next = doc && doc.querySelector("article[aria-labelledby='h-run']");
          if (!next) return finished(url);
          // Keep focus where the reader was, and keep the live region so the result is announced.
          var active = document.activeElement, holder = null;
          if (active && runEl.contains(active)) holder = active.closest("[id]");
          var row = $(".runhead .row", next);
          if (said && row) row.parentNode.insertBefore(said, row.nextSibling);
          runEl.replaceWith(next);
          // The recorded run has an id of its own: the breadcrumb names it too.
          var crumbs = $("nav.crumbs"), nextCrumbs = doc.querySelector("nav.crumbs");
          if (crumbs && nextCrumbs) crumbs.replaceWith(nextCrumbs);
          document.title = doc.title;
          history.replaceState(null, "", new URL(res[0]).pathname + location.hash);
          initCopy(next);
          initFind(next);
          var result = $("#run-result", next);
          if (said) said.textContent = "The run has finished: " + (result ? result.textContent.trim() : data.result) + ".";
          if (active && runEl.contains(active)) {
            var target = holder && document.getElementById(holder.id);
            if (target && target.tagName === "LI") target = $("summary", target);
            if (!target || !next.contains(target)) {
              target = $("#h-run", next);
              target.setAttribute("tabindex", "-1");
            }
            target.focus();
          }
        })
        .catch(function () { finished(url); });
    });
  }
})();
