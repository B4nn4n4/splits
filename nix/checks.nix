{
  pkgs,
  nixpkgs,
  self,
}:
let
  inherit (pkgs) lib;
  system = pkgs.stdenv.hostPlatform.system;

  udevPackages =
    enable:
    let
      host = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          self.nixosModules.default
          {
            system.stateVersion = "26.05";
            services.splits.udev.enable = enable;
          }
        ];
      };
    in
    builtins.filter (p: p.name == "splits-udev-rules") host.config.services.udev.packages;
  enabled = udevPackages true;
in
{
  udev =
    assert udevPackages false == [ ];
    assert lib.assertMsg (
      builtins.length enabled == 1
    ) "Enable splits via services.udev.packages before 73-seat-late.rules";
    pkgs.runCommand "check-splits-udev" { } ''
      grep -Fx 'SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="615e", TAG+="uaccess"' \
        ${builtins.head enabled}/lib/udev/rules.d/70-splits.rules
      touch "$out"
    '';
}
