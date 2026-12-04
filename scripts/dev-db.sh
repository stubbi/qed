#!/usr/bin/env bash
# Start a throwaway Postgres 16 for development with a database qed_web.
# Data lives in .dev-db/ (git-ignored). Run again to restart it.
# It listens on a Unix socket only, never on TCP, and the socket is under /tmp: a local run's steps
# run the project's code, and every step sees an empty /tmp of its own (docs/verification.md,
# "Local runs"). A read-only bind does not stop connect() on a socket, so the socket may not live
# in the checkout, which can be anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${PG_BIN:-/usr/lib/postgresql/16/bin}
DATA=$PWD/.dev-db
SOCK=${PG_SOCKET_DIR:-/tmp/qed-dev-db-$(id -u)}
PORT=${PG_PORT:-5434}
RUN=""
mkdir -p "$SOCK"
chmod 700 "$SOCK"
if [ "$(id -u)" = "0" ]; then RUN="runuser -u postgres --"; mkdir -p "$DATA"; chown postgres "$DATA" "$SOCK"; fi
if [ ! -f "$DATA/PG_VERSION" ]; then
  $RUN "$BIN/initdb" -D "$DATA" -U qed --auth=trust -E UTF8 --locale=C.UTF-8 >/dev/null
fi
OPTS="-p $PORT -k $SOCK -c listen_addresses=''"
$RUN "$BIN/pg_ctl" -D "$DATA" -o "$OPTS" -l "$DATA/server.log" status >/dev/null 2>&1 \
  || $RUN "$BIN/pg_ctl" -D "$DATA" -o "$OPTS" -l "$DATA/server.log" -w start >/dev/null
psql -h "$SOCK" -p "$PORT" -U qed -d postgres -tAc "select 1 from pg_database where datname = 'qed_web'" | grep -q 1 \
  || psql -h "$SOCK" -p "$PORT" -U qed -d postgres -c "create database qed_web" >/dev/null
echo "DATABASE_URL=postgres://qed@localhost/qed_web?host=$SOCK&port=$PORT"
