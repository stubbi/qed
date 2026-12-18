#!/usr/bin/env python3
"""Write the course file of Lean 4 from Scratch from the videos' sources and the overlay.

The videos are the spec. From each episode folder (`episode.json`, `timeline.json`) this takes
what the video shows: the episode's title, its chapters and length, the moments tasks point to,
and the Lean of the assignment (`exercise.statement`), of its answer (`exercise.solution`) and
the video's hint (`exercise_hint`). Everything written by hand (outcomes, task titles, hint
ladders, questions, quizzes, requirements) lives in the overlay, so that a changed video is
imported again, not typed again.

usage: scripts/course-from-videos.py [--episodes DIR] [--overlay FILE] [--out FILE] [--check]

--check writes nothing and exits 1 when the course file differs from what the sources give.
The output depends only on the inputs: running it twice gives the same bytes.
"""

import argparse
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EPISODES = Path(os.environ.get("QED_COURSE_EPISODES", "~/repos/lean-course/course/episodes"))
OVERLAY = ROOT / "web/courses/lean-4-from-scratch.overlay.json"
OUT = ROOT / "web/courses/lean-4-from-scratch.json"

# Words that start a declaration or command at the margin: a new block of Lean.
STARTS = (
    "theorem ", "lemma ", "example", "def ", "structure ", "inductive ", "axiom ", "abbrev ",
    "instance ", "class ", "#eval", "#check", "#print", "import ", "open ", "namespace ",
    "section", "end", "noncomputable ", "private ", "@[",
)
# Keywords whose next word is the block's name.
NAMED = ("theorem", "lemma", "def", "structure", "inductive", "axiom", "abbrev", "class")

# The order course.rs reads a task's fields in, for a file that diffs well.
TASK_FIELDS = (
    "stars", "title", "kind", "at", "preamble", "given", "starter", "after", "expect",
    "require", "needs", "questions", "registry", "pull_request", "prompt", "hints", "solution",
)


class SourceError(Exception):
    pass


def mmss(seconds):
    """The moment `seconds` into a video as `m:ss`, as the YouTube description writes it."""
    return f"{int(seconds // 60)}:{int(seconds % 60):02d}"


def chapters(timeline):
    """The video's chapters, by the rule its YouTube description uses (package.py): the first
    at 0:00, each at least 10 seconds after the one before, none in the last 10 seconds, and
    none at all when fewer than three are left."""
    out = []
    for s in timeline["segments"]:
        if not s.get("chapter"):
            continue
        start = 0.0 if not out else s["start"]
        if out and start - out[-1][0] < 10:
            continue
        out.append([start, s["chapter"]])
    if len(out) > 1 and timeline["total"] - out[-1][0] < 10:
        out.pop()
    if len(out) < 3:
        return []
    return [[mmss(t), name] for t, name in out]


def block_name(line, examples):
    """The name a block goes by: a declaration's own name, or `example k` for the k-th example."""
    if line.startswith("example"):
        return f"example {examples}"
    words = line.split()
    for i, w in enumerate(words[:-1]):
        if w in NAMED:
            return words[i + 1].split("(")[0].split(":")[0].split("{")[0].split("[")[0]
    return words[0] if words else ""


def blocks(text):
    """`text` cut into declarations: each with the comment lines just above it (`lead`) and its
    own lines, continuation lines such as `termination_by` included. Comments after the last
    declaration make a block of their own, named `comment`."""
    out, lead, examples = [], [], 0
    current = None
    for line in text.split("\n"):
        if line.startswith(STARTS):
            if line.startswith("example"):
                examples += 1
            current = {"name": block_name(line, examples), "lead": lead, "lines": [line]}
            out.append(current)
            lead = []
        elif line.startswith("--"):
            # A comment at the margin introduces what follows it.
            lead.append(line)
            current = None
        elif current is not None and (line.strip() == "" or line[:1] in " \t" or line[:1].isalpha()):
            current["lines"].append(line)
        elif line.strip() == "":
            if lead:
                lead.append(line)
        else:
            raise SourceError(f"cannot place the line {line!r}")
    for b in out:
        while b["lines"] and not b["lines"][-1].strip():
            b["lines"].pop()
        while b["lead"] and not b["lead"][-1].strip():
            b["lead"].pop()
    while lead and not lead[-1].strip():
        lead.pop()
    if lead:
        out.append({"name": "comment", "lead": lead, "lines": []})
    return out


