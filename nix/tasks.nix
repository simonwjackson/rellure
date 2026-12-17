{ pkgs, proseql }:

pkgs.mkShell {
  nativeBuildInputs = [
    pkgs.pkg-config
    pkgs.rustPlatform.bindgenHook
  ];
  buildInputs = [
    pkgs.cargo
    pkgs.rustc
    pkgs.clippy
    pkgs.rustfmt
    pkgs.libarchive
    pkgs.poppler-utils
    pkgs.nodejs
    pkgs.just
    pkgs.typeshare
  ];

  shellHook = ''
    mkdir -p .cache
    ln -sfn ${proseql} .cache/proseql
  '';
}
