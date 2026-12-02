#!/usr/bin/env bash
# Start a throwaway Postgres 16 for development with a database qed_web.
# Data lives in .dev-db/ (git-ignored). Run again to restart it.
# It listens on its Unix socket in .dev-db/ only, never on TCP: a local run's fetch steps run the
# project's lakefile, and must find nothing to connect to (docs/verification.md, "Local runs").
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
OPTS="-p $PORT -k $DATA -c listen_addresses=''"
$RUN "$BIN/pg_ctl" -D "$DATA" -o "$OPTS" -l "$DATA/server.log" status >/dev/null 2>&1 \
  || $RUN "$BIN/pg_ctl" -D "$DATA" -o "$OPTS" -l "$DATA/server.log" -w start >/dev/null
psql -h "$DATA" -p "$PORT" -U qed -d postgres -tAc "select 1 from pg_database where datname = 'qed_web'" | grep -q 1 \
  || psql -h "$DATA" -p "$PORT" -U qed -d postgres -c "create database qed_web" >/dev/null
echo "DATABASE_URL=postgres://qed@localhost/qed_web?host=$DATA&port=$PORT"