def split_header(lines):
    """The lines of a declaration up to its `:= by`, and the lines after. A proof on the same
    line, as in `:= by omega`, becomes a body of its own, indented."""
    for i, line in enumerate(lines):
        if line.rstrip().endswith(":= by"):
            return lines[: i + 1], lines[i + 1:]
        if ":= by " in line:
            head, tail = line.split(":= by ", 1)
            return lines[:i] + [head + ":= by"], ["  " + tail.strip()] + lines[i + 1:]
    return lines, []


def pick(ep, spec):
    """Lean text from the episode's sources, as an overlay field describes it.

    A string is taken as it is. An object names the source (`of`: `statement` or `solution`),
    the blocks to take (`blocks`, `*` for all of them), the part of each (`all`, `header` up to
    `:= by`, or `body` after it, `  sorry` when there is none), and whether the comment lines
    above each block come too (`lead`). A list joins its parts with a blank line.
    """
    if isinstance(spec, str):
        return spec
    if isinstance(spec, list):
        return "\n\n".join(pick(ep, s) for s in spec)
    src = spec.get("of", "statement")
    text = ep["exercise"].get(src)
    if text is None:
        raise SourceError(f"episode {ep['code']} has no exercise.{src}")
    if spec.get("text"):
        return text.strip("\n")
    found = blocks(text)
    names = spec["blocks"]
    if names == "*":
        chosen = [b for b in found if b["lines"]]
    else:
        chosen = []
        for n in names:
            b = next((b for b in found if b["name"] == n), None)
            if b is None:
                raise SourceError(f"episode {ep['code']}: exercise.{src} has no block {n}")
            chosen.append(b)
    part = spec.get("part", "all")
    lead = spec.get("lead", part != "body")
    parts = []
    for b in chosen:
        header, body = split_header(b["lines"])
        lines = {"all": b["lines"], "header": header, "body": body}[part]
        if part == "body" and not lines:
            lines = ["  sorry"]
        parts.append("\n".join((b["lead"] if lead else []) + lines))
    return spec.get("sep", "\n\n").join(parts)


def proof(name, given_of="statement", before=()):
    """The fields of a proof task on the block `name`: its statement up to `:= by` as `given`,
    its body in the statement as `starter`, its body in the solution as `solution`."""
    return {
        "given": [{"of": "solution", "blocks": [b]} for b in before]
        + [{"of": given_of, "blocks": [name], "part": "header"}],
        "starter": {"of": given_of, "blocks": [name], "part": "body"} if given_of == "statement"
        else "  sorry",
        "solution": {"of": "solution", "blocks": [name], "part": "body", "lead": False},
    }


def declared_names(ep):
    """The names the episode's Lean declares at a line start, such as `halve` of `def halve`."""
    names = set()
    for text in (ep.get("exercise") or {}).values():
        for line in str(text).split("\n"):
            words = line.split()
            if len(words) > 1 and words[0] in ("def", "theorem", "lemma", "abbrev", "inductive", "structure"):
                names.add(words[1].split("(")[0].split(":")[0])
    return names


def sentence(hint, names=()):
    """The video's hint as a sentence: a capital first letter and a full stop. A hint that starts
    with a name of the episode's Lean keeps the name as Lean spells it."""
    hint = hint.strip()
    first = hint.split(maxsplit=1)[0].rstrip(",;:.") if hint else ""
    if first not in names:
        hint = hint[:1].upper() + hint[1:]
    return hint if hint.endswith((".", "?")) else hint + "."


