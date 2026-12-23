#!/bin/sh
# Runs MailCtrl's mail code against a throwaway mail server (src/mail/server_tests.rs says which variables
# it needs), with a HOME of its own and no session bus: no real account, keyring or mail is touched.
# scripts/server-tests.sh [test name]
set -e
cd "$(dirname "$0")/.."
T=$(mktemp -d "${TMPDIR:-/tmp}/mailctrl-server-tests.XXXXXX")
trap 'rm -rf "$T"' EXIT
B=$(cargo test --no-run --message-format=json 2>/dev/null | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -1)
[ -n "$B" ] || { cargo test --no-run; exit 1; }
one() {
  # Unoptimised futures are big.
  env RUST_MIN_STACK=16777216 HOME="$T" XDG_CONFIG_HOME="$T/config" XDG_DATA_HOME="$T/data" XDG_CACHE_HOME="$T/cache" XDG_RUNTIME_DIR="$T" \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent "$B" --ignored --nocapture --test-threads=1 "$@"
}
if [ -n "$1" ]; then one "mail::server_tests::$1"; else one mail::server_tests:: --skip host_name; one mail::server_tests::host_name; fi
