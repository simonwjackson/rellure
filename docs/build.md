# Build Rellure

Use Git and [Nix](https://nixos.org/download/) with flakes enabled.

```sh
git clone https://github.com/simonwjackson/rellure.git
cd rellure
```

## Run from a checkout

Use the [one-computer setup](install.md#start-your-library) with `.#comics-server` and `.#reader-native` in place of the GitHub flake references.

## Build a package

Both formats use the same `reader-native` binary and fonts. Each command writes its package under `result/`.

| Format | Command |
| --- | --- |
| AppImage | `nix build .#appimage` |
| Flatpak | `nix build .#flatpak` |

## Publish a release

[Linux packages](../.github/workflows/linux.yml) builds both formats on x86-64 and ARM64. Each runs on a separate Ubuntu runner without Nix. The check opens an empty library under Wayland.

For a preview, download the artifacts from a [workflow run](https://github.com/simonwjackson/rellure/actions/workflows/linux.yml).

For a release, prefix the [reader version](../clients/native/Cargo.toml) with `v` and tag the commit you want to ship. Publish the release on GitHub using that tag. Once the checks pass, the workflow attaches four files and `SHA256SUMS` to the release.
