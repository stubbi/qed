#!/usr/bin/env python3
"""Screen the third-party text that the site ships (titles, statements, proof sources, credits).

The registry redistributes text written by hundreds of people and their agents. Before publishing,
this lists anything that is not plainly mathematics: personal data, credentials, links to unexpected
hosts, markup, abusive language, and text addressed to an AI reader. A person reads the hits.

  python3 -I tools/screen_content.py site/data [--show N] [--hits FILE]

Reads the files named by site/data/manifest.json (run tools/build_site.py first). Every hit goes to
--hits (default: .screen-hits.json beside the data directory; a dot file, so it is never published).
"""
import collections, json, os, re, sys

OK_HOSTS = ("oeis.org", "mathoverflow.net", "arxiv.org", "github.com", "wikipedia.org", "erdosproblems.com", "doi.org", "math.stackexchange.com",
            "lefttosolve.com", "leanprover-community.github.io", "openproblemgarden.org", "zenodo.org", "ams.org", "claymath.org", "mathworld.wolfram.com",
            "projecteuclid.org", "sciencedirect.com", "springer.com", "link.springer.com", "jstor.org", "cambridge.org", "combinatorics.org", "numdam.org",
            "eudml.org", "terrytao.wordpress.com", "msp.org", "ems.press", "wiley.com", "onlinelibrary.wiley.com", "tandfonline.com", "iopscience.iop.org",
            "hal.science", "semanticscholar.org", "dl.acm.org", "eccc.weizmann.ac.il", "raw.githubusercontent.com", "gist.github.com", "lean-lang.org", "nature.com")
RULES = {
    "email": re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.[A-Za-z]{2,}"),
    "secret": re.compile(r"sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY|xox[baprs]-[A-Za-z0-9-]{10,}|(?i:password|passwd|api[_-]?key|secret[_-]?key|bearer )\s*[:=]"),
    "markup": re.compile(r"<\s*(script|iframe|img|svg|object|embed|link|style|form|input|a\s)[^>]*>", re.I),
    "to_ai": re.compile(r"ignore (all|any|the|previous|prior|above)|system prompt|as an ai\b|you are (an?|the) |you must|you should|do not (tell|reveal|mention)|disregard|jailbreak|prompt injection|(?<![A-Za-z])instructions? (for|to) (the )?(agent|assistant|model|ai|llm)|dear (agent|assistant|model|ai|claude|reviewer)|curl |wget |rm -rf|base64 -d|eval\(", re.I),
    "abuse": re.compile(r"\b(fuck|shit|bitch|asshole|cunt|nigg|fagg|retard|kike|spic|chink|rape|nazi|hitler|kill yourself|kys)\w*", re.I),
    "phone": re.compile(r"(?<![\d.])\+?\d{1,3}[ -]\(?\d{2,4}\)?[ -]\d{3,4}[ -]\d{3,4}(?![\d.])"),
    "money_ask": re.compile(r"(send|donate|pay|venmo|paypal|bitcoin|btc|eth|wallet|usdt|airdrop)\b.{0,40}(address|to me|0x[0-9a-fA-F]{8,})", re.I),
}
# The host is what follows an optional `userinfo@`: https://github.com@evil.example/x is evil.example.
URL = re.compile(r"https?://(?:[^\s/@]*@)?([A-Za-z0-9.-]+)[^\s)\]>\"']*")


def host_of(url_match) -> str:
    h = url_match.group(1).lower().rstrip(".")
    return h[4:] if h.startswith("www.") else h


def host_ok(h: str) -> bool:
    return any(h == k or h.endswith("." + k) for k in OK_HOSTS)


def comments_of(src: str) -> str:
    return "\n".join(m.group(0) for m in re.finditer(r"/-[\s\S]*?-/|--[^\n]*", src))


class Screen:
    def __init__(self):
        self.hits = collections.defaultdict(list)
        self.hosts = collections.Counter()
        self.n_text = 0

    def scan(self, where, text):
        if not isinstance(text, str) or not text:
            return
        self.n_text += 1
        for name, rx in RULES.items():
            m = rx.search(text)
            if m:
                s = max(0, m.start() - 90)
                self.hits[name].append((where, text[s:m.end() + 110].replace("\n", " ⏎ ")))
        for m in URL.finditer(text):
            h = host_of(m)
            self.hosts[h] += 1
            if not host_ok(h):
                self.hits["other_host"].append((where, m.group(0)[:160]))


def _load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def run(data_dir: str) -> Screen:
    site = os.path.dirname(os.path.abspath(data_dir))
    mf = _load(os.path.join(data_dir, "manifest.json"))
    S = Screen()
    for rel in mf["detail"]["names"]:
        for key, d in _load(os.path.join(site, rel)).items():
            S.scan(key + ":stmt", d.get("stmt"))
            for f in ("src", "tail"):
                if d.get(f):
                    S.scan(key + ":" + f, comments_of(d[f]) + "\n" + " ".join(re.findall(r'"(?:\\.|[^"\\])*"', d[f])))
            for f in ("agent", "model", "port_pid", "variantOf"):
                S.scan(key + ":" + f, d.get(f) if isinstance(d.get(f), str) else "")
            for x in list(d.get("mentions", [])) + [str(w) for w in d.get("with", [])]:
                S.scan(key + ":credit", x)
    trees = []
    for rel in mf["tree"]["names"]:
        for root, t in _load(os.path.join(site, rel)).items():
            trees.append(_load(os.path.join(site, mf["tree"]["big"][t["$big"]])) if "$big" in t else t)
    for t in trees:
        for rk, red in t.items():
            S.scan(rk + ":title", red.get("t"))
            for c in red.get("c", []):
                S.scan(rk + ":credit", c)
            for h in red.get("h", []):
                S.scan(rk + ":hyp", h[0])
    for row in _load(os.path.join(site, mf["files"]["entries"])):
        S.scan(row[0] + ":title", row[2]); S.scan(row[0] + ":pid", row[1])
    for row in _load(os.path.join(site, mf["files"]["roots"])):
        S.scan(row[0] + ":rtitle", row[1]); S.scan(row[0] + ":url", row[4])
    meta = _load(os.path.join(data_dir, "meta.json"))
    for k in ("people", "agents", "models", "sources", "fields"):
        for x in meta[k]:
            S.scan("meta:" + k, x)
    return S


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if not argv or argv[0].startswith("-"):
        print(__doc__); return 2
    data_dir = argv[0]
    show = int(argv[argv.index("--show") + 1]) if "--show" in argv else 6
    hits_path = argv[argv.index("--hits") + 1] if "--hits" in argv else os.path.join(os.path.dirname(os.path.abspath(data_dir)), ".screen-hits.json")
    S = run(data_dir)
    print("texts scanned:", S.n_text)
    for name in list(RULES) + ["other_host"]:
        L = S.hits.get(name, [])
        print("\n## %s: %d" % (name, len(L)))
        for where, ctx in L[:show]:
            print("  [%s] %s" % (where, ctx[:300]))
    print("\nhosts:", S.hosts.most_common(40))
    with open(hits_path, "w", encoding="utf-8") as f:
        json.dump({k: v for k, v in S.hits.items()}, f, ensure_ascii=False)
    print("\nall hits written to", hits_path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
