#!/usr/bin/env bash
# Run the tests, build the package, then use the packaged programs with a fake
# keyboard and open the popover in a headless compositor. Run it from the
# repository root through the dev shell:
#
#   nix develop --no-write-lock-file -c scripts/verify.sh
#
# Nothing here reaches the real buses, devices or desktop. The programs run in a
# sandbox without /sys/class and with an empty /dev. Set SPLITS_PACKAGE to check
# a package that is already built.
set -euo pipefail

export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/session
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent/system

echo "== tests"
cargo test --locked --all-targets

echo "== build"
package=${SPLITS_PACKAGE:-$(nix build --no-write-lock-file --no-link --print-out-paths .)}
echo "$package"

echo "== NixOS and Home Manager modules"
nix flake check --no-write-lock-file

echo "== popover"
scripts/check-popover.sh

echo "== packaged programs"
e2e=$(cargo test --locked --test e2e --no-run 2>&1 | sed -n 's/.*Executable.*(\(.*\))$/\1/p')
bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /sys/class --tmpfs /tmp \
  --ro-bind "$PWD" "$PWD" --unshare-pid --die-with-parent \
  --setenv TMPDIR /tmp --setenv SPLITS_BIN_DIR "$package/bin" \
  "$(realpath "$e2e")" --ignored
