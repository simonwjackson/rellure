# The old worker URL must keep serving JavaScript to retire installations.
{ pkgs }:
pkgs.runCommand "rellure-retired-reader" { nativeBuildInputs = [ pkgs.nodejs ]; } ''
  mkdir -p $out
  cp ${../services/comics/retired}/index.html $out/
  cp ${../services/comics/retired}/service-worker.js $out/
  node ${./retired-worker.test.mjs} $out
''
