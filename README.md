# splits

Linux companion daemon (`splitsd`), Wayland layer-shell popover (`splits-ui`), StatusNotifierItem tray icon, and CLI (`splits`) for ZMK split keyboards (Angry Miao Hatsu, Corneish Zen, Tractyl).

## Features

- **BLE + USB merged telemetry**:
  - BLE: BAS 1.0 (`0x2A19`), BAS 1.1 Battery Level Status (`0x2BED`), encrypted split right-half GATT (`60f554b9-ec21-443a-b22f-2eb6d9b88d27` / `f22910da-805a-4335-88bc-e3053bb77382`), and Hatsu charge control (`122b16e4-2904-40d1-973e-ab0d508967fd`).
  - USB: HID `hidraw` vendor Feature Report 2 (`[02, available, level, charging]`) with `power_supply` sysfs fallback.
- **Wayland popover (`splits-ui`)**: GTK4 + `gtk4-layer-shell` dark card anchored top-right with Left/Right battery bars (green for USB charging, turquoise for Qi charging, red for low), 80% Charge Limit toggle, Stop Charging button, Low Battery Alerts toggle, and Esc / click-outside dismiss.
- **Split-ergo tray icon**: 32×32 anti-aliased split keyboard silhouette with per-half color state and charging pulse (green = USB, turquoise = Qi).
- **D-Bus API & CLI**: `dev.b4nn4n4.Splits` session bus service + `splits status|watch|waybar|refresh|set|do|popover`.

## NixOS / Home Manager Usage

```nix
{
  inputs.splits = {
    url = "github:B4nn4n4/splits";
    inputs.nixpkgs.follows = "nixpkgs";
  };
}
```

- NixOS module (udev `uaccess` rule for ZMK `hidraw` Feature Report 2):
  `splits.nixosModules.default` → `services.splits.udev.enable = true;`
- Home Manager module (`splitsd` user service + CLI + popover):
  `splits.homeManagerModules.default` → `services.splits.enable = true;`

### Tray icon color

Set `iconColor` to match the tray icon to other bar icons:

```nix
services.splits.iconColor = "#c0caf5"; # null (default) keeps the built-in near-white
```

It accepts `null` or a `#rrggbb` string and maps to `splitsd --icon-color '#rrggbb'` (or `SPLITS_ICON_COLOR`). Offline halves use the same color, dimmed. Charging (green/turquoise), low (red), and locked-charger (amber) colors stay fixed, and the popover keeps its own colors.

## Development

```sh
nix develop
cargo test --all-targets
```

[VERIFY.md](VERIFY.md) describes the full check: tests, package, modules and the popover, all without a keyboard.
