// QED: the one script. Every page works without it.
(function () {
  "use strict";
  var $ = function (s, r) { return (r || document).querySelector(s); };
  var all = function (s, r) { return Array.prototype.slice.call((r || document).querySelectorAll(s)); };

  // Copy: data-copy="id" copies #id's text, data-copy-text a value, data-copy-url a response,
  // written in the click as Safari needs. If that fails, the link is followed.
  var initCopy = function (root) {
    all("[data-copy],[data-copy-text],[data-copy-url]", root).forEach(function (b) {
      var id = b.getAttribute("data-copy"), target = id && document.getElementById(id), url = b.getAttribute("data-copy-url");
      if ((id && !target) || !navigator.clipboard) return;
      b.hidden = false;
      var label = b.innerHTML, name = b.getAttribute("aria-label"), cb = navigator.clipboard;
      var say = function (t) { b.textContent = t; if (name) b.setAttribute("aria-label", t); };
      b.addEventListener("click", function (e) {
        e.preventDefault();
        var text = !target ? b.getAttribute("data-copy-text") : target.classList.contains("log")
          ? all(".ln > span", target).map(function (s) { return s.textContent; }).join("\n")
          : target.textContent;
        var got = url && fetch(url).then(function (r) { if (!r.ok) throw r; return r.text(); });
        (!url ? cb.writeText(text) : window.ClipboardItem
          ? cb.write([new ClipboardItem({ "text/plain": got.then(function (t) { return new Blob([t], { type: "text/plain" }); }) })])
          : got.then(function (t) { return cb.writeText(t); })).then(function () {
          say("Copied");
          setTimeout(function () { b.innerHTML = label; if (name) b.setAttribute("aria-label", name); }, 1600);
        }, function () { if (url && b.href) location.href = b.href; else say("Copy failed"); });
      });
    });
  };

  // details.menu closes on a click or focus outside it, and on Escape.
  document.addEventListener("click", function (e) {
    all("details.menu[open]").forEach(function (d) { if (!d.contains(e.target)) d.open = false; });
  });
  document.addEventListener("focusout", function (e) {
    var d = e.target.closest && e.target.closest("details.menu[open]");
    if (d && e.relatedTarget && !d.contains(e.relatedTarget)) d.open = false;
  });
  document.addEventListener("keydown", function (e) {
    var d = e.key === "Escape" && e.target.closest && e.target.closest("details.menu[open]");
    if (d) { d.open = false; $("summary", d).focus(); }
  });

  // Signing out forgets the course tasks this browser saw solved (learn.js).
  all('form[action="/auth/sign-out"]').forEach(function (f) {
    f.addEventListener("submit", function () {
      try {
        for (var i = localStorage.length - 1; i >= 0; i--) {
          var k = localStorage.key(i);
          if (/^qed-learn:[^:]+:done$/.test(k)) localStorage.removeItem(k);
        }
      } catch (e) {}
    });
  });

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

  // Passkeys on /auth. Without WebAuthn the buttons stay hidden.
  var b64u = {
    enc: function (buf) {
      var s = "";
      new Uint8Array(buf).forEach(function (b) { s += String.fromCharCode(b); });
      return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
    },
    dec: function (s) {
      s = s.replace(/-/g, "+").replace(/_/g, "/");
      while (s.length % 4) s += "=";
      var b = atob(s), a = new Uint8Array(b.length);
      for (var i = 0; i < b.length; i++) a[i] = b.charCodeAt(i);
      return a.buffer;
    }
  };
  var postJson = function (url, body) {
    return fetch(url, {
      method: "POST", credentials: "same-origin",
      headers: { "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify(body)
    }).then(function (r) {
      return r.json().then(function (j) { if (!r.ok) throw new Error(j.error || "That did not work."); return j; });
    });
  };
  all("button[data-passkey]").forEach(function (btn) {
    if (!window.PublicKeyCredential || !navigator.credentials || !window.fetch) return;
    btn.hidden = false;
    var note = document.getElementById("au-passkey-note");
    var say = function (t) { if (note) { note.textContent = t; note.hidden = false; } };
    btn.addEventListener("click", function () {
      var purpose = btn.getAttribute("data-passkey");
      btn.disabled = true;
      postJson("/auth/passkey/options", { purpose: purpose }).then(function (o) {
        o.challenge = b64u.dec(o.challenge);
        if (purpose === "register") {
          o.user.id = b64u.dec(o.user.id);
          o.excludeCredentials = (o.excludeCredentials || []).map(function (c) {
            return { type: c.type, id: b64u.dec(c.id) };
          });
          return navigator.credentials.create({ publicKey: o }).then(function (c) {
            return postJson("/auth/passkey/register", {
              clientDataJSON: b64u.enc(c.response.clientDataJSON),
              attestationObject: b64u.enc(c.response.attestationObject)
            });
          }).then(function () {
            if (btn.getAttribute("data-next") === "/settings") location.assign("/settings");
            else say("Passkey added. Next time, sign in with it.");
          });
        }
        return navigator.credentials.get({ publicKey: o }).then(function (c) {
          return postJson("/auth/passkey/sign-in", {
            id: b64u.enc(c.rawId),
            clientDataJSON: b64u.enc(c.response.clientDataJSON),
            authenticatorData: b64u.enc(c.response.authenticatorData),
            signature: b64u.enc(c.response.signature)
          });
        }).then(function (j) { if (/^\/(?!\/)[A-Za-z0-9\/._@~-]*$/.test(j.url)) location.assign(j.url); });
      }).catch(function (e) {
        say(e && e.name === "NotAllowedError" ? "The passkey request was cancelled or timed out." : (e && e.message) || "That did not work.");
      }).then(function () { btn.disabled = false; });
    });
  });

  // The header says who is signed in: pages are cached for everyone, so it asks. The copper home
  // is only sent to visitors who are not signed in.
  var signIn = $('header nav a[href="/auth"]');
  if (signIn && window.fetch && !document.getElementById("qed-home")) {
    fetch("/auth/me", { credentials: "same-origin", headers: { Accept: "application/json" } })
      .then(function (r) { return r.status === 200 ? r.json() : null; })
      .then(function (me) {
        if (!me || !/^[a-z0-9-]{2,39}$/.test(me.handle)) return;
        signIn.textContent = "@" + me.handle;
        signIn.setAttribute("href", me.url);
        var newProof = $("header nav a[data-new-proof]");
        if (newProof) newProof.hidden = false;
        // On your own profile, the link to choose what it pins.
        all("[data-own]").forEach(function (a) {
          if (a.getAttribute("data-own") === me.handle) a.hidden = false;
        });
        // Follow buttons say whether this account follows the page already.
        all("form[data-follow]").forEach(function (f) {
          // On your own page, settings instead of following yourself.
          if (f.getAttribute("data-follow") === me.handle) {
            var s = document.createElement("a");
            if (f.closest(".pf-side")) {
              s.href = "/settings#profile";
              s.className = "pf-edit";
              s.textContent = "Edit profile";
            } else {
              s.href = "/settings";
              s.className = "pf-settings";
              s.textContent = "Settings";
            }
            f.replaceWith(s);
            return;
          }
          if ((me.follows || []).indexOf(f.getAttribute("data-follow")) < 0) return;
          var b = $("button", f), v = $('input[name="follow"]', f);
          if (!b || !v) return;
          v.value = "0";
          b.textContent = "Following";
          b.setAttribute("aria-pressed", "true");
        });
      })
      .catch(function () {});
  }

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

  // A fragment opens the details it names.
  function openHash() { var t = document.getElementById(location.hash.slice(1)); if (t && t.open === false) t.open = true; }
  openHash(); window.addEventListener("hashchange", openHash);

  // Suggestions in the ARIA combobox pattern: searches, theorems, fields and statement search.
  // pick(kind, value, url): kind is q (search), t (theorem), f (field) or s (statement search).
  var initSuggest = function (input, pick) {
    if (!input || !input.form || !window.fetch || !window.JSON) return;
    var form = input.form, id = input.id + "-sg";
    var box = document.createElement("div");
    box.className = "sg"; box.id = id; box.hidden = true;
    box.setAttribute("role", "listbox");
    box.setAttribute("aria-label", "Suggestions");
    form.appendChild(box);
    form.classList.add("sg-host");
    input.setAttribute("role", "combobox");
    input.setAttribute("aria-autocomplete", "list");
    input.setAttribute("aria-expanded", "false");
    input.setAttribute("aria-controls", id);
    var typed = input.value, options = [], active = -1, timer, ctl, cache = {}, shown = null;
    var node = function (tag, cls, text) {
      var e = document.createElement(tag);
      if (cls) e.className = cls;
      if (text) e.textContent = text;
      return e;
    };
    var open = function (yes) {
      box.hidden = !yes;
      input.setAttribute("aria-expanded", yes ? "true" : "false");
      if (!yes) { active = -1; input.removeAttribute("aria-activedescendant"); }
    };
    var setActive = function (i) {
      active = i;
      options.forEach(function (o, k) {
        o.classList.toggle("on", k === i);
        o.setAttribute("aria-selected", k === i ? "true" : "false");
      });
      if (i < 0) { input.removeAttribute("aria-activedescendant"); input.value = typed; return; }
      input.setAttribute("aria-activedescendant", options[i].id);
      input.value = options[i].getAttribute("data-kind") === "q" ? options[i].getAttribute("data-value") : typed;
    };
    var render = function (d) {
      // The same answer again keeps the row the reader is on.
      if (d === shown && !box.hidden) return;
      shown = d;
      box.innerHTML = ""; options = []; active = -1;
      var t = typed.trim(), lower = t.toLowerCase();
      var rows = function (list, kind, value, text) {
        return (list || []).map(function (x) { return { kind: kind, value: x[value], text: x[text], url: x.url }; });
      };
      var searches = rows(d.completions, "q", "q", "q");
      var theorems = rows(d.theorems, "t", "name", "name");
      (d.theorems || []).forEach(function (x, i) { theorems[i].project = x.project_name; theorems[i].used = x.used_by; theorems[i].status = x.status; });
      var fields = rows(d.fields, "f", "id", "name");
      var statement = d.statement_search ? [{ kind: "s", value: t, text: "Search by Lean statement", url: d.statement_search }] : [];
      // At most eight rows; theorems give way first.
      var room = 8 - fields.length - statement.length;
      searches = searches.slice(0, Math.min(searches.length, Math.max(room - Math.min(theorems.length, 2), 2)));
      theorems = theorems.slice(0, Math.max(room - searches.length, 0));
      var nameFirst = /[._]/.test(t) && !/\s/.test(t);
      var groups = nameFirst ? [["Theorems", theorems], ["Searches", searches]] : [["Searches", searches], ["Theorems", theorems]];
      groups.push(["Fields", fields], ["", statement]);
      groups.forEach(function (g, gi) {
        if (!g[1].length) return;
        var group = node("div", "sg-g");
        group.setAttribute("role", "group");
        if (g[0]) {
          var h = node("div", "sg-h", g[0]);
          h.id = id + "-g" + gi;
          h.setAttribute("role", "presentation");
          group.appendChild(h);
          group.setAttribute("aria-labelledby", h.id);
        } else {
          group.setAttribute("aria-label", "Statement search");
        }
        g[1].forEach(function (s) {
          var o = node("div", "sg-o sg-" + s.kind);
          o.id = id + "-" + options.length;
          o.setAttribute("role", "option");
          o.setAttribute("aria-selected", "false");
          o.setAttribute("data-kind", s.kind);
          o.setAttribute("data-value", s.value);
          o.setAttribute("data-url", s.url);
          var label = node(s.kind === "t" ? "code" : "span");
          if (s.kind === "q" && lower && s.text.toLowerCase().indexOf(lower) === 0) {
            // The part that completes what was typed carries the weight.
            label.appendChild(document.createTextNode(s.text.slice(0, t.length)));
            label.appendChild(node("b", "", s.text.slice(t.length)));
          } else if (s.kind === "q") {
            label.appendChild(node("b", "", s.text));
          } else if (s.kind === "t" && lower && s.text.toLowerCase().indexOf(lower) >= 0) {
            var at = s.text.toLowerCase().indexOf(lower);
            label.appendChild(document.createTextNode(s.text.slice(0, at)));
            label.appendChild(node("b", "", s.text.slice(at, at + t.length)));
            label.appendChild(document.createTextNode(s.text.slice(at + t.length)));
          } else {
            label.textContent = s.text;
          }
          if (s.kind === "t") {
            // The cards' mark, with the status in words for screen readers.
            var ok = s.status === "verified", st = node("span", ok ? "" : "cond"), mk = node("i", "xp-mark");
            mk.setAttribute("aria-hidden", "true");
            st.appendChild(mk);
            st.appendChild(node("span", "sr-only", ok ? "Verified, " : "Conditional, "));
            o.appendChild(st);
          }
          o.appendChild(label);
          if (s.kind === "t") {
            o.appendChild(node("span", "sg-p", s.project));
            if (s.used) o.appendChild(node("span", "sg-u", "used by " + s.used.toLocaleString("en-US")));
          }
          group.appendChild(o);
          options.push(o);
        });
        box.appendChild(group);
      });
      open(options.length > 0 && document.activeElement === input);
    };
    var ask = function (text) {
      var key = text.replace(/^\s+/, "").slice(0, 120);
      if (key.trim().length < 2) { box.innerHTML = ""; options = []; shown = null; open(false); return; }
      var w = form.elements.project, u = "/api/v1/suggest?q=" + encodeURIComponent(key) + (w ? "&project=" + encodeURIComponent(w.value) : "");
      if (cache[u]) { render(cache[u]); return; }
      if (ctl) ctl.abort();
      ctl = window.AbortController ? new AbortController() : null;
      fetch(u, { headers: { Accept: "application/json" }, signal: ctl ? ctl.signal : undefined })
        .then(function (r) { return r.ok ? r.json() : null; })
        .then(function (d) {
          if (!d) return;
          cache[u] = d;
          if (input.value === text) render(d);
        })
        .catch(function () {});
    };
    var choose = function (o) {
      var kind = o.getAttribute("data-kind"), value = o.getAttribute("data-value");
      open(false);
      input.value = kind === "q" ? value : typed;
      typed = input.value;
      pick(kind, value, o.getAttribute("data-url"));
    };
    input.addEventListener("input", function () {
      typed = input.value;
      clearTimeout(timer);
      timer = setTimeout(function () { ask(input.value); }, 90);
    });
    input.addEventListener("focus", function () { if (input.value.trim().length >= 2) ask(input.value); });
    input.addEventListener("blur", function () { open(false); });
    input.addEventListener("keydown", function (e) {
      var shown = !box.hidden;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        if (!options.length) return;
        e.preventDefault();
        if (!shown) { open(true); return; }
        var n = options.length, i = active;
        // Past the last row the field holds what was typed.
        if (e.key === "ArrowDown") i = i + 1 >= n ? -1 : i + 1;
        else i = i < 0 ? n - 1 : i - 1;
        setActive(i);
      } else if (e.key === "Enter" && shown && active >= 0) {
        e.preventDefault();
        e.stopImmediatePropagation();
        choose(options[active]);
      } else if (e.key === "Enter") {
        open(false);
      } else if (e.key === "Escape" && shown) {
        e.preventDefault();
        e.stopImmediatePropagation();
        input.value = typed;
        open(false);
      }
    });
    // Keep the focus in the field while a row is clicked.
    box.addEventListener("mousedown", function (e) { e.preventDefault(); });
    box.addEventListener("click", function (e) {
      var o = e.target.closest("[role=option]");
      if (o) choose(o);
    });
    form.addEventListener("submit", function () { open(false); });
  };

  // Explore: load the list in place, keep the address in step, open the filters as a sheet on
  // narrow screens, and report a search the reader stayed on for the week's popular searches.
  var xinput = document.getElementById("xq"), xform = xinput && xinput.form;
  var xregion = document.getElementById("xp-live"), xroot = document.getElementById("qed-explore");
  var xwired = false;
  if (xform && xregion && xroot && window.fetch && window.URLSearchParams && window.history.pushState) {
    document.documentElement.classList.add("xp-js");
    xwired = true;
    var xtimer, xreport, xctl, xseq = 0, xreported = "";
    var current = function () { return new URLSearchParams(location.search); };
    var addressOf = function (p) { p.delete("partial"); var s = p.toString(); return "/explore" + (s ? "?" + s : ""); };
    var keepInForm = function (p) {
      all("input[type=hidden]", xform).forEach(function (h) { h.remove(); });
      ["field", "status", "since", "sort", "project"].forEach(function (k) {
        var v = p.get(k);
        if (!v || (k === "sort" && v === "best")) return;
        var h = document.createElement("input");
        h.type = "hidden"; h.name = k; h.value = v;
        xform.appendChild(h);
      });
    };
    var sheetOpen = function () { return xroot.classList.contains("xp-sheet"); };
    var setSheet = function (open, focus) {
      xroot.classList.toggle("xp-sheet", open);
      var b = $("[data-filters]", xregion);
      if (b) b.setAttribute("aria-expanded", open ? "true" : "false");
      document.body.style.overflow = open ? "hidden" : "";
      if (focus) {
        var target = open ? $("#xp-rail [data-close]", xregion) : b;
        if (target) target.focus();
      }
    };
    var wire = function () {
      var b = $("[data-filters]", xregion);
      if (b) { b.hidden = false; b.setAttribute("aria-expanded", sheetOpen() ? "true" : "false"); }
      initCopy(xregion);
    };
    var load = function (p, how) {
      // how: "push" a new entry, "replace" this one, or "append" the next page to the list.
      var seq = ++xseq;
      if (xctl && how !== "append") xctl.abort();
      var ctl = window.AbortController ? new AbortController() : null;
      if (how !== "append") xctl = ctl;
      var fp = new URLSearchParams(p); fp.set("partial", "1");
      xregion.setAttribute("aria-busy", "true");
      return fetch("/explore?" + fp.toString(), { headers: { Accept: "text/html" }, signal: ctl ? ctl.signal : undefined })
        .then(function (r) { return r.ok ? r.text() : null; })
        .then(function (html) {
          if (seq !== xseq && how !== "append") return;
          xregion.removeAttribute("aria-busy");
          if (html === null) { location.href = addressOf(p); return; }
          if (how === "append") {
            var doc = new DOMParser().parseFromString("<div>" + html + "</div>", "text/html");
            var list = $("[data-list]", xregion), more = $(".xp-pager", xregion);
            var items = all("[data-list] > li", doc);
            if (list) items.forEach(function (li) { list.appendChild(document.adoptNode(li)); });
            var nextMore = $(".xp-pager", doc);
            if (more) { if (nextMore) more.replaceWith(document.adoptNode(nextMore)); else more.remove(); }
            initCopy(list || xregion);
            var first = items[0] && $(".xp-name a", items[0]);
            if (first) first.focus();
            return;
          }
          var active = document.activeElement, key = active && active.getAttribute && active.getAttribute("data-k");
          xregion.innerHTML = html;
          var address = addressOf(p);
          if (how === "push") history.pushState(null, "", address); else history.replaceState(null, "", address);
          keepInForm(p);
          document.title = (p.get("q") ? "Explore: " + p.get("q") : "Explore") + " · QED";
          wire();
          if (key) {
            var again = $('[data-k="' + key.replace(/"/g, '\\"') + '"]', xregion);
            if (again) {
              var more = again.closest("details");
              if (more) more.open = true;
              again.focus();
            }
          }
        })
        .catch(function () { xregion.removeAttribute("aria-busy"); });
    };
    var report = function (q) {
      clearTimeout(xreport);
      if (!q || q === xreported || !navigator.sendBeacon) return;
      xreport = setTimeout(function () {
        if (xinput.value.trim() !== q) return;
        xreported = q;
        navigator.sendBeacon("/explore/searches", new URLSearchParams({ q: q }));
      }, 2500);
    };
    var typed = function () {
      var p = current(), q = xinput.value.trim();
      if (q) p.set("q", q); else p.delete("q");
      p.delete("after");
      p.delete("verbatim");
      if (!q && p.get("sort") === "best") p.delete("sort");
      load(p, "replace");
      report(q);
    };
    initSuggest(xinput, function (kind, value, url) {
      if (kind === "q") {
        clearTimeout(xtimer);
        var p = current();
        p.set("q", value); p.delete("after"); p.delete("verbatim");
        load(p, "push");
        report(value);
        return;
      }
      if (kind === "f") { xinput.value = ""; load(new URLSearchParams({ field: value }), "push"); return; }
      location.href = url;
    });
    xinput.addEventListener("input", function () { clearTimeout(xtimer); xtimer = setTimeout(typed, 200); });
    xinput.addEventListener("keydown", function (e) {
      if (e.key === "Escape" && xinput.value) { e.preventDefault(); xinput.value = ""; clearTimeout(xtimer); typed(); }
    });
    xform.addEventListener("submit", function (e) {
      e.preventDefault();
      clearTimeout(xtimer);
      var p = new URLSearchParams(new FormData(xform));
      if (!xinput.value.trim()) p.delete("q");
      load(p, "push");
      var q = xinput.value.trim();
      if (q && q !== xreported && navigator.sendBeacon) { xreported = q; navigator.sendBeacon("/explore/searches", new URLSearchParams({ q: q })); }
    });
    xregion.addEventListener("click", function (e) {
      var closer = e.target.closest("[data-close]");
      if (closer) { setSheet(false, true); return; }
      if (e.target.closest("[data-filters]")) { setSheet(!sheetOpen(), true); return; }
      var a = e.target.closest("a[href]");
      if (!a || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      var u = new URL(a.href, location.href);
      if (u.origin !== location.origin || u.pathname !== "/explore") return;
      e.preventDefault();
      var p = new URLSearchParams(u.search);
      if (a.hasAttribute("data-more")) { load(p, "append"); return; }
      xinput.value = p.get("q") || "";
      load(p, "push");
    });
    document.addEventListener("keydown", function (e) {
      if (e.key === "Escape" && sheetOpen()) setSheet(false, true);
    });
    window.addEventListener("popstate", function () {
      var p = current();
      xinput.value = p.get("q") || "";
      load(p, "replace");
    });
    wire();
  }

  // Other search fields: a search runs on explore; a suggestion opens its page.
  all("input[data-suggest]").forEach(function (input) {
    if (xwired && input === xinput) return;
    initSuggest(input, function (kind, value, url) {
      if (kind === "q") input.form.submit();
      else location.href = url;
    });
  });

  // "/" outside a text field focuses the search field. Some layouts need Shift for "/".
  document.addEventListener("keydown", function (e) {
    var t = e.target;
    if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented) return;
    if (t.isContentEditable || (t.closest && t.closest("input, textarea, select"))) return;
    var field = all("input[data-suggest]").filter(function (i) { return i.getClientRects().length; })[0];
    if (!field) return;
    e.preventDefault();
    field.focus();
    field.select();
  });

  // A live run follows its steps through server-sent events until QED records it.
  var runEl = $("[data-live-run]");
  if (runEl && window.EventSource) {
    var es = new EventSource(runEl.getAttribute("data-live-run"));
    var said = $("#run-live");
    var count = $("#run-steps", runEl);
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
      sum.appendChild(el("span", "sname", s.label || s.name));
      sum.appendChild(meta);
      sum.appendChild(el("span", "sdur", s.duration));
      var body = el("div", "stepbody stack");
      body.appendChild(el("p", "small muted", "This step's log shows here once QED has recorded the run."));
      d.appendChild(sum);
      d.appendChild(body);
      li.appendChild(d);
      var list = $('ol[data-group="' + s.group + '"]', runEl) || $("ol.steps", runEl);
      // An independent step can start before a step with a lower index.
      var next = Array.prototype.find.call(list.children, function (row) {
        return Number(row.id.slice(5)) > s.index;
      });
      list.insertBefore(li, next || null);
      var empty = document.getElementById("steps-empty");
      if (empty) empty.remove();
      return li;
    };
    es.addEventListener("steps", function (e) {
      var data = JSON.parse(e.data || "{}");
      (data.steps || []).forEach(function (s) {
        var li = document.getElementById("step-" + s.index);
        var added = !li;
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
      if (count && data.total >= 0) count.textContent = data.passed + " of " + data.total + " steps passed";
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
          // Keep focus, and the live region so the result is announced.
          var active = document.activeElement, holder = null;
          if (active && runEl.contains(active)) holder = active.closest("[id]");
          var hd = $("header", next);
          if (said && hd) hd.appendChild(said);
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

// Settings: a live count for the biography and the pinned results.
(function () {
  var bio = document.querySelector("textarea[data-count]");
  if (bio) {
    var out = document.getElementById(bio.getAttribute("data-count"));
    var show = function () {
      if (!out) return;
      out.hidden = false;
      out.textContent = bio.value.length + " of 160 used.";
    };
    bio.addEventListener("input", show);
    show();
  }
  var form = document.getElementById("pins-form");
  if (form) {
    var boxes = form.querySelectorAll("input[data-pin]");
    var kept = form.querySelectorAll("input[data-kept]").length;
    var max = parseInt(form.getAttribute("data-max"), 10) || 6;
    var count = document.getElementById("pn-count");
    var update = function () {
      var n = kept;
      for (var i = 0; i < boxes.length; i++) if (boxes[i].checked) n++;
      if (count) count.textContent = n + " of " + max + " chosen";
      for (var j = 0; j < boxes.length; j++) boxes[j].disabled = n >= max && !boxes[j].checked;
    };
    form.addEventListener("change", update);
    update();
  }
  // Home: below 768 px a row of projects and runs scrolls sideways, and is then a named region
  // that takes focus, so that the keyboard can scroll it.
  Array.prototype.forEach.call(document.querySelectorAll(".hm-row"), function (row) {
    var mark = function () {
      if (row.scrollWidth > row.clientWidth + 1) {
        row.tabIndex = 0;
        row.setAttribute("role", "region");
        row.setAttribute("aria-label", "Your projects and runs");
      } else {
        row.removeAttribute("tabindex");
        row.removeAttribute("role");
        row.removeAttribute("aria-label");
      }
    };
    mark();
    window.addEventListener("resize", mark);
  });
})();
