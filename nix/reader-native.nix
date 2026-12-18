{ pkgs, proseql, comics-server }:

let
  # The UI names Roboto and Literata. The devices ship neither, so the
  # package brings its own copies and Slint reads them from this folder.
  # Bold italic is for inline emphasis that is both (M3).
  fonts = pkgs.runCommand "reader-native-fonts" { } ''
    mkdir -p $out
    ln -s ${pkgs.roboto}/share/fonts/truetype/Roboto-{Regular,Medium,Bold}.ttf $out/
    ln -s ${pkgs.literata}/share/fonts/truetype/Literata-{Regular,Bold,Italic,BoldItalic}.ttf $out/
  '';
in
pkgs.rustPlatform.buildRustPackage {
  pname = "reader-native";
  version = (builtins.fromTOML (builtins.readFile ../clients/native/Cargo.toml)).package.version;
  passthru = { inherit fonts; };
  src = import ./rust-source.nix { inherit pkgs proseql; };
  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = [ "-p" "reader-native" ];
  cargoTestFlags = [ "-p" "reader-native" "-p" "reader-library" ];
  nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper ];
  # libarchive is for the tests only: the library's tests run the real server.
  buildInputs = [ pkgs.fontconfig pkgs.libxkbcommon pkgs.libarchive ];
  # The emphasis tests set text in the book's face, as the app does.
  preCheck = ''
    export SLINT_DEFAULT_FONT=${fonts}
  '';
  # Narration plays through this mpv and no other: the unwrapped binary, so
  # no shell wrapper runs, named by its store path.
  postInstall = ''
    wrapProgram $out/bin/reader-native \
      --set READER_MPV ${pkgs.mpv-unwrapped}/bin/mpv \
      --set-default READER_LIBRARY ${comics-server}/bin/comics-server \
      --set SLINT_BACKEND winit-femtovg \
      --set-default SLINT_DEFAULT_FONT ${fonts} \
      --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.wayland pkgs.libxkbcommon pkgs.libglvnd ]}
  '';
  meta.mainProgram = "reader-native";
}
