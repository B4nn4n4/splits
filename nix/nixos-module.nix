{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.splits.udev;
in
{
  options.services.splits.udev = {
    enable = lib.mkEnableOption "uaccess udev rules for ZMK USB HID battery hidraw Feature Report 2 reads";
  };

  config = lib.mkIf cfg.enable {
    # Grant the active local user session read/write access to ZMK USB hidraw
    # interfaces (default ZMK VID:PID 1d50:615e) so splitsd can read vendor
    # Feature Report 2 (true split battery freshness/level/charging) without root.
    # The tag must exist when systemd applies ACLs in 73-seat-late.rules.
    # services.udev.extraRules would put it in 99-local.rules.
    services.udev.packages = [
      (pkgs.writeTextFile {
        name = "splits-udev-rules";
        destination = "/lib/udev/rules.d/70-splits.rules";
        text = ''
          SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="615e", TAG+="uaccess"
        '';
      })
    ];
  };
}
