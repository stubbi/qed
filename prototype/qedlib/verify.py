"""The QED verifier: re-check a Lean proof against its registered statement and emit an attestation.

Threat model. The proof file is hostile. So is any statement module that does not come from the
registry's own store. Hostile code may run while Lean elaborates a file, and the static lint is
assumed to be bypassed. What a verdict rests on:

  * every Lean process runs in a sandbox: fresh pid, network, ipc and mount namespaces, an unprivileged
    user, a read-only file system with one writable work directory, resource limits, a time limit;
    when a stage ends, every process it started is gone;
  * the submission is elaborated exactly once, in that sandbox; its only product, one compiled module, is
    copied by the verifier into a directory the sandbox can never write (`sealed/`);
  * statement modules are compiled before the submission exists and are sealed the same way (`trusted/`);
  * the audit is a separate program that loads the sealed modules as data; no code of the submission
    runs in it, and the verifier reads exactly one report line that carries a fresh random token;
  * the kernel replay (`leanchecker`) re-checks every declaration of the sealed module.

Pipeline:

  1. lint        static pre-filter, policy/qed-strict-1.json           (no Lean process; advice)
  2. statement   compile the registered statement module(s)            (sandboxed) -> trusted/
  3. compile     compile the proof against them                         (sandboxed) -> sealed/
  4. audit       verifier/lean/QedAudit.lean on the sealed modules      (sandboxed, nothing writable)
  5. replay      leanchecker on the sealed module                       (sandboxed, nothing writable)

Results:
  pass   stages 1-4 passed (level A2); with stage 5 as well, level A3
  fail   the checker examined the submission and rejected it (level A0)
  fault  the run did not reach a verdict: the statement did not build, a time or memory limit was hit,
         the sandbox or the audit broke. A fault says nothing about the proof.
(A0/A1 are assigned at import; A4, Comparator with independent kernels, is a separate runner.)

What A3 does not exclude: a compiled module crafted to exploit a memory-safety bug in Lean's own
module loader. Only an independent checker working from an export (A4) addresses that.
"""
from __future__ import annotations
import datetime, json, os, platform, re, secrets, selectors, shutil, signal, stat, subprocess, tempfile, threading, time

from . import __version__, attest, hashing, l2s, lint as lintmod

HERE = os.path.dirname(os.path.abspath(__file__))
AUDIT_SRC = os.path.join(HERE, "..", "verifier", "lean", "QedAudit.lean")
SANDBOX_SH = os.path.join(HERE, "..", "verifier", "sandbox.sh")
NOBODY = 65534
CANDIDATES = ["QED.solution", "QED.disproof", "OMA.solution", "OMA.disproof"]
SUBMISSION = "QedSubmission"
SANDBOX_NAME = "pid+net+ipc+mount namespaces, read-only root, setpriv nobody, prlimit"
ORIGINS = ("registry", "imported", "submitted")

LIMIT_FSIZE = int(os.environ.get("QED_LIMIT_FSIZE", str(2 * 2 ** 30)))     # largest file a sandboxed process may write
LIMIT_NPROC = int(os.environ.get("QED_LIMIT_NPROC", "2048"))               # processes and threads of the sandbox user
LIMIT_AS = int(os.environ.get("QED_LIMIT_AS", "0"))                        # address space in bytes; 0 = no limit
LIMIT_OLEAN = int(os.environ.get("QED_LIMIT_OLEAN", str(2 * 2 ** 30)))     # largest compiled module the verifier accepts
OUT_HEAD, OUT_TAIL = 1 << 20, 1 << 18                                      # bytes of process output kept
HIDDEN = ("/tmp", "/var/tmp", "/dev/shm", "/run/lock")                     # private and empty inside the sandbox (verifier/sandbox.sh)


