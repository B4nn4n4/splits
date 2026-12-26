# Verify

None of these checks reach the real keyboard, the system or session bus, or the
desktop. Tests start their own `dbus-daemon` and a fake BlueZ
(`tests/common/`), and USB keyboards are fixture directories.

## Everything, in order

```sh
nix develop --no-write-lock-file -c scripts/verify.sh
```

This runs the tests, builds the package and then checks the packaged programs,
and stops at the first failure. `SPLITS_PACKAGE=<store path>` skips the build
and checks that package instead.

## The packaged programs with a fake keyboard

The last step of `scripts/verify.sh` runs `tests/e2e.rs` in a `bwrap` sandbox
that hides `/sys/class` and `/dev`. It starts the packaged `splitsd` and uses
`splits` against it: status and Waybar output, `watch`, charger commands, a
keyboard that stops answering, and an idle daemon that must not keep reading
the keyboard.

The sandbox matters. `splitsd` and a `splits` command without a daemon scan the
real `/sys/class/hidraw`, and `splits set` and `splits do` send real commands to
the charger. Never start them against the real buses to try something out.

## Only on the real keyboard

- A successful hidraw feature report. Fixture files cannot answer that `ioctl`,
  so tests cover its result handling and the sysfs fallback.
- Radio behavior: read latency, sleep and reconnect, and battery use over a day.
- Whether the firmware's flash keeps a saved charge limit.
