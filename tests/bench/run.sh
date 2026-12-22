#!/bin/bash
# Run only native binaries with isolated configuration, logs and PIDs.
set -euo pipefail
cd "$(dirname "$0")/../.."
nginx="${NGINX_BIN:-nginx}"
work="$(mktemp -d)"
cleanup() {
    if [[ -n "${edge_pid:-}" ]]; then
        kill -INT "$edge_pid" 2>/dev/null || true
        wait "$edge_pid" || true
    fi
    if [[ -n "${nginx_pid:-}" ]]; then
        kill -QUIT "$nginx_pid" 2>/dev/null || true
        wait "$nginx_pid" || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$work/logs"
cargo build --release --locked
go build -o "$work/client" tests/bench/main.go
"$nginx" -p "$work/" -c "$PWD/tests/bench/nginx.conf" -t
"$nginx" -p "$work/" -c "$PWD/tests/bench/nginx.conf" &
nginx_pid=$!
target/release/xabcio run tests/bench/gateway.toml &
edge_pid=$!
sleep 0.5
kill -0 "$nginx_pid" "$edge_pid"
"$work/client"