def task(ep, timeline, t):
    t = dict(t)
    source = t.pop("from", None)
    if source is not None:
        if "proof" in source:
            fields = proof(source["proof"], source.get("given_of", "statement"),
                           source.get("before", ()))
        elif source.get("file"):
            fields = {
                "starter": {"of": "statement", "text": True},
                "solution": {"of": "solution", "text": True},
            }
        else:
            raise SourceError(f"episode {ep['code']}: unknown source {source}")
        for k, v in fields.items():
            t.setdefault(k, v)
    for k in ("given", "starter", "after", "solution", "preamble"):
        if k in t:
            t[k] = pick(ep, t[k])
    contains = t.get("require", {}).get("contains")
    if isinstance(contains, dict):
        # The lines of the video's file that start so, such as each `example` of a list of goals.
        text = ep["exercise"][contains.get("of", "statement")]
        lines = [l for l in text.split("\n") if l.startswith(contains["starting"])]
        if not lines:
            raise SourceError(f"episode {ep['code']}: no line starts with {contains['starting']}")
        t["require"] = dict(t["require"], contains=lines)
    if "at" in t:
        at = t["at"]
        seg = next((s for s in timeline["segments"] if s["id"] == at), None)
        if seg is None:
            raise SourceError(f"episode {ep['code']} has no segment {at}")
        t["at"] = mmss(seg["start"])
    hint = ep.get("exercise_hint") or ""
    hints = []
    for h in t.get("hints", []):
        if h == "@video":
            if not hint:
                raise SourceError(f"episode {ep['code']} has no exercise_hint")
            h = sentence(hint, declared_names(ep))
        hints.append(h)
    t["hints"] = hints
    unknown = set(t) - set(TASK_FIELDS)
    if unknown:
        raise SourceError(f"episode {ep['code']}: unknown task fields {sorted(unknown)}")
    return {k: t[k] for k in TASK_FIELDS if k in t}


def episode_folder(root, code):
    found = [p for p in root.iterdir() if p.is_dir() and p.name.split("-", 1)[0] == code]
    if len(found) != 1:
        raise SourceError(f"{len(found)} folders for episode {code} in {root}")
    return found[0]


def build(episodes_dir, overlay):
    course = dict(overlay["course"])
    course["modules"] = overlay["modules"]
    course["episodes"] = []
    for o in overlay["episodes"]:
        folder = episode_folder(episodes_dir, o["code"])
        ep = json.loads((folder / "episode.json").read_text(encoding="utf-8"))
        timeline = json.loads((folder / "timeline.json").read_text(encoding="utf-8"))
        if ep["code"] != o["code"]:
            raise SourceError(f"{folder} holds episode {ep['code']}, not {o['code']}")
        tasks = [task(ep, timeline, t) for t in o.get("tasks", [])]
        course["episodes"].append({
            "code": o["code"],
            "module": o["module"],
            "title": ep["title"],
            "outcome": o["outcome"],
            "assignment": o["assignment"],
            "stars": max((t["stars"] for t in tasks), default=1),
            "minutes": max(1, int(timeline["total"] / 60 + 0.5)),
            "youtube": o.get("youtube"),
            "published": o.get("published"),
            "chapters": chapters(timeline),
            "tasks": tasks,
        })
    return course


def render(course):
    return json.dumps(course, ensure_ascii=False, indent=1) + "\n"


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--episodes", type=Path, default=EPISODES)
    p.add_argument("--overlay", type=Path, default=OVERLAY)
    p.add_argument("--out", type=Path, default=OUT)
    p.add_argument("--check", action="store_true")
    a = p.parse_args(argv)
    try:
        overlay = json.loads(a.overlay.read_text(encoding="utf-8"))
        text = render(build(a.episodes.expanduser(), overlay))
    except (SourceError, OSError, KeyError, json.JSONDecodeError) as e:
        print(f"course-from-videos: {e}", file=sys.stderr)
        return 2
    if a.check:
        same = a.out.exists() and a.out.read_text(encoding="utf-8") == text
        if not same:
            print(f"course-from-videos: {a.out} differs from the videos and the overlay",
                  file=sys.stderr)
        return 0 if same else 1
    a.out.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
