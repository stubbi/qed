/* QED static lint: the browser and Node side of qedlib/lint.py, driven by the same policy file
   (policy/qed-strict-1.json; the page gets it inside boot.js). Pure functions, no DOM, no globals read.
     browser:  window.QedLint.lint(source, policy)
     Node:     require('./lint.js').lint(source, policy)
   Both implementations build every regular expression from the templates in policy.matching and from nothing
   else. Those templates use only constructs that mean the same in Python's `re` and in JavaScript without the
   `u` flag (no ^ $ . \s \b; \uXXXX escapes), so the two sides cannot drift apart by dialect.
   tests/test_lint_parity.py compares them on real proofs and on adversarial strings.
   The lint is advice: the verifier assumes a submission can get past it. */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module && module.exports) module.exports = api;
  else root.QedLint = api;
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  /* ---- scanner -------------------------------------------------------------------------------------
     Lean's lexical rules, as policy.matching.scanner describes them: block comments nest and nothing inside
     them is special; `--` and strings count only in code; a backslash escapes any one character, a newline
     included (string gaps); '"' and '\"' are character literals; a `"` with no closing quote stays and
     scanning goes on after it. Comments become their newlines, strings become "" plus their newlines, so
     line numbers survive. One regex walk, linear in the size of the file. */
  function stripComments(src) {
    src = String(src);
    var code = /\/-|--|'\\?"'|"/g, cmt = /\/-|-\//g, str = /"(?:\\[\s\S]|[^"\\])*"/y, out = '', pos = 0, n = src.length, m, c, j;
    function nl(a, b) { var k = 0; for (var i = src.indexOf('\n', a); i >= 0 && i < b; i = src.indexOf('\n', i + 1)) k++; return k ? '\n'.repeat(k) : ''; }
    for (;;) {
      code.lastIndex = pos; m = code.exec(src);
      if (!m) return out + src.slice(pos);
      out += src.slice(pos, m.index);
      if (m[0] === '/-') {
        var depth = 1; cmt.lastIndex = code.lastIndex;
        while (depth && (c = cmt.exec(src))) depth += c[0] === '/-' ? 1 : -1;
        j = depth ? n : cmt.lastIndex; out += nl(m.index, j); pos = j;
      } else if (m[0] === '--') { j = src.indexOf('\n', code.lastIndex); pos = j < 0 ? n : j; }
      else if (m[0] === '"') {
        str.lastIndex = m.index;
        if (str.exec(src)) { out += '""' + nl(m.index, str.lastIndex); pos = str.lastIndex; } else { out += '"'; pos = m.index + 1; }
      } else { out += m[0]; pos = code.lastIndex; }
    }
  }

  /* ---- patterns ------------------------------------------------------------------------------------ */
  function reEscape(s) { return String(s).replace(/[.*+?^${}()|[\]\\\/\-]/g, '\\$&'); }
  /* the keys of a list as one alternation: longest first, then by code point, as lint.py orders them */
  function words(keys) {
    return keys.slice().sort(function (a, b) { return b.length - a.length || (a < b ? -1 : a > b ? 1 : 0); }).map(reEscape).join('|');
  }
  /* The regular expression source for one template of policy.matching: {ident}, {word_left}, {word_right} and
     {space} are the character classes of that section; {words} is the keys of a list. Same steps as lint.py. */
  var CLASSES = ['ident', 'word_left', 'word_right', 'space'];
  function pattern(policy, name, list) {
    var m = policy.matching, p = String(m[name]);
    for (var i = 0; i < CLASSES.length; i++) if (typeof m[CLASSES[i]] === 'string') p = p.split('{' + CLASSES[i] + '}').join(m[CLASSES[i]]);
    return list ? p.split('{words}').join(words(list)) : p;
  }
  var cache = typeof WeakMap === 'function' ? new WeakMap() : null;
  function compile(policy) {
    var c = cache && cache.get(policy);
    if (c) return c;
    if (!policy || !policy.matching) throw new Error('lint: the policy has no matching section');
    var re = function (name, list) { return new RegExp(pattern(policy, name, list), 'g'); };
    c = {
      tok: re('tokens', Object.keys(policy.forbidden_tokens)),
      cmd: re('commands', Object.keys(policy.forbidden_commands)),
      pre: re('prefixed', Object.keys(policy.forbidden_prefixed)),
      sub: re('substrings', Object.keys(policy.forbidden_substrings)),
      opt: re('option'), imp: re('import'), decl: re('declaration'),
      space: new RegExp('[' + policy.matching.space + ']+', 'g')
    };
    if (cache) cache.set(policy, c);
    return c;
  }

  /* ---- measures ------------------------------------------------------------------------------------ */
  function codePoints(s) {
    var n = s.length;
    for (var i = 0; i + 1 < s.length; i++) { var a = s.charCodeAt(i); if (a >= 0xd800 && a <= 0xdbff) { var b = s.charCodeAt(i + 1); if (b >= 0xdc00 && b <= 0xdfff) { n--; i++; } } }
    return n;
  }
  function utf8Length(s) {
    var n = 0;
    for (var i = 0; i < s.length; i++) {
      var c = s.charCodeAt(i);
      if (c < 0x80) n += 1; else if (c < 0x800) n += 2;
      else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && s.charCodeAt(i + 1) >= 0xdc00 && s.charCodeAt(i + 1) <= 0xdfff) { n += 4; i++; }
      else n += 3;
    }
    return n;
  }
  /* code points that are neither comments nor whitespace: the "shortest proof" measure */
  function golfLength(code, policy) { return codePoints(String(code).replace(compile(policy).space, '')); }

  /* ---- lint -----------------------------------------------------------------------------------------
     lint(src, policy[, code]) -> {policy, ok, findings: [{rule, why, line}], imports, bytes, lines, golf, decls}
     One finding per rule, at its first position, in this order: tokens, #-commands, substrings, commands,
     options, size. One set of seen keys is shared by all of them, as in lint.py. */
  function lint(src, policy, code) {
    src = String(src);
    var c = compile(policy);
    if (code === undefined || code === null) code = stripComments(src);
    var findings = [], seen = Object.create(null), starts = null, m;
    function lineOf(p) {
      if (!starts) { starts = [0]; for (var i = code.indexOf('\n'); i >= 0; i = code.indexOf('\n', i + 1)) starts.push(i + 1); }
      var lo = 0, hi = starts.length - 1;
      while (lo < hi) { var mid = (lo + hi + 1) >> 1; if (starts[mid] <= p) lo = mid; else hi = mid - 1; }
      return lo + 1;
    }
    function add(key, rule, why, pos) { if (!seen[key]) { seen[key] = 1; findings.push({ rule: rule, why: why, line: lineOf(pos) }); } }
    function each(re, table) { re.lastIndex = 0; while ((m = re.exec(code))) add(m[0], m[0], table[m[0]], m.index); }
    each(c.tok, policy.forbidden_tokens);
    each(c.pre, policy.forbidden_prefixed);
    each(c.sub, policy.forbidden_substrings);
    each(c.cmd, policy.forbidden_commands);
    var allow = policy.set_option_allow || [];
    c.opt.lastIndex = 0;
    while ((m = c.opt.exec(code))) {
      var name = m[1], ok = false;
      for (var a = 0; a < allow.length; a++) if (name === allow[a] || (allow[a].slice(-1) === '.' && name.indexOf(allow[a]) === 0)) { ok = true; break; }
      if (!ok) add(name, 'set_option ' + name, 'option outside the allow-list', m.index);
    }
    var bytes = utf8Length(src), lim = policy.limits || {};
    if (bytes > lim.proof_bytes) findings.push({ rule: 'size', why: 'file larger than ' + lim.proof_bytes + ' bytes', line: 0 });
    var imports = []; c.imp.lastIndex = 0; while ((m = c.imp.exec(code))) imports.push(m[1]);
    var decls = 0; c.decl.lastIndex = 0; while (c.decl.exec(code)) decls++;
    var lines = 1; for (var i = src.indexOf('\n'); i >= 0; i = src.indexOf('\n', i + 1)) lines++;
    return { policy: policy.id, ok: !findings.length, findings: findings, imports: imports, bytes: bytes, lines: lines, golf: codePoints(code.replace(c.space, '')), decls: decls };
  }

  return { stripComments: stripComments, lint: lint, golfLength: golfLength, pattern: pattern, utf8Length: utf8Length };
});
