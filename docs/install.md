# Install Rellure

Run the library server on the machine that holds your books. Install the reader on each Linux device you read on. The reader needs Wayland.

## Nix

With [Nix](https://nixos.org/download/) and flakes enabled, follow [Use](../README.md#use) to start both programs. You don't need to clone the repository.

## AppImage or Flatpak

Both packages contain just the reader. If you already run a server, skip its setup and [pair the reader](devices.md).

Check `uname -m` for your architecture (`x86_64` or `aarch64`). Download the matching file and `SHA256SUMS` from [Releases](https://github.com/simonwjackson/rellure/releases). The first release, v0.1.0, only contains source. You can also [build the packages](build.md).

In a folder with the checksum list and the file you downloaded, run:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Check that your file says `OK` before you open it.

### AppImage

Use a distribution with glibc 2.39 or newer, xkbcommon and OpenGL.

```sh
chmod +x Rellure-*.AppImage
./Rellure-*.AppImage
```

If FUSE is unavailable, run `./Rellure-*.AppImage --appimage-extract-and-run`.

### Flatpak

[Set up Flathub](https://flathub.org/setup) first. The Flatpak keeps its data separate from other installs, so it needs its own pairing code.

```sh
flatpak install --user ./Rellure-*.flatpak
flatpak run io.github.simonwjackson.Rellure
```

## Narration samples

The server needs a speech model. The standard build doesn't include one.

| Reader | Playback |
| --- | --- |
| Nix | Includes mpv |
| AppImage | Uses `/usr/bin/mpv` if installed |
| Flatpak | No player included |
