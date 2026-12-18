{
  description = "Rellure — a native reader and library server for comics and EPUB books";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgsTts.url = "github:NixOS/nixpkgs/c06b4ae3d6599a672a6210b7021d699c351eebda";
    flake-utils.url = "github:numtide/flake-utils";
    proseql = {
      url = "github:simonwjackson/proseql";
      flake = false;
    };
  };

  outputs =
    { self
    , nixpkgs
    , nixpkgsTts
    , flake-utils
    , proseql
    , ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        src = ./.;
        comics-web = import ./nix/reader-web.nix { inherit pkgs; };
        readerTsnet = import ./nix/reader-tsnet.nix { inherit pkgs; };
        ttsCuda = import ./nix/kokoro-tts-cuda.nix {
          nixpkgs = nixpkgsTts;
          inherit system;
        };
        servicePackages = import ./nix/comics-service.nix {
          inherit
            pkgs
            comics-web
            readerTsnet
            proseql
            ;
          kokoroWorker = if system == "x86_64-linux" then ttsCuda.worker else null;
        };
        inherit (servicePackages) comics-server comics;
        nativePackages = nixpkgs.lib.optionalAttrs pkgs.stdenv.isLinux {
          reader-native = import ./nix/reader-native.nix { inherit pkgs proseql comics-server; };
        };
        projectChecks = import ./nix/checks.nix {
          inherit nativePackages;
          inherit
            pkgs
            src
            comics-web
            comics-server
            readerTsnet
            ;
        };
        checkRunner = pkgs.writeShellApplication {
          name = "comics-check";
          text = ''
            test -e ${projectChecks.comics-web}
            test -e ${projectChecks.comics-server}
            ${pkgs.lib.optionalString pkgs.stdenv.isLinux "test -e ${projectChecks.reader-native}"}
            test -e ${projectChecks.readerTsnet}
            test -e ${projectChecks.generated-contract}
            echo "Rellure Rust, worker retirement, contract, and Nix gates passed."
          '';
        };
      in
      {
        packages = nativePackages // nixpkgs.lib.optionalAttrs pkgs.stdenv.isLinux
          (import ./nix/portable.nix { inherit pkgs; reader = nativePackages.reader-native; server = servicePackages.comics-server; }) // {
          inherit (servicePackages) comics-server-panels comics-panels;
          inherit
            comics-web
            comics-server
            readerTsnet
            comics
            ;
          default = comics;
        }
        // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
          kokoro-tts-cuda = ttsCuda.package;
          kokoro-tts-worker = ttsCuda.worker;
          comics-tts = servicePackages.comics-tts;
          comics-tts-panels = servicePackages.comics-tts-panels;
        };

        apps = {
          default = {
            type = "app";
            program = "${comics-server}/bin/comics-server";
          };
          check = {
            type = "app";
            program = "${checkRunner}/bin/comics-check";
          };
        }
        // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
          kokoro-cuda-check = {
            type = "app";
            program = "${ttsCuda.cudaCheck}/bin/kokoro-cuda-check";
          };
          kokoro-tts-worker = {
            type = "app";
            program = "${ttsCuda.worker}/bin/kokoro-tts-worker";
          };
        };

        devShells = {
          default = import ./nix/tasks.nix { inherit pkgs proseql; };
        }
        // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
          tts-cuda = ttsCuda.devShell;
        };

        checks = projectChecks // nixpkgs.lib.optionalAttrs pkgs.stdenv.isLinux {
          reader-node = import ./nix/reader-node.nix { inherit pkgs proseql; };
        };
      }
    );
}
