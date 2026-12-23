{
  lib,
  rustPlatform,
  makeWrapper,
  pueue,
  wl-clipboard,
  xclip,
}:

let
  cargoToml = lib.importTOML ./Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = "pueui";
  inherit (cargoToml.package) version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ makeWrapper ];

  # --suffix, not --prefix: the system's pueue matches the running pueued, so
  # it must win; this one is only a fallback. The clipboard tools are optional
  # (copying also goes through OSC 52, which is what works over SSH).
  postInstall = ''
    wrapProgram $out/bin/pueui --suffix PATH : ${
      lib.makeBinPath [
        pueue
        wl-clipboard # wl-copy
        xclip
      ]
    }
  '';

  meta = {
    description = "Terminal manager and viewer for the pueue task queue";
    homepage = "https://github.com/cdsupina/pueui";
    platforms = lib.platforms.linux;
    mainProgram = "pueui";
  };
}
