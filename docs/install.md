# Read on one computer

Rellure sets up its own library the first time you open it. You add your comics and books from the app, and Rellure remembers where you stop. You don't need a terminal or a pairing code.

## Get Rellure

Choose one of the options below for a Wayland desktop on x86-64 or ARM64. Each one includes the library.

### Downloads

[Version 0.1.0](https://github.com/simonwjackson/rellure/releases/tag/v0.1.0) contains source only. For a preview, sign in to GitHub and open the latest successful [Linux build on main](https://github.com/simonwjackson/rellure/actions/workflows/linux.yml?query=branch%3Amain+event%3Apush). Under **Artifacts**, download the archive for your computer. Run `uname -m` if you're unsure which one to choose.

| `uname -m` | Archive |
| --- | --- |
| `x86_64` | `packages-ubuntu-24.04` |
| `aarch64` | `packages-ubuntu-24.04-arm` |

Extract the archive and open a terminal in that folder. It contains both formats. If the downloads have expired, [build the packages locally](build.md#build-a-package).

### AppImage

The AppImage needs glibc 2.39 or newer, xkbcommon and OpenGL.

```sh
chmod +x Rellure-*.AppImage
./Rellure-*.AppImage
```

If you don't have FUSE, use `./Rellure-*.AppImage --appimage-extract-and-run`.

### Flatpak

[Set up Flathub](https://flathub.org/setup) first.

```sh
flatpak install --user ./Rellure-*.flatpak
flatpak run io.github.simonwjackson.Rellure
```

### Nix

With [Nix](https://nixos.org/download/) and flakes enabled, run:

```sh
nix run github:simonwjackson/rellure#reader-native
```

## Add your comics and books

Select **Add comics or books** and choose CBZ, CBR, PDF or DRM-free EPUB files. To add everything in a folder, select **Choose a folder**. You can also drop files and folders on the window, or open a file with Rellure from your file manager.

Rellure copies each file into its library and shows it on home. If it can't add a file, it names the file and says why. Your library is in `~/.local/share/rellure/library`. The Flatpak keeps it in `~/.var/app/io.github.simonwjackson.Rellure/data/rellure/library`.

Select a cover to start reading. Rellure remembers your place the next time you open it.

## Use a library you already run

If a library already answers at `127.0.0.1:4288`, or `READER_SERVER` names one, Rellure uses that library instead of starting its own. It then shows a six-digit code once, as another device would. See [pair another reader](devices.md#pair-another-reader).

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
