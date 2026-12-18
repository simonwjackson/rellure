# Read on one computer

Rellure runs two programs on your Linux desktop. The library scans your folders and the reader opens your books. You run both on the same computer.

## Start your library

Use [Nix](https://nixos.org/download/) with flakes enabled. Replace the example folders with your own, or put a comic in `~/Comics` or an EPUB in `~/Books`.

```sh
mkdir -p ~/Comics ~/Books
nix run github:simonwjackson/rellure#comics-server -- \
  --root ~/Comics --epub-root ~/Books
```

Leave this terminal open. The library listens on `127.0.0.1:4288` by default.

## Open the reader

Choose one of the options below on the same Wayland desktop. The AppImage and Flatpak include the reader only. All three options use the library you just started.

### Downloads

[Version 0.1.0](https://github.com/simonwjackson/rellure/releases/tag/v0.1.0) contains source only. For a preview, sign in to GitHub and open the latest successful [Linux build on main](https://github.com/simonwjackson/rellure/actions/workflows/linux.yml?query=branch%3Amain+event%3Apush). Under **Artifacts**, download the archive for your computer. Run `uname -m` if you're unsure which one to choose.

| `uname -m` | Archive |
| --- | --- |
| `x86_64` | `packages-ubuntu-24.04` |
| `aarch64` | `packages-ubuntu-24.04-arm` |

Extract the archive and open a terminal in that folder. It contains both formats. If the downloads have expired, [build the packages locally](build.md#build-a-package).

### AppImage

Run these commands in the folder you [extracted](#downloads). The AppImage needs glibc 2.39 or newer, xkbcommon and OpenGL.

```sh
chmod +x Rellure-*.AppImage
./Rellure-*.AppImage
```

If you don't have FUSE, use `./Rellure-*.AppImage --appimage-extract-and-run`.

### Flatpak

[Set up Flathub](https://flathub.org/setup) and run these commands in the folder you [extracted](#downloads). Flatpak stores its data separately, so it asks for its own code even if you've used another format.

```sh
flatpak install --user ./Rellure-*.flatpak
flatpak run io.github.simonwjackson.Rellure
```

### Nix

Open a second terminal and run the reader directly:

```sh
nix run github:simonwjackson/rellure#reader-native
```

## Open your first book

The first time you open the reader, it shows a six-digit code. This connects the reader to your local library. Open another terminal on the same computer and replace `482913` with your code:

```sh
nix run github:simonwjackson/rellure#comics-server -- admit 482913
```

Select a cover to start reading. The next time you start the library and open the same reader, Rellure remembers your place.

To keep a book available when the library isn't running, hold its cover and turn on **Keep on this device**. Wait for the download to finish before you close the library.

## Narration samples

The library needs a speech model. The standard build doesn't include one.

| Reader | Playback |
| --- | --- |
| Nix | Includes mpv |
| AppImage | Uses `/usr/bin/mpv` if installed |
| Flatpak | No player included |

## Verify a release download

When a [release](https://github.com/simonwjackson/rellure/releases) includes packages, download `SHA256SUMS` alongside your file. In that folder, run:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Check that your file says `OK` before you open it. Preview archives don't include this checksum list.
