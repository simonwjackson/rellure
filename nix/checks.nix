{ nativePackages, pkgs, src, comics-web, comics-server, readerTsnet }:

nativePackages // {
  inherit comics-web comics-server readerTsnet;

  generated-contract = pkgs.runCommand "comics-generated-contract-check" {
    nativeBuildInputs = [ pkgs.typeshare pkgs.diffutils pkgs.perl ];
  } ''
    typeshare ${src}/contracts/comics-rpc \
      --lang=typescript \
      --output-file=comics.ts
    sed -i -e 's/[[:space:]]\+$//' comics.ts
    perl -0pi -e 's/\n+\z/\n/' comics.ts
    diff -u ${src}/contracts/generated/comics.ts comics.ts
    touch $out
  '';
}
