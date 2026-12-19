#!/usr/bin/env bash
# The local stack scripts/check-course.sh checks the course against: Postgres, a worker with the
# production verifier image and this branch's binaries, and qed-web on 127.0.0.1:8795
# (docs/learn.md, "Checking the course"). For a Mac with Colima; local use only.
#
# usage: scripts/course-stack.sh build|up|down
#   build  snapshot HEAD and build qed-worker and qed-verify for Linux amd64 into the Docker
#          volume qed-target-amd64 (about 7 minutes); `up` runs it when the volume has none
#   up     start Colima, Postgres, the worker and the site; prints the site's address
#   down   stop and remove all of it, and the stack's blobs; keeps the images, the volumes
#          qed-target-amd64 and qed-cargo-reg, and the loader directory
#
# QED_STACK_DIR (default ~/Library/Caches/qed-linux-check) holds the snapshot, the loader, the
# blobs and the site's log. It must be under the home folder, the only one Colima shares.
set -euo pipefail
cd "$(dirname "$0")/.."

VERIFY_IMAGE=ghcr.io/stubbi/qed-verify@sha256:523c559c9188ae7142cef0c453195c2e2d68aa87b7c7f5d8c38a80031c7507a0
RUST_IMAGE=public.ecr.aws/docker/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578
PG_IMAGE=public.ecr.aws/docker/library/postgres:16-alpine
STATE=${QED_STACK_DIR:-$HOME/Library/Caches/qed-linux-check}
NET=qed-course-check
PG=qed-course-pg
WORKER=qed-course-worker
SITE=127.0.0.1:8795
DB_IN_VM=postgres://qed:qed@$PG:5432/qed
DB_ON_MAC=postgres://qed:qed@127.0.0.1:55432/qed

say() { printf '%s\n' "$*" >&2; }

colima_up() {
  # vz with Rosetta runs the amd64 verifier image at near native speed on Apple silicon.
  colima status >/dev/null 2>&1 \
    || colima start --arch aarch64 --vm-type vz --vz-rosetta --cpu 6 --memory 12 --disk 100
}

has_binaries() {
  docker run --rm -v qed-target-amd64:/target:ro --entrypoint sh "$VERIFY_IMAGE" \
    -c 'test -x /target/debug/qed-worker && test -x /target/debug/qed-verify' >/dev/null 2>&1
}

build() {
  colima_up
  rm -rf "$STATE/src" && mkdir -p "$STATE/src"
  git archive HEAD | tar -x -C "$STATE/src"
  docker run --rm --platform linux/amd64 -v "$STATE/src":/src -v qed-cargo-reg:/usr/local/cargo/registry \
    -v qed-target-amd64:/target -e CARGO_TARGET_DIR=/target -e CARGO_INCREMENTAL=0 \
    -e CARGO_PROFILE_DEV_DEBUG=0 -e SQLX_OFFLINE=true -w /src "$RUST_IMAGE" sh -c \
    'apt-get update -qq && apt-get install -y -qq --no-install-recommends pkg-config libssl-dev >/dev/null &&
     cargo build -p qed-worker -p qed-verify --bins'
}

# Debian 13's loader and the three libraries the binaries link, from the image they were built
# in, beside the two wrappers of scripts/course-stack.
loader() {
  mkdir -p "$STATE/qedlibc"
  docker run --rm --platform linux/amd64 -v "$STATE/qedlibc":/out --entrypoint sh "$RUST_IMAGE" -c \
    'cp -L /lib64/ld-linux-x86-64.so.2 /lib/x86_64-linux-gnu/libc.so.6 /lib/x86_64-linux-gnu/libm.so.6 \
       /lib/x86_64-linux-gnu/libgcc_s.so.1 /out/'
  cp scripts/course-stack/qed-worker scripts/course-stack/qed-verify "$STATE/qedlibc/"
}

worker() { # docker run arguments for a container with the branch's worker
  docker run --platform linux/amd64 --network "$NET" --user 0 \
    -v qed-target-amd64:/target:ro -v "$STATE/qedlibc":/qedlibc:ro \
    -v "$STATE/course-blobs":/var/lib/qed/blobs -e DATABASE_URL="$DB_IN_VM" \
    --entrypoint /qedlibc/qed-worker "$@"
}

up() {
  colima_up
  has_binaries || build
  loader
  mkdir -p "$STATE/course-blobs"
  CARGO_INCREMENTAL=0 cargo build -p qed-web
  docker network inspect "$NET" >/dev/null 2>&1 || docker network create "$NET" >/dev/null
  docker rm -f "$PG" "$WORKER" >/dev/null 2>&1 || true
  docker run -d --name "$PG" --network "$NET" -p 127.0.0.1:55432:5432 -v qed-course-pg:/var/lib/postgresql/data \
    -e POSTGRES_USER=qed -e POSTGRES_PASSWORD=qed -e POSTGRES_DB=qed "$PG_IMAGE" >/dev/null
  for _ in $(seq 60); do docker exec "$PG" pg_isready -U qed -d qed >/dev/null 2>&1 && break; sleep 1; done
  worker --rm "$VERIFY_IMAGE" migrate
  # Bubblewrap does not run in an emulated amd64 container, so steps run unsandboxed: the
  # course's own files only, never on a server. Environments register themselves at start.
  worker -d --name "$WORKER" -e QED_EXECUTOR=local -e QED_SANDBOX=none \
    -e QED_ENVIRONMENTS=/opt/qed/environments -e QED_VERIFY_BIN=/qedlibc/qed-verify \
    -e QED_CLASSES=S=3,M=1,L=0 -e QED_WORKER_ID=course-check "$VERIFY_IMAGE" serve >/dev/null
  # QED_TRUST_PROXY=1 only here: the site then believes X-Forwarded-For, which anyone can send
  # when no proxy sets it. check-course.sh uses it to get past 60 checks an hour per address.
  DATABASE_URL=$DB_ON_MAC QED_HTTP=$SITE QED_BASE_URL=http://$SITE QED_TRUST_PROXY=1 \
    QED_BLOB_DIR="$STATE/course-blobs" nohup target/debug/qed-web >"$STATE/qed-web.log" 2>&1 &
  echo $! >"$STATE/qed-web.pid"
  for _ in $(seq 60); do
    curl -fsS -o /dev/null "http://$SITE/learn/lean-4-from-scratch" 2>/dev/null && { echo "http://$SITE"; return; }
    sleep 1
  done
  say "qed-web did not answer; see $STATE/qed-web.log"
  exit 1
}

down() {
  if [ -f "$STATE/qed-web.pid" ]; then kill "$(cat "$STATE/qed-web.pid")" 2>/dev/null || true; rm -f "$STATE/qed-web.pid"; fi
  docker rm -f "$WORKER" "$PG" >/dev/null 2>&1 || true
  docker volume rm qed-course-pg >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$STATE/course-blobs" "$STATE/qed-web.log"
}

case "${1:-}" in
  build) build ;;
  up) up ;;
  down) down ;;
  *) say "usage: scripts/course-stack.sh build|up|down"; exit 2 ;;
esac
