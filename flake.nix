{
  description = "Linux companion daemon, Wayland popover UI, tray icon, and CLI for ZMK split keyboards";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          pkg = pkgs.callPackage ./default.nix { };
        in
        {
          default = pkg;
          splits = pkg;
        }
      );

      checks = forAllSystems (pkgs: import ./nix/checks.nix { inherit pkgs nixpkgs self; });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          nativeBuildInputs = [
            pkgs.cargo
            pkgs.rustc
            pkgs.rustfmt
            pkgs.clippy
            pkgs.dbus
            pkgs.pkg-config
            # For scripts/verify.sh and scripts/check-popover.sh
            pkgs.bubblewrap
            pkgs.grim
            pkgs.sway
            pkgs.xdotool
            pkgs.xvfb
          ];
          buildInputs = [
            pkgs.gtk4
            pkgs.gtk4-layer-shell
            pkgs.glib
            pkgs.cairo
            pkgs.pango
            pkgs.graphene
            pkgs.gdk-pixbuf
          ];
        };
      });

      nixosModules.default = import ./nix/nixos-module.nix;
      homeManagerModules.default = import ./nix/hm-module.nix;
    };
}