class Env:
    """A pinned verification environment: a Lake project directory (toolchain + dependencies)."""

    def __init__(self, path: str):
        self.path = os.path.abspath(path)
        with open(os.path.join(self.path, "lean-toolchain"), encoding="utf-8") as f:
            self.toolchain = f.read().strip()
        elan = os.environ.get("ELAN_HOME", os.path.expanduser("~/.elan"))
        self.tdir = os.path.join(elan, "toolchains", self.toolchain.replace("/", "--").replace(":", "---"))
        self.bin = os.path.join(self.tdir, "bin")
        if not os.path.exists(os.path.join(self.bin, "lean")):
            raise FileNotFoundError("toolchain %s is not installed under %s" % (self.toolchain, elan))
        self.lean_path = [os.path.join(self.tdir, "lib", "lean")]
        self.deps = {}
        man = os.path.join(self.path, "lake-manifest.json")
        if os.path.exists(man):
            with open(man, encoding="utf-8") as f:
                m = json.load(f)
            for p in m.get("packages", []):
                self.deps[p["name"]] = p.get("rev", "")
                lib = os.path.join(self.path, ".lake", "packages", p["name"], ".lake", "build", "lib", "lean")
                if os.path.isdir(lib):
                    self.lean_path.insert(0, lib)
        v = subprocess.run([os.path.join(self.bin, "lean"), "--version"], capture_output=True, text=True).stdout.strip()
        m = re.search(r"version ([^,]+),.*?commit ([0-9a-f]+)", v)
        self.lean_version, self.lean_commit = (m.group(1), m.group(2)) if m else (v, "")

    def describe(self) -> dict:
        d = {"toolchain": self.toolchain, "lean": self.lean_version, "lean_commit": self.lean_commit,
             "deps": self.deps, "platform": "%s-%s" % (platform.machine(), platform.system().lower())}
        d["env_sha256"] = hashing.digest_of(d)
        return d

    def read_only_dirs(self):
        """Directories the sandbox mounts read-only whatever their file modes say."""
        out = [self.tdir]
        for p in self.lean_path:
            if not (p + os.sep).startswith(self.tdir + os.sep) and p not in out:
                out.append(p)
        return [os.path.realpath(p) for p in out if os.path.isdir(p)]


# ---- sandbox --------------------------------------------------------------------------------------------
_TOOLS = ("unshare", "setpriv", "prlimit", "mount", "sh")
_SANDBOX_OK = None


def _sandbox_cmd(job: str, rw: str | None, cwd: str, ro_dirs, cmd):
    limits = ["prlimit", "--core=0", "--fsize=%d" % LIMIT_FSIZE, "--nproc=%d" % LIMIT_NPROC]
    if LIMIT_AS:
        limits.append("--as=%d" % LIMIT_AS)
    return (["unshare", "--net", "--pid", "--ipc", "--mount", "--fork", "--kill-child", "--mount-proc", "--",
             "/bin/sh", os.path.abspath(SANDBOX_SH), job, rw or "", cwd] + list(ro_dirs) + ["--"] + limits + ["--",
             "setpriv", "--reuid=%d" % NOBODY, "--regid=%d" % NOBODY, "--clear-groups", "--no-new-privs", "--inh-caps=-all", "--bounding-set=-all", "--"]
            + list(cmd))


