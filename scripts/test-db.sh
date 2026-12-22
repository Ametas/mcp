#!/usr/bin/env bash
# Runs the tests that need PostgreSQL (`#[ignore]`) against a throwaway server.
# Uses DATABASE_URL when it is set. Without PostgreSQL installed it says so and
# succeeds, so it can stay in a verify command. PostgreSQL refuses to run as root.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ -z ${DATABASE_URL:-} ]]; then
    bin=$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1 || true)
    if [[ -z $bin ]]; then
        echo "test-db: PostgreSQL is not installed, database tests SKIPPED"
        exit 0
    fi
    dir=$(mktemp -d "${TMPDIR:-/tmp}/test-db.XXXXXX")
    trap '"$bin/pg_ctl" -D "$dir/data" -m immediate stop >/dev/null 2>&1 || true; find "$dir" -delete' EXIT
    "$bin/initdb" -D "$dir/data" -U cluster -A trust -E UTF8 --locale=C >/dev/null
    port=$((20000 + RANDOM % 20000))
    "$bin/pg_ctl" -D "$dir/data" -l "$dir/log" -w \
        -o "-p $port -k $dir -c listen_addresses=127.0.0.1 -c fsync=off" start >/dev/null ||
        { cat "$dir/log"; exit 1; }
    export DATABASE_URL="postgres://cluster@127.0.0.1:$port/postgres"
fi
cargo test -q -p cluster-master -- --ignored
