{
  lib,
  rustPlatform,
  dbus,
  pkg-config,
  wrapGAppsHook4,
  gtk4,
  gtk4-layer-shell,
  glib,
  cairo,
  pango,
  graphene,
  gdk-pixbuf,
}:
rustPlatform.buildRustPackage {
  pname = "splits";
  version = "0.2.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
    ];
  };

  cargoLock = {
    lockFile = ./Cargo.lock;
  };

  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook4
  ];

  # The tests talk to a private dbus-daemon.
  nativeCheckInputs = [ dbus ];

  buildInputs = [
    gtk4
    gtk4-layer-shell
    glib
    cairo
    pango
    graphene
    gdk-pixbuf
  ];

  meta = {
    description = "Linux companion daemon, Wayland popover UI, tray icon, and CLI for ZMK split keyboards";
    mainProgram = "splits";
    platforms = lib.platforms.linux;
  };
}
