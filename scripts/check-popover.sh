#!/usr/bin/env bash
# Open and toggle the popover in a headless compositor. Run it in the dev shell:
#   nix develop --no-write-lock-file -c scripts/check-popover.sh [screenshot.png]
set -euo pipefail

unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK I3SOCK HYPRLAND_INSTANCE_SIGNATURE
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent/system
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/session
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=1
export GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none
export G_DEBUG=fatal-criticals
ulimit -c 0
runtime=$(mktemp -d)
export XDG_RUNTIME_DIR="$runtime"

cleanup() {
    if [[ -n ${keyboard:-} ]]; then
        kill "$keyboard" 2>/dev/null || true
        wait "$keyboard" || true
    fi
    if [[ -n ${compositor:-} ]]; then
        kill "$compositor" 2>/dev/null || true
        wait "$compositor" || true
    fi
    rm -rf "$runtime"
}
trap cleanup EXIT
printf 'xwayland disable\n' > "$runtime/config"
sway -c "$runtime/config" >"$runtime/log" 2>&1 &
compositor=$!
for ((i = 0; i < 200; i++)); do
    for socket in "$runtime"/wayland-*; do
        if [[ -S "$socket" ]]; then
            # A headless seat needs a keyboard to exercise focus loss on
            # close. Keep a virtual keyboard attached without sending keys.
            WAYLAND_DISPLAY="$socket" wtype -s 300000 &
            keyboard=$!
            export SPLITS_TEST_DISPLAY="$socket"
            export SPLITS_TEST_SCREENSHOT="${1:-}"
            cargo test --locked --test popover -- --exact --ignored second_activation_closes_cleanly \
                | tee "$runtime/result"
            grep -q "1 passed" "$runtime/result"
            kill -0 "$keyboard"
            exit
        fi
    done
    kill -0 "$compositor" 2>/dev/null || break
    sleep 0.025
done
cat "$runtime/log" >&2
echo 'Could not start headless Sway' >&2
exit 1
