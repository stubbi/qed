"""Record HTTP responses once, for the ingest adapters' tests and dry runs.

Usage: python3 -I record_responses.py <directory> < urls.txt

Each URL read from standard input is fetched once. A 200 body is written to a file named by the
SHA-256 of the URL; a 404 or 410 is recorded as such. <directory>/index.json maps every URL to its
status, file, size, SHA-256 and the time it was fetched, so each file names its source. The
adapters read the directory with `qed-worker ingest-… --recorded <directory>`
(`ingest::fetch::RecordedFetch`).

What is fetched is untrusted data: it is written as bytes and never run, which is why this script
runs with `-I` and lives outside the directory it writes.
"""

import datetime
import hashlib
import json
import pathlib
import sys
import time
import urllib.error
import urllib.request


def main() -> None:
    out = pathlib.Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    index_path = out / "index.json"
    index = json.loads(index_path.read_text()) if index_path.exists() else {}
    responses = index.setdefault("responses", {})
    for url in (line.strip() for line in sys.stdin):
        if not url or url in responses:
            continue
        if not url.startswith("https://"):
            raise SystemExit(f"not https: {url}")
        request = urllib.request.Request(url, headers={"User-Agent": "qed-ingest-fixtures"})
        try:
            with urllib.request.urlopen(request, timeout=30) as r:
                body, status = r.read(), r.status
        except urllib.error.HTTPError as e:
            body, status = b"", e.code
        entry = {
            "status": status,
            "fetched_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        }
        if status == 200:
            name = hashlib.sha256(url.encode()).hexdigest()[:20] + ".body"
            (out / name).write_bytes(body)
            entry.update(file=name, bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
        elif status not in (404, 410):
            raise SystemExit(f"{url} answered {status}; not recorded")
        responses[url] = entry
        time.sleep(0.3)
    index_path.write_text(json.dumps(index, indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
