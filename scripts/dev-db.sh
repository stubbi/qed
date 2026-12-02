#!/usr/bin/env bash
# Start a throwaway Postgres 16 for development on 127.0.0.1:5434 with a database qed_web.
# Data lives in .dev-db/ (git-ignored). Run again to restart it.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${PG_BIN:-/usr/lib/postgresql/16/bin}
DATA=$PWD/.dev-db
PORT=${PG_PORT:-5434}
RUN=""
if [ "$(id -u)" = "0" ]; then RUN="runuser -u postgres --"; mkdir -p "$DATA"; chown postgres "$DATA"; fi
if [ ! -f "$DATA/PG_VERSION" ]; then
  $RUN "$BIN/initdb" -D "$DATA" -U qed --auth=trust -E UTF8 --locale=C.UTF-8 >/dev/null
fi
$RUN "$BIN/pg_ctl" -D "$DATA" -o "-p $PORT -k /tmp -c listen_addresses=127.0.0.1" -l "$DATA/server.log" status >/dev/null 2>&1 \
  || $RUN "$BIN/pg_ctl" -D "$DATA" -o "-p $PORT -k /tmp -c listen_addresses=127.0.0.1" -l "$DATA/server.log" -w start >/dev/null
psql -h 127.0.0.1 -p "$PORT" -U qed -d postgres -tAc "select 1 from pg_database where datname = 'qed_web'" | grep -q 1 \
  || psql -h 127.0.0.1 -p "$PORT" -U qed -d postgres -c "create database qed_web" >/dev/null
echo "DATABASE_URL=postgres://qed@127.0.0.1:$PORT/qed_web"
