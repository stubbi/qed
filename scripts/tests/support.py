"""Helpers for the pipeline tests: a scratch git repository and a fake GitHub."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
FAKES = Path(__file__).resolve().parent / "fakes"
REQUIRED_JOBS = ["rust", "pipeline", "wasm", "image (web)", "image (worker)", "image (verify)"]


class Scratch:
    """A temporary git repository, a fake GitHub state and the files a workflow step writes."""

    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)
        self.repo = self.dir / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "test")
        self.state = {}
        self.output = self.dir / "output"
        self.summary = self.dir / "summary"
        self.log = self.dir / "gh.log"

    def close(self):
        self._tmp.cleanup()

    def git(self, *args):
        return subprocess.run(
            ["git", *args], cwd=self.repo, check=True, capture_output=True, text=True
        ).stdout.strip()

    def commit(self, files, message="change"):
        for name, text in files.items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def run(self, script, *args, env=None):
        for path in (self.output, self.summary, self.log):
            path.write_text("")
        state = self.dir / "state.json"
        state.write_text(json.dumps(self.state))
        full_env = {
            "PATH": f"{FAKES}:{os.environ['PATH']}",
            "HOME": str(self.dir),
            "FAKE_GH_STATE": str(state),
            "FAKE_GH_LOG": str(self.log),
            "GITHUB_OUTPUT": str(self.output),
            "GITHUB_STEP_SUMMARY": str(self.summary),
            "GITHUB_REPOSITORY": "stubbi/qed",
            "GITHUB_RUN_ATTEMPT": "1",
            "GITHUB_RUN_ID": "900",
        }
        full_env.update(env or {})
        return subprocess.run(
            ["bash", str(SCRIPTS / script), *args],
            cwd=self.repo,
            env=full_env,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]


def workflow_run(id, name, head_sha, event, created_at, status="completed", conclusion="success"):
    return {
        "id": id,
        "name": name,
        "head_sha": head_sha,
        "event": event,
        "status": status,
        "conclusion": conclusion if status == "completed" else None,
        "created_at": created_at,
        "html_url": f"https://github.com/stubbi/qed/actions/runs/{id}",
    }


def jobs(overrides=None, conclusion="success"):
    """The jobs of a CI run: every required job with `conclusion`, except those in `overrides`."""
    overrides = overrides or {}
    return [{"name": name, "conclusion": overrides.get(name, conclusion)} for name in REQUIRED_JOBS]
