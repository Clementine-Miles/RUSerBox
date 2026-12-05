#!/usr/bin/env bash
# Print comparable dependency measurements for the workspace, the Android app
# closure and the Linux Monitor. Used for the Stage I baseline and final report.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

count() { sort -u | grep -c . || true; }
tree() { cargo tree --locked --prefix none --no-dedupe "$@" 2>/dev/null | sed 's/ (\*)$//; s/ (proc-macro)$//' | awk '{print $1" "$2}'; }

echo "workspace members: $(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["workspace_members"]))')"
echo "Cargo.lock packages: $(grep -c '^name = ' Cargo.lock)"
echo "workspace normal+build (host): $(tree --workspace -e normal,build | count)"
echo "app normal (aarch64-linux-android): $(tree -p ruserbox -e normal --target aarch64-linux-android | count)"
echo "app normal+build (aarch64-linux-android): $(tree -p ruserbox -e normal,build --target aarch64-linux-android | count)"
echo "monitor normal (x86_64-unknown-linux-gnu): $(tree -p server_box_monitor -e normal --target x86_64-unknown-linux-gnu | count)"
echo "app duplicate crate names (android): $(tree -p ruserbox -e normal --target aarch64-linux-android | sort -u | awk '{print $1}' | uniq -d | tr '\n' ' ')"
echo "workspace duplicate crate names: $(tree --workspace -e normal,build | sort -u | awk '{print $1}' | uniq -d | tr '\n' ' ')"
android="$(tree -p ruserbox -e normal --target aarch64-linux-android | sort -u)"
for crate in reqwest hyper tokio-tungstenite webpki-roots x509-cert sha2 aws-lc-sys roxmltree regex sbm_redfish sbm_virt; do
    if grep -q "^$crate " <<< "$android"; then
        echo "android closure contains $crate"
    fi
done
echo "app feature closure lines (android, -e features): $(cargo tree --locked -p ruserbox -e features --target aarch64-linux-android --prefix none 2>/dev/null | sort -u | grep -c .)"
