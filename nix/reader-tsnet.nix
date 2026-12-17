{ pkgs }:

# The reader's own tailnet node — https://reader.<tailnet>.ts.net,
# independent of the machine hostname.
pkgs.buildGoModule {
  pname = "reader-tsnet";
  version = "1.0.0";
  src = ../services/reader-tsnet;
  vendorHash = "sha256-evPFoKC8Yd2gXvg/R+pBGt9YlVBVAi87llHnaG0jXWY=";
  env.CGO_ENABLED = 0;
}
