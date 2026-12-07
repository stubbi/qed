#!/usr/bin/env bash
# Build and run the site on 127.0.0.1:8791 against the development database.
# `scripts/dev.sh seed` first applies the migrations and replaces the data with the development
# fixtures. Without it the site waits for a migrated database: run `qed-worker migrate` first.
set -euo pipefail
cd "$(dirname "$0")/.."
export DATABASE_URL=${DATABASE_URL:-postgres://qed@localhost/qed_web?host=/tmp/qed-dev-db-$(id -u)&port=5434}
export QED_BASE_URL=${QED_BASE_URL:-http://127.0.0.1:8791}
export QED_HTTP=${QED_HTTP:-127.0.0.1:8791}
cargo build -p qed-web
if [ "${1:-}" = "seed" ]; then ./target/debug/qed-seed --reset ${QED_PAIRS:+--pairs "$QED_PAIRS"}; fi
exec ./target/debug/qed-web
