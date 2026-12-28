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

  # Exercise the exported module without a new Home Manager flake input.
  # Declare only the two Home Manager options the module writes.
  home =
    settings:
    (lib.evalModules {
      specialArgs = { inherit pkgs; };
      modules = [
        self.homeManagerModules.default
        {
          options.home.packages = lib.mkOption {
            type = lib.types.listOf lib.types.package;
            default = [ ];
          };
          options.systemd.user.services = lib.mkOption {
            type = lib.types.attrsOf lib.types.anything;
            default = { };
          };
          config.services.splits = settings;
        }
      ];
    }).config;
  disabled = home { };
  default = home { enable = true; };
  package = pkgs.writeShellScriptBin "splitsd" "exit 1";
  custom = home {
    inherit package;
    enable = true;
    pollInterval = 17;
    lowBatteryThreshold = 28;
    nameFilter = "Hatsu %Z $KEY";
    iconColor = "#c0caF5";
    enableTray = false;
    showDisconnected = true;
    notifications = false;
  };
  command = cfg: cfg.systemd.user.services.splitsd.Service.ExecStart;
in
{
  home-manager =
    assert disabled.home.packages == [ ];
    assert !(disabled.systemd.user.services ? splitsd);
    assert default.home.packages == [ self.packages.${system}.default ];
    assert
      command default
      == ''${self.packages.${system}.default}/bin/splitsd "--poll-interval" "10" "--low-threshold" "20"'';
    assert custom.home.packages == [ package ];
    assert lib.assertMsg (
      command custom
      == ''${package}/bin/splitsd "--poll-interval" "17" "--low-threshold" "28" "--filter" "Hatsu %%Z $$KEY" "--icon-color" "#c0caF5" "--no-tray" "--show-disconnected" "--no-notifications"''
    ) "Unexpected systemd command: ${command custom}";
    pkgs.runCommand "check-splits-home-manager" { } "touch $out";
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
