# Verify

None of these checks reach the real keyboard, the system or session bus, or the
desktop. Tests start their own `dbus-daemon` and a fake BlueZ
(`tests/common/`), and USB keyboards are fixture directories.

## Everything, in order

```sh
nix develop --no-write-lock-file -c scripts/verify.sh
```

This runs the tests, builds the package and the flake checks, opens the popover
and then checks the packaged programs. It stops at the first failure.
`SPLITS_PACKAGE=<store path>` skips the package build and checks that package
instead.

## NixOS and Home Manager modules

`nix flake check --no-write-lock-file` builds both checks from `nix/checks.nix`:
`udev` checks the packaged rule and that its file name sorts before systemd's
`73-seat-late.rules`, which grants the access. `home-manager` checks the service
command line for default and custom options.

## The popover in a headless compositor

```sh
nix develop --no-write-lock-file -c scripts/check-popover.sh [screenshot.png]
```

This opens the popover in an isolated Sway session with a virtual keyboard and
pointer from Xvfb. It activates the popover a second time and expects a clean
exit. Give it a path to save a screenshot. The script also holds the pointer
on each charger control and Space on Stop Charging while the daemon switches
between two fake keyboards. Releasing must cause no writes. A new press must
reach the replacement exactly once even if the alerts setting changes.
The other popover tests in `tests/popover.rs` need no display and run with
the rest of the suite.

## The packaged programs with a fake keyboard

The last step of `scripts/verify.sh` runs `tests/e2e.rs` in a `bwrap` sandbox
that hides `/sys/class` and `/dev`. It starts the packaged `splitsd` and uses
`splits` against it. It checks status and Waybar output, `watch` when the daemon
exits, normal and critical battery alerts on a fake desktop, charger commands,
a keyboard that stops answering, and an idle daemon that must not keep reading
the keyboard.

The sandbox matters. `splitsd` and a `splits` command without a daemon scan the
real `/sys/class/hidraw`, and `splits set` and `splits do` send real commands to
the charger. Never start them against the real buses to try something out.

## Only on the real keyboard

- A successful hidraw feature report. Fixture files cannot answer that `ioctl`,
  so tests cover its result handling and the sysfs fallback.
- Radio behavior: read latency, sleep and reconnect, and battery use over a day.
- Whether the firmware's flash keeps a saved charge limit.
- Device access through the udev rule in a real login session.
