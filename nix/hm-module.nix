{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.splits;
  defaultPackage = pkgs.callPackage ../. { };
  # ExecStart is parsed by systemd. Quote each argument and keep literal
  # specifiers and environment variables in keyboard names intact.
  escapeArg = arg: builtins.replaceStrings [ "%" "$" ] [ "%%" "$$" ] (builtins.toJSON arg);
  args = [
    "--poll-interval"
    (toString cfg.pollInterval)
    "--low-threshold"
    (toString cfg.lowBatteryThreshold)
  ]
  ++ lib.optionals (cfg.nameFilter != "") [
    "--filter"
    cfg.nameFilter
  ]
  ++ lib.optionals (cfg.iconColor != null) [
    "--icon-color"
    cfg.iconColor
  ]
  ++ lib.optional (!cfg.enableTray) "--no-tray"
  ++ lib.optional cfg.showDisconnected "--show-disconnected"
  ++ lib.optional (!cfg.notifications) "--no-notifications";
in
{
  options.services.splits = {
    enable = lib.mkEnableOption "splits companion daemon, tray icon, and CLI for ZMK split keyboards";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      description = "Package providing splits and splitsd.";
    };

    pollInterval = lib.mkOption {
      type = lib.types.ints.positive;
      default = 10;
      description = "Seconds between telemetry refreshes.";
    };

    lowBatteryThreshold = lib.mkOption {
      type = lib.types.ints.between 1 99;
      default = 20;
      description = "Battery percentage at or below which low-battery alerts and urgent styling activate.";
    };

    nameFilter = lib.mkOption {
      type = lib.types.str;
      default = "";
      description = "Optional case-insensitive substring filter for matching ZMK keyboards.";
    };

    enableTray = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Publish a StatusNotifierItem tray icon and DBusMenu (works with Waybar tray).";
    };

    iconColor = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "#[0-9a-fA-F]{6}");
      default = null;
      example = "#c0caf5";
      description = ''
        Normal tray icon color as `#rrggbb`. Offline halves use the same color, dimmed.
        Charging, low-battery, and locked-charger colors and the popover are unaffected.
        `null` keeps the built-in colors.
      '';
    };

    showDisconnected = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Keep the tray icon active even when no ZMK keyboard is connected.";
    };

    notifications = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Emit desktop notifications for low battery and Hatsu charger faults.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    systemd.user.services.splitsd = {
      Unit = {
        Description = "ZMK split keyboard companion daemon (splits)";
        After = [ "graphical-session.target" ];
        PartOf = [ "graphical-session.target" ];
      };
      Service = {
        Type = "simple";
        ExecStart = "${lib.getExe' cfg.package "splitsd"} ${lib.concatMapStringsSep " " escapeArg args}";
        Restart = "on-failure";
        RestartSec = 3;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = "read-only";
        RestrictAddressFamilies = [
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = false;
      };
      Install = {
        WantedBy = [ "graphical-session.target" ];
      };
    };
  };
}
