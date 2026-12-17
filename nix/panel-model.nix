{ pkgs }:
let
  artifact = name: sha256: {
    inherit name;
    path = pkgs.fetchurl {
      url = "https://git.enoent.fr/kernald/panel-detection/releases/download/model-v0.1/${name}";
      inherit sha256;
    };
  };
in
pkgs.linkFarm "panel-model-v0.1" [
  (artifact "detector.onnx" "34b4e048931ae4a774f7846b7cab648b917f53429d8b45d60ea36b88fb83bc6f")
  (artifact "orderer.onnx" "b6db1b2aaec0dd73d9947c3e4bc65ac6ebcdc992fb9476176ab65b667f47d905")
]