def sandbox_available() -> bool:
    """True when this process can build the sandbox: root, util-linux tools, and a trial run that works."""
    global _SANDBOX_OK
    if _SANDBOX_OK is None:
        ok = hasattr(os, "geteuid") and os.geteuid() == 0 and all(shutil.which(t) for t in _TOOLS)
        if ok:
            probe = tempfile.mkdtemp(prefix="qed-probe-", dir=_job_root())
            try:
                os.chmod(probe, 0o755)
                r = _run(["true"], probe, {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin"}, 30, sandbox=(probe, None, []))
                ok = r["rc"] == 0
            finally:
                shutil.rmtree(probe, ignore_errors=True)
        _SANDBOX_OK = bool(ok)
    return _SANDBOX_OK


_sandbox_available = sandbox_available      # the name earlier callers used


def _job_root() -> str:
    return os.environ.get("QED_JOB_ROOT") or tempfile.gettempdir()


class _Capture:
    """Keeps the first OUT_HEAD and the last OUT_TAIL bytes of a stream, however much is written to it."""

    def __init__(self):
        self.head, self.tail, self.total = bytearray(), bytearray(), 0

    def add(self, data: bytes):
        self.total += len(data)
        room = OUT_HEAD - len(self.head)
        if room > 0:
            self.head += data[:room]; data = data[room:]
        if data:
            self.tail += data
            if len(self.tail) > OUT_TAIL:
                del self.tail[:len(self.tail) - OUT_TAIL]

    def text(self) -> str:
        dropped = self.total - len(self.head) - len(self.tail)
        mid = b"\n[... %d bytes of output dropped ...]\n" % dropped if dropped > 0 else b""
        return (bytes(self.head) + mid + bytes(self.tail)).decode("utf-8", "replace")


def _children(pid: int):
    try:
        with open("/proc/%d/task/%d/children" % (pid, pid)) as f:
            return [int(x) for x in f.read().split()]
    except (OSError, ValueError):
        out = []
        for d in os.listdir("/proc") if os.path.isdir("/proc") else []:
            if d.isdigit():
                try:
                    with open("/proc/%s/stat" % d) as f:
                        if int(f.read().rsplit(")", 1)[1].split()[1]) == pid:
                            out.append(int(d))
                except (OSError, ValueError, IndexError):
                    pass
        return out


def _kill(p):
    """Stop a stage for good. The child of `unshare` is the first process of the pid namespace: killing it
    makes the kernel kill every process in that namespace, whatever they did to hide."""
    for c in _children(p.pid):
        try:
            os.kill(c, signal.SIGKILL)
        except OSError:
            pass
    # os.kill, not Popen.kill: Popen.kill polls first and would reap the child, and _run reaps it itself (for its rusage)
    for send in (lambda: os.killpg(p.pid, signal.SIGKILL), lambda: os.kill(p.pid, signal.SIGKILL)):
        try:
            send()
        except OSError:
            pass


def _run(cmd, cwd, env, timeout, sandbox=None, split=False):
    """Run one process to its end or to the time limit.

    sandbox = (job directory, writable directory or None, read-only directories) or None for no isolation.
    Returns rc (124 on timeout, negative when a signal ended it), out (stdout, plus stderr unless split),
    err, wall_s, cpu_s, max_rss_mb. Output is bounded; a process cannot outlive this call.
    """
    full = _sandbox_cmd(sandbox[0], sandbox[1], cwd, sandbox[2], cmd) if sandbox else list(cmd)
    t0 = time.monotonic()
    p = subprocess.Popen(full, cwd="/" if sandbox else cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE if split else subprocess.STDOUT, start_new_session=True)
    caps = {p.stdout: _Capture()}
    if split:
        caps[p.stderr] = _Capture()
    sel = selectors.DefaultSelector()
    for f in caps:
        sel.register(f, selectors.EVENT_READ)
    deadline, timed_out, give_up = t0 + timeout, False, None
    while sel.get_map():
        now = time.monotonic()
        if not timed_out and now >= deadline:
            timed_out = True; _kill(p); give_up = now + 15
        if give_up is not None and now >= give_up:
            break                       # something still holds the pipe after the kill: stop listening to it
        for key, _ in sel.select(1.0 if timed_out else max(0.01, min(1.0, deadline - now))):
            data = os.read(key.fd, 1 << 16)
            if data:
                caps[key.fileobj].add(data)
            else:
                sel.unregister(key.fileobj)
    for f in caps:
        try:
            f.close()
        except OSError:
            pass
    cpu, rss = 0.0, 0
    while True:
        try:
            pid, status, ru = os.wait4(p.pid, os.WNOHANG)
        except ChildProcessError:           # something else reaped it; its exit status is unknown, which is not a success
            p.returncode = p.returncode if p.returncode is not None else -signal.SIGKILL
            break
        if pid:
            p.returncode = os.waitstatus_to_exitcode(status)
            cpu, rss = ru.ru_utime + ru.ru_stime, ru.ru_maxrss
            break
        if not timed_out and time.monotonic() >= deadline:
            timed_out = True; _kill(p)
        time.sleep(0.02)
    out = caps[p.stdout].text()
    if timed_out:
        out += "\n[timeout after %ds]" % timeout
    return {"rc": 124 if timed_out else p.returncode, "out": out, "err": caps[p.stderr].text() if split else "",
            "wall_s": round(time.monotonic() - t0, 2), "cpu_s": round(cpu, 2), "max_rss_mb": int(rss / 1024)}


def _killed(rc: int) -> bool:
    """Did a signal end the process (out of memory, crash) rather than the process itself?"""
    return rc < 0 or rc in (134, 135, 136, 137, 139, 143)


def _seal(src: str, dst: str, owner: int | None) -> str:
    """Copy one file a sandboxed stage produced into a directory the sandbox cannot write. Returns its SHA-256.

    The source name is the last component of a path whose other components the sandbox cannot change. The file
    must be a regular file, not a link of any kind, owned by the sandbox user, and not larger than LIMIT_OLEAN.
    """
    try:
        fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_NOCTTY", 0))
    except OSError as e:
        raise ValueError("the compiled module is missing or is a link (%s)" % (e.strerror or e))
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise ValueError("the compiled module is not a regular file")
        if st.st_nlink != 1:
            raise ValueError("the compiled module has more than one name (hard link)")
        if owner is not None and st.st_uid != owner:
            raise ValueError("the compiled module was not written by the sandboxed compiler")
        if st.st_size > LIMIT_OLEAN:
            raise ValueError("the compiled module is larger than %d bytes" % LIMIT_OLEAN)
        import hashlib
        h, left = hashlib.sha256(), st.st_size
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, "wb") as out:
            while left > 0:
                chunk = os.read(fd, min(1 << 20, left))
                if not chunk:
                    break
                h.update(chunk); out.write(chunk); left -= len(chunk)
        os.chmod(dst, 0o644)
        return h.hexdigest()
    finally:
        os.close(fd)


def _mod_path(module: str) -> str:
    parts = module.replace("«", "").replace("»", "").split(".")
    if not parts or any(not re.fullmatch(r"[A-Za-z0-9_'\-]+", x) for x in parts):
        raise ValueError("module name %r cannot be used as a file path" % module)
    return os.path.join(*parts) + ".lean"


def _first_error(out: str, job: str = "") -> str:
    """The first compiler error, in Lean's own `file:line:col: error` form. Lines a submission printed while it
    was elaborated do not have that form at their start unless it imitates it; either way this text is a hint."""
    if job:
        out = out.replace(job + "/src/", "").replace(job + "/", "")
    for line in out.splitlines():
        if re.match(r"^[^:\n]+:\d+:\d+: error", line):
            return line.strip()[:300]
    return (out.strip().splitlines() or ["no output"])[-1][:300]


def _kernel_error(out: str) -> str:
    lines = [x.strip() for x in out.splitlines() if x.strip()]
    for want in ("(kernel)", "uncaught exception", "leanchecker found"):
        for x in lines:
            if want in x:
                return x[:300]
    return (lines or ["no output"])[-1][:300]


_SELF = None


def _self_digest() -> str:
    """Digest of the verifier itself (code, audit program, sandbox script, policy), so an attestation names its checker."""
    global _SELF
    if _SELF is None:
        parts = []
        for p in [os.path.join(HERE, n) for n in ("verify.py", "lint.py", "attest.py", "hashing.py", "l2s.py")] + [AUDIT_SRC, SANDBOX_SH, lintmod.POLICY_PATH]:
            with open(p, "rb") as f:
                parts.append(hashing.sha256_bytes(f.read()))
        _SELF = hashing.digest_of(parts)
    return _SELF


def statement_lint(text: str, policy: dict) -> list:
    """Lint findings of a statement module that count. A statement may hold `sorry` (it is a placeholder for the
    proof that is being asked for); nothing else on the forbidden lists."""
    allowed = set(policy.get("statement_allow", ["sorry"]))
    return [f for f in lintmod.lint(text, policy)["findings"] if f["rule"] not in allowed]


def verify(env_dir: str, statement: str | None, proof: str, *, statement_module: str | None = None, target: str | None = None,
           theorem: str | None = None, modules: list | None = None, timeout: int = 1800, sandbox: bool = True,
           replay: bool = True, do_lint: bool = True, subject_extra: dict | None = None, keep: bool = False,
           statement_origin: str = "submitted", parallel: bool = True, target_module: str | None = None) -> dict:
    """Check `proof` against the registered statement. See _verify for the parameters; this wrapper only makes
    sure the job directory does not outlive a run that ends with an exception."""
    job_box = [None]
    try:
        return _verify(env_dir, statement, proof, job_box, statement_module=statement_module, target=target, theorem=theorem, modules=modules,
                       timeout=timeout, sandbox=sandbox, replay=replay, do_lint=do_lint, subject_extra=subject_extra, keep=keep,
                       statement_origin=statement_origin, parallel=parallel, target_module=target_module)
    except BaseException:
        if job_box[0] and not keep:
            shutil.rmtree(job_box[0], ignore_errors=True)
        raise


def _verify(env_dir, statement, proof, job_box, *, statement_module, target, theorem, modules, timeout, sandbox, replay, do_lint, subject_extra, keep,
            statement_origin, parallel, target_module) -> dict:
    """Check `proof` against the registered statement.

    `modules` is an ordered list of (module_name, source_path) for the statement side, in build order; when
    omitted it is [(statement_module or "QedStatement", statement)]. `target_module` (default: the last one)
    is the module that declares `target`, the fully qualified name of the registered statement (default
    "QED.Statement.main"). The audit accepts the statement only from that module.

    statement_origin  "registry" (the registry's own store), "imported" (an upstream checkout) or "submitted"
                      (sent with the proof). Every origin is compiled in the sandbox; the last two are linted.
    sandbox           True: every Lean process is isolated, and the run is a fault when that is not possible.
                      False: no isolation. Only for a disposable machine.
    replay            False skips stage 5 (`leanchecker`); the audit program then re-checks the module in the kernel
                      itself, and a pass is level A2 with `replay: audit`. No pass is issued without a kernel
                      re-check outside the process that elaborated the submission: a submission that runs its own
                      code while it is elaborated can register a declaration the kernel never saw.
    """
    if statement_origin not in ORIGINS:
        raise ValueError("statement_origin must be one of %s" % (ORIGINS,))
    env = Env(env_dir)
    policy = lintmod.load_policy()
    started = datetime.datetime.now(datetime.timezone.utc)
    proof_bytes = l2s.read_file(proof)             # a regular file only: an input that is a link is refused (ValueError)
    proof_sha = hashing.sha256_bytes(proof_bytes)
    modules = list(modules or [(statement_module or "QedStatement", statement)])
    target = target or "QED.Statement.main"
    target_module = target_module or modules[-1][0]
    if target_module not in [m for m, _ in modules]:
        raise ValueError("target_module %s is not one of the statement modules" % target_module)
    stmt_bytes = [l2s.read_file(sp) for _, sp in modules]
    stmt_shas = [hashing.sha256_bytes(b) for b in stmt_bytes]
    use_sandbox = bool(sandbox)
    stages, log = [], []
    sealed = {}
    result = {"result": "fail", "level": "A0", "reason": "", "polarity": "none", "axioms": [], "statement_match": False,
              "replay": "not run", "permitted_axioms": policy["permitted_axioms"], "policy": policy["id"], "policy_revision": policy.get("revision", 1)}

    def finish():
        ended = datetime.datetime.now(datetime.timezone.utc)
        logtxt = "\n".join(log)
        if job_box[0]:
            logtxt = logtxt.replace(job_box[0], "<job>")
        att = {
            "schema": "qed.attestation/v2",
            "subject": dict({"entry": hashing.proof_key(proof_sha), "proof_sha256": proof_sha,
                             "statement_sha256": stmt_shas[[m for m, _ in modules].index(target_module)], "statement_modules": [m for m, _ in modules],
                             "statement_closure_sha256": hashing.digest_of(stmt_shas), "statement_origin": statement_origin,
                             "target": target, "target_module": target_module}, **(subject_extra or {})),
            "claim": result,
            "environment": dict(env.describe(), verifier="qed-verify " + __version__, verifier_sha256=_self_digest()),
            "run": {"started_at": started.strftime("%Y-%m-%dT%H:%M:%SZ"), "wall_s": round((ended - started).total_seconds(), 2),
                    "stages": stages, "sandbox": SANDBOX_NAME if use_sandbox else "none", "sealed": sealed,
                    "limits": {"timeout_s": timeout, "file_bytes": LIMIT_FSIZE, "processes": LIMIT_NPROC, "address_space_bytes": LIMIT_AS},
                    "runner": os.environ.get("QED_RUNNER", "local")},
            "log_tail": logtxt[-1500:],
            "log_sha256": hashing.sha256_text(logtxt),
        }
        if job_box[0] and not keep:
            shutil.rmtree(job_box[0], ignore_errors=True)
        return attest.seal(att)

    def stop(kind, reason):
        result.update(result=kind, level="A0", reason=reason)
        return finish()

    # 1. lint ------------------------------------------------------------------------------------
    text = proof_bytes.decode("utf-8", "replace")
    L = lintmod.lint(text, policy)
    stages.append({"stage": "lint", "ok": L["ok"], "findings": L["findings"][:8]})
    if do_lint and not L["ok"]:
        return stop("fail", "lint: " + "; ".join("%s (%s, line %s)" % (f["rule"], f["why"], f["line"]) for f in L["findings"][:5]))
    if statement_origin != "registry":
        for (module, _), b in zip(modules, stmt_bytes):
            bad = statement_lint(b.decode("utf-8", "replace"), policy)
            if statement_origin == "submitted" and len(b) > policy["limits"]["statement_bytes"]:
                bad.append({"rule": "size", "why": "statement larger than %d bytes" % policy["limits"]["statement_bytes"], "line": 0})
            if bad:
                stages.append({"stage": "lint-statement", "module": module, "ok": False, "findings": bad[:8]})
                why = "statement module %s: lint: %s" % (module, "; ".join("%s (%s, line %s)" % (f["rule"], f["why"], f["line"]) for f in bad[:5]))
                return stop("fail" if statement_origin == "submitted" else "fault", why)
    try:
        if any(m == SUBMISSION or m.startswith(SUBMISSION + ".") for m, _ in modules):
            raise ValueError("a statement module may not be named %s" % SUBMISSION)
        shadow = [m for m, _ in modules if m.replace("«", "").replace("»", "").split(".")[0] in l2s.ENV_ROOTS]
        if shadow:
            raise ValueError("statement module %s has the name of a library module and would take its place" % shadow[0])
        rels = [_mod_path(m) for m, _ in modules]
    except ValueError as e:
        return stop("fault", str(e))
    if use_sandbox and not sandbox_available():
        return stop("fault", "the sandbox is not available here (it needs root, unshare, setpriv, prlimit and mount). "
                             "Nothing was run. On a disposable machine, --no-sandbox runs without isolation.")
    hidden = [d for d in env.read_only_dirs() for h in HIDDEN if (d + os.sep).startswith(os.path.realpath(h) + os.sep)]
    if use_sandbox and hidden:
        return stop("fault", "the toolchain or a library lives under a directory the sandbox replaces with an empty one (%s): move it" % hidden[0])

    # ---- job layout: only work directories are writable by the sandbox user ---------------------------------
    job = job_box[0] = tempfile.mkdtemp(prefix="qed-job-", dir=_job_root())
    os.chmod(job, 0o755)
    src, trusted, sealed_dir, auditdir = (os.path.join(job, d) for d in ("src", "trusted", "sealed", "audit"))
    for d in (src, trusted, sealed_dir, auditdir):
        os.mkdir(d, 0o755)
    lean = os.path.join(env.bin, "lean")
    ro = env.read_only_dirs()
    base_env = {"PATH": env.bin + ":/usr/sbin:/usr/bin:/sbin:/bin", "LANG": "C.UTF-8"}
    n_work = [0]

    def compile_module(module, rel, data, label, out_dir):
        """Compile one source in its own work directory and seal the result into out_dir. (ok, run record, problem)."""
        dst = os.path.join(src, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, "wb") as f:
            f.write(data)
        n_work[0] += 1
        work = os.path.join(job, "work%d" % n_work[0])
        os.mkdir(work, 0o700)
        if use_sandbox:
            os.chown(work, NOBODY, NOBODY)
        penv = dict(base_env, LEAN_PATH=":".join([trusted] + env.lean_path), HOME=work)
        r = _run([lean, "-R", src, "-o", os.path.join(work, "out.olean"), dst], work, penv, timeout,
                 sandbox=(job, work, ro) if use_sandbox else None)
        problem, sha = "", ""
        if r["rc"] == 0 and any(os.path.lexists(os.path.join(work, "out.olean" + ext)) for ext in (".server", ".private")):
            problem = "the file uses Lean's module system (a `module` header); this verifier checks plain files only"
        elif r["rc"] == 0:
            try:
                sha = _seal(os.path.join(work, "out.olean"), os.path.join(out_dir, rel[:-5] + ".olean"), NOBODY if use_sandbox else None)
            except ValueError as e:
                problem = str(e)
        ok = r["rc"] == 0 and not problem
        stages.append({"stage": label, "module": module, "ok": ok, "sandboxed": use_sandbox, "wall_s": r["wall_s"], "cpu_s": r["cpu_s"], "max_rss_mb": r["max_rss_mb"]})
        log.append("== %s %s (rc %s)\n%s" % (label, module, r["rc"], r["out"][-4000:]))
        if not keep:
            shutil.rmtree(work, ignore_errors=True)
        return ok, r, problem, sha

    def tree_digest(root):
        out = {}
        for base, _, files in os.walk(root):
            for fn in sorted(files):
                p = os.path.join(base, fn)
                with open(p, "rb") as f:
                    out[os.path.relpath(p, root)] = hashing.sha256_bytes(f.read())
        return out

    # 2. statement --------------------------------------------------------------------------------
    for (module, _), rel, data in zip(modules, rels, stmt_bytes):
        ok, r, problem, _ = compile_module(module, rel, data, "statement", trusted)
        if not ok:
            why = "timed out after %ds" % timeout if r["rc"] == 124 else problem or _first_error(r["out"], job)
            return stop("fault", "registered statement module %s does not compile in this environment: %s" % (module, why))
    trusted_before = tree_digest(trusted)
    sealed["statement_oleans_sha256"] = hashing.digest_of(trusted_before)

    # 3. compile ----------------------------------------------------------------------------------
    ok, r, problem, sha = compile_module(SUBMISSION, SUBMISSION + ".lean", proof_bytes, "compile", sealed_dir)
    if not ok:
        if r["rc"] == 124:
            return stop("fault", "time limit: the proof did not compile within %ds on this runner" % timeout)
        if _killed(r["rc"]):
            return stop("fault", "the compiler was killed (signal or memory limit, rc %s) before it finished" % r["rc"])
        if problem:
            return stop("fail", problem)
        return stop("fail", "the proof does not compile: " + _first_error(r["out"], job))
    sealed["submission_olean_sha256"] = sha
    if tree_digest(trusted) != trusted_before:
        return stop("fault", "a compiled statement module changed while the proof was compiled")

    # 4 + 5. audit and kernel replay: both only read sealed/ and trusted/, each in its own sandbox ------------
    with open(AUDIT_SRC, "rb") as f:
        audit_prog = f.read()
    with open(os.path.join(auditdir, "QedAudit.lean"), "wb") as f:
        f.write(audit_prog)
    os.chmod(auditdir, 0o755)
    nonce = secrets.token_hex(16)
    names = [theorem] if theorem else CANDIDATES
    penv = dict(base_env, LEAN_PATH=":".join([sealed_dir, trusted] + env.lean_path), HOME=auditdir)
    box = (job, None, ro) if use_sandbox else None
    checker = os.path.join(env.bin, "leanchecker")
    do_replay = bool(replay and os.path.exists(checker))
    runs = {}

    def run_audit():
        mode = "audit" if do_replay else "audit+kernel"       # no pass without a kernel re-check outside the compile
        runs["audit"] = _run([lean, "--run", os.path.join(auditdir, "QedAudit.lean"), nonce, mode, SUBMISSION, target_module, target] + names,
                             auditdir, penv, max(600, timeout), sandbox=box, split=True)

    def run_replay():
        runs["replay"] = _run([checker, SUBMISSION], auditdir, penv, timeout, sandbox=box)

    if do_replay and parallel and (os.cpu_count() or 1) > 1:
        th = threading.Thread(target=run_replay)
        th.start(); run_audit(); th.join()
    else:
        run_audit()

    r = runs["audit"]
    reports = re.findall(r"^QED_AUDIT %s (\{.*\})[ \t\r]*$" % nonce, r["out"], flags=re.M)
    audit = None
    if len(reports) == 1 and r["rc"] == 0:
        try:
            audit = json.loads(reports[0])
        except ValueError:
            audit = None
    stages.append({"stage": "audit", "ok": bool(audit and audit.get("ok")), "sandboxed": use_sandbox, "wall_s": r["wall_s"], "cpu_s": r["cpu_s"], "max_rss_mb": r["max_rss_mb"]})
    log.append("== audit (rc %s)\n%s\n%s" % (r["rc"], r["out"][-2000:].replace(nonce, "<token>"), r["err"][-2000:].replace(nonce, "<token>")))

    def replay_stage():
        rr = runs.get("replay")
        if rr is None and do_replay:
            run_replay(); rr = runs["replay"]
        if rr is not None:
            result["replay"] = "pass" if rr["rc"] == 0 else "timeout" if rr["rc"] == 124 else "killed" if _killed(rr["rc"]) else "fail"
            stages.append({"stage": "replay", "ok": rr["rc"] == 0, "checker": "leanchecker", "sandboxed": use_sandbox, "wall_s": rr["wall_s"], "cpu_s": rr["cpu_s"], "max_rss_mb": rr["max_rss_mb"]})
            log.append("== replay (rc %s)\n%s" % (rr["rc"], rr["out"][-2000:]))
        return rr

    if not isinstance(audit, dict):
        if "replay" in runs:
            replay_stage()
        return stop("fault", "the audit did not produce exactly one report (rc %s, %d report lines): %s"
                    % (r["rc"], len(reports), _first_error(r["err"] or r["out"], job).replace(nonce, "<token>")))
    if not audit.get("ok"):
        if "replay" in runs:
            replay_stage()
        why = str(audit.get("reason", "failed"))
        if why.startswith("kernel replay rejected"):
            result["replay"] = "fail"
            return stop("fail", " ".join(why.split())[:400])
        return stop("fault" if audit.get("fault") else "fail", "audit: " + why[:400])
    try:
        ax = [str(a) for a in audit["axioms"]]
        result.update(axioms=ax, statement_match=bool(audit["statement_match"]), polarity=str(audit["polarity"]), theorem=str(audit["theorem"]), kind=str(audit["kind"]))
    except (KeyError, TypeError):
        if "replay" in runs:
            replay_stage()
        return stop("fault", "the audit report is incomplete")
    own = [str(a) for a in audit.get("own_axioms", [])]
    extra = [a for a in ax if a not in policy["permitted_axioms"] or a in own]
    verdict = ""
    if not do_replay and audit.get("kernel") != "pass":
        return stop("fault", "the audit did not re-check the module in the kernel")
    if audit.get("target") != target or audit.get("target_module") != target_module or (theorem and result["theorem"] != theorem) or result["theorem"] not in names:
        verdict = "the audit reported on another theorem or statement than the one asked for"
    elif result["kind"] != "theorem":
        verdict = "the submitted constant %s is declared as %s; only a theorem is accepted" % (result["theorem"], result["kind"])
    elif not result["statement_match"] or result["polarity"] not in ("proof", "disproof"):
        verdict = "statement mismatch: %s does not state %s (nor its negation)" % (result["theorem"], target)
    elif extra:
        verdict = "axioms outside the permitted set: " + ", ".join(extra)
    if verdict:
        if "replay" in runs:
            replay_stage()
        return stop("fail", verdict)
    result.update(result="pass", level="A2", reason="")

    # 5. kernel replay ----------------------------------------------------------------------------
    rr = replay_stage()
    if rr is None:
        result["replay"] = "audit"          # leanchecker was not run; the audit program re-checked the module in the kernel
    elif rr["rc"] == 0:
        result["level"] = "A3"
    elif rr["rc"] == 124:
        return stop("fault", "time limit: the kernel replay did not finish within %ds, so the proof is not confirmed. Run it again with a longer limit." % timeout)
    elif _killed(rr["rc"]):
        return stop("fault", "the kernel replay was killed (signal or memory limit, rc %s), so the proof is not confirmed" % rr["rc"])
    else:
        return stop("fail", "kernel replay rejected the compiled proof: " + _kernel_error(rr["out"]))
    return finish()


# ---- Left to Solve adapter ------------------------------------------------------------------------

_L2S = {}


def _l2s_index(repo: str):
    """(module name -> source path, set of reduction ids) of a checkout, read once."""
    if repo not in _L2S:
        maps = l2s.module_maps(repo)
        red_dir = os.path.join(repo, "reductions")
        reds = {fn[:-5] for fn in os.listdir(red_dir) if fn.endswith(".lean") and l2s.RED_RE.match(fn[:-5])} if os.path.isdir(red_dir) else set()
        _L2S[repo] = (maps, reds)
    return _L2S[repo]


def _imports_of_file(path: str):
    return l2s.imports_in(lintmod.strip_comments(l2s.read_file(path).decode("utf-8", "replace")))


def l2s_plan(repo: str, pid: str) -> dict:
    """Resolve a Left to Solve problem id to (statement-side modules in build order, target name)."""
    maps, reds = _l2s_index(repo)
    proof = os.path.join(repo, "proofs", pid + ".lean")
    p = l2s.plan(pid, _imports_of_file(proof), lambda m: _imports_of_file(maps[m]), maps, reds)
    return {"proof": proof, "modules": [(m, maps[m]) for m in p["modules"]], "target": p["target"], "target_module": p["target_module"],
            "unsupported": p["unsupported"]}


def verify_l2s(env_dir: str, repo: str, pid: str, **kw) -> dict:
    plan = l2s_plan(repo, pid)
    extra = {"source": "lefttosolve", "source_id": pid}
    if plan["unsupported"] or not plan["modules"]:
        sha = hashing.sha256_bytes(l2s.read_file(plan["proof"]))
        return attest.seal({"schema": "qed.attestation/v2",
                            "subject": dict({"entry": hashing.proof_key(sha), "proof_sha256": sha, "target": plan["target"]}, **extra),
                            "claim": {"result": "skipped", "level": "A0", "reason": "needs modules outside this environment: " + ", ".join(plan["unsupported"][:4])},
                            "environment": dict(Env(env_dir).describe(), verifier="qed-verify " + __version__),
                            "run": {"wall_s": 0.0, "stages": []}})
    kw.setdefault("statement_origin", "imported")
    return verify(env_dir, None, plan["proof"], modules=plan["modules"], target=plan["target"], target_module=plan["target_module"], subject_extra=extra, **kw)
