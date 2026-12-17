{ pkgs, proseql }:

pkgs.rustPlatform.buildRustPackage {
  pname = "reader-node";
  version = "0.1.0";
  src = import ./rust-source.nix { inherit pkgs proseql; };
  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = [ "-p" "reader-node" ];
  cargoTestFlags = [ "-p" "reader-node" ];
  installPhase = "touch $out";
}
