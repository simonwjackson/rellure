{ pkgs, comics-web, readerTsnet, proseql, kokoroWorker ? null }:

let

  # The server links libarchive rather than shelling out to bsdtar. RAR5
  # support comes from libarchive's BSD-licensed reader.
  comics-server = mkServer false;
  comics-server-panels = mkServer true;
  mkServer = panels: pkgs.rustPlatform.buildRustPackage {
    buildFeatures = pkgs.lib.optional panels "panels";
    checkFeatures = pkgs.lib.optional panels "panels";
    pname = "comics-server";
    version = "0.1.0";
    src = import ./rust-source.nix { inherit pkgs proseql; };
    cargoBuildFlags = [ "-p" "comics-server" ];
    cargoTestFlags = [ "-p" "comics-server" ];

    cargoLock.lockFile = ../Cargo.lock;

    nativeBuildInputs = [
      pkgs.pkg-config
      pkgs.rustPlatform.bindgenHook
      pkgs.makeWrapper
      pkgs.poppler-utils
      pkgs.ffmpeg
    ];

    buildInputs = [ pkgs.libarchive ];

    postInstall = ''
      wrapProgram $out/bin/comics-server \
        --set PDFTOPPM ${pkgs.poppler-utils}/bin/pdftoppm \
        --set PDFINFO ${pkgs.poppler-utils}/bin/pdfinfo \
        --set COMICS_FFMPEG ${pkgs.ffmpeg}/bin/ffmpeg \
        ${pkgs.lib.optionalString panels ''--set ORT_DYLIB_PATH ${pkgs.onnxruntime}/lib/libonnxruntime.so --set-default COMICS_PANEL_MODELS ${import ./panel-model.nix { inherit pkgs; }}''}
    '';

    meta = {
      description = "Ingest and serve comic archives as normalised pages";
      mainProgram = "comics-server";
    };
  };

  # Installed imperatively with `nix profile add`, so unit files ship inside
  # the package and remain linked through the user's profile across upgrades.
  # The optional TTS variant alone references the CUDA worker closure.
  # `panels` picks the server built with panel detection. It is opt-in: the
  # licence of the model weights is not confirmed (plan D14).
  mkComics = { ttsWorker ? null, panels ? false }:
    let server = if panels then comics-server-panels else comics-server; in
    pkgs.stdenv.mkDerivation {
      pname = (if ttsWorker == null then "comics" else "comics-tts") + pkgs.lib.optionalString panels "-panels";
      version = "0.1.0";
      dontUnpack = true;
      nativeBuildInputs = [ pkgs.makeWrapper ];

      installPhase = ''
        mkdir -p $out/bin $out/share/systemd/user
        makeWrapper ${server}/bin/comics-server $out/bin/comics-server \
          --set COMICS_WEB ${comics-web} \
          --set-default COMICS_HOST 127.0.0.1 \
          ${pkgs.lib.optionalString (ttsWorker != null) ''--set COMICS_TTS_COMMAND ${ttsWorker}/bin/kokoro-tts-worker --set-default COMICS_NARRATION_CACHE_BYTES 5368709120''}
        ln -s ${readerTsnet}/bin/reader-tsnet $out/bin/reader-tsnet

        cat > $out/share/systemd/user/comics.service <<EOF
        [Unit]
        Description=Comics — ingest and serve a comics library
        Wants=network-online.target
        After=network-online.target

        [Service]
        Environment=COMICS_HOST=127.0.0.1
        Environment=COMICS_ROOT=%h/Comics
        ExecStart=%h/.nix-profile/bin/comics-server
        Restart=on-failure
        RestartSec=3
        Nice=10
        IOSchedulingClass=idle
        TimeoutStopSec=30

        [Install]
        WantedBy=default.target
        EOF

        cat > $out/share/systemd/user/reader-proxy.service <<EOF
        [Unit]
        Description=Reader tailnet node — https://reader.<tailnet>.ts.net
        Wants=network-online.target comics.service
        After=network-online.target comics.service

        [Service]
        ExecStart=%h/.nix-profile/bin/reader-tsnet
        Restart=on-failure
        RestartSec=3

        [Install]
        WantedBy=default.target
        EOF
      '';
    };
  comics = mkComics { };
  comics-tts = mkComics { ttsWorker = kokoroWorker; };
  comics-panels = mkComics { panels = true; };
  comics-tts-panels = mkComics { ttsWorker = kokoroWorker; panels = true; };
in
{
  inherit comics-server comics-server-panels comics comics-panels;
} // pkgs.lib.optionalAttrs (kokoroWorker != null) {
  inherit comics-tts comics-tts-panels;
}
