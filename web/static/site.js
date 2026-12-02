// QED: the one script. Copy buttons, find-in-log, search as you type, and live run updates.
// Every page works without it.
(function () {
  "use strict";
  var $ = function (s, r) { return (r || document).querySelector(s); };
  var all = function (s, r) { return Array.prototype.slice.call((r || document).querySelectorAll(s)); };

  // Copy buttons: <button data-copy="id"> copies the text of #id.
  all("button[data-copy]").forEach(function (b) {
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

  // Find in a log: highlights matching lines and jumps to the first.
  all("input[data-find]").forEach(function (inp) {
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

  // A run in progress: follow its steps through server-sent events.
  var runEl = $("[data-live-run]");
  if (runEl && window.EventSource) {
    var es = new EventSource(runEl.getAttribute("data-live-run"));
    var said = $("#run-live");
    var apply = function (e) {
      var data = JSON.parse(e.data || "{}");
      (data.steps || []).forEach(function (s) {
        var li = document.getElementById("step-" + s.index);
        if (!li) return;
        var k = $(".k", li), st = $(".sstatus", li), name = $(".sname", li);
        if (st && st.textContent !== s.status) {
          st.textContent = s.status;
          if (said && name) said.textContent = name.textContent + ": " + s.status + ".";
        }
        if (k) k.className = "k " + s["class"];
      });
    };
    es.addEventListener("steps", apply);
    es.addEventListener("done", function (e) {
      apply(e);
      es.close();
      if (said) {
        said.textContent = "The run has finished. ";
        var a = document.createElement("a");
        a.href = location.pathname;
        a.textContent = "Reload the page for its result and logs.";
        said.appendChild(a);
      }
    });
  }
})();
