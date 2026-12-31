#!/usr/bin/env bash
# Open and toggle the popover in a headless compositor. Run it in the dev shell:
#   nix develop --no-write-lock-file -c scripts/check-popover.sh [screenshot.png]
set -euo pipefail

unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK I3SOCK HYPRLAND_INSTANCE_SIGNATURE
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent/system
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/session
export WLR_BACKENDS=x11 WLR_RENDERER=pixman WLR_X11_OUTPUTS=1
export GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none
export GDK_SCALE=1 GDK_DPI_SCALE=1
export G_DEBUG=fatal-criticals
ulimit -c 0
runtime=$(mktemp -d)
export XDG_RUNTIME_DIR="$runtime" XDG_CONFIG_HOME="$runtime"

cleanup() {
    if [[ -n ${compositor:-} ]]; then
        kill "$compositor" 2>/dev/null || true
        wait "$compositor" || true
    fi
    if [[ -n ${xserver:-} ]]; then
        kill "$xserver" 2>/dev/null || true
        wait "$xserver" || true
    fi
    rm -rf "$runtime"
}
trap cleanup EXIT
# Supply Sway with a virtual keyboard for focus loss on close and a pointer
# for the held-click tests. Only Sway sees this display. GTK uses Wayland.
coproc { exec Xvfb -displayfd 1 -screen 0 1280x720x24 -nolisten tcp 2>"$runtime/xvfb.log"; }
xserver=$COPROC_PID
if ! read -r -t 5 display <&"${COPROC[0]}"; then
    cat "$runtime/xvfb.log" >&2
    exit 1
fi
printf 'xwayland disable\noutput X11-1 mode 1280x720\n' > "$runtime/config"
DISPLAY=":$display" sway -c "$runtime/config" >"$runtime/log" 2>&1 &
compositor=$!
for ((i = 0; i < 200; i++)); do
    for socket in "$runtime"/wayland-*; do
        if [[ -S "$socket" ]]; then
            export SPLITS_TEST_DISPLAY="$socket"
            export SPLITS_TEST_SCREENSHOT="${1:-}"
            cargo test --locked --test popover -- --exact --ignored second_activation_closes_cleanly \
                | tee "$runtime/result"
            grep -q "1 passed" "$runtime/result"
            ipc=("$runtime"/sway-ipc.*.sock)
            [[ ${#ipc[@]} == 1 && -S "${ipc[0]}" ]]
            export SPLITS_TEST_SWAYSOCK="${ipc[0]}"
            cargo test --locked --test daemon -- --ignored --test-threads=1 gtk_held_ \
                | tee "$runtime/gestures"
            grep -Fq "test result: ok. 2 passed;" "$runtime/gestures"
            exit
        fi
    done
    kill -0 "$compositor" 2>/dev/null || break
    sleep 0.025
done
cat "$runtime/log" >&2
echo 'Could not start headless Sway' >&2
exit 1
