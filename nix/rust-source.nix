{ pkgs, proseql }:

# Cargo resolves all workspace manifests even when building one package.
pkgs.runCommand "comics-workspace" { } ''
  mkdir -p $out/{services,clients,.cache,contracts,nodes}
  cp ${../Cargo.toml} $out/Cargo.toml
  cp ${../Cargo.lock} $out/Cargo.lock
  cp -r ${../contracts/comics-rpc} $out/contracts/comics-rpc
  cp -r ${../contracts/mirror-proof} $out/contracts/mirror-proof
  cp -r ${../contracts/generated} $out/contracts/generated
  cp -r ${../services/comics} $out/services/comics
  cp -r ${../nodes/reader-node} $out/nodes/reader-node
  cp -r ${../clients/library} $out/clients/library
  cp -r ${../clients/native} $out/clients/native
  cp -r ${proseql} $out/.cache/proseql
''
