<p align="center">
  <img src="assets/masthead.svg" width="100%" alt="Rellure. Pick up where you left off.">
</p>

<p align="center">
  <a href="clients/native/Cargo.toml"><img src="assets/badge-version.svg" height="28" alt="Version 0.1.0"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-rust.svg" height="28" alt="Rust 2021 edition"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-slint.svg" height="28" alt="Slint 1.14.1"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-platform.svg" height="28" alt="Linux, Wayland"></a>
</p>

<p align="center">
  <img src="assets/1-comics.png" width="100%" alt="Panel 1. The whole page. Or one panel at a time. A phone shows a full comic page; a tablet shows one panel of it, enlarged.">
</p>
<p align="center">
  <img src="assets/2-books.png" width="100%" alt="Panel 2. Books too. Dark page or paper. A tablet shows a book chapter in two columns on paper; a phone shows the same chapter on a dark page.">
</p>
<p align="center">
  <img src="assets/3-place.png" width="100%" alt="Panel 3. Stop on the phone. Carry on from the tablet. The phone shows page 4 of a comic; the tablet's home screen offers the same comic at page 4 of 6.">
</p>
<p align="center">
  <img src="assets/4-places.png" width="100%" alt="Panel 4. Read ahead on both? Keep the place you want. A sheet lists the phone's place and the tablet's place, each with a Keep button.">
</p>

## Get it

Rellure reads CBZ, CBR, PDF and DRM-free EPUB files on Linux with Wayland. The reader connects to a separate library server.

### Linux packages

Look for your architecture (`uname -m`) in [Releases](https://github.com/simonwjackson/rellure/releases). Version 0.1.0 shipped as source only. For a release with packages, download one file and check its hash against `SHA256SUMS`.

- **AppImage:** Make the file executable with `chmod +x Rellure-*.AppImage`, then open it. Use a distribution with glibc 2.39 or newer, Wayland, xkbcommon and OpenGL. Add `--appimage-extract-and-run` if FUSE is unavailable.
- **Flatpak:** With Flathub configured, run `flatpak install --user ./Rellure-*.flatpak`, then `flatpak run io.github.simonwjackson.Rellure`. Flatpak keeps its own data, so pair it separately.

Neither package includes the server. For narration samples, use the Nix reader or install mpv at `/usr/bin/mpv` for the AppImage. The Flatpak doesn't include a player.

### From source

You need Git and [Nix](https://nixos.org/download/) with flakes enabled.

```sh
git clone https://github.com/simonwjackson/rellure.git
cd rellure
mkdir -p ~/Comics ~/Books
nix run .#comics-server -- --root ~/Comics --epub-root ~/Books
```

Leave the server running. In another terminal, open the same `rellure` folder and start the reader:

```sh
nix run .#reader-native
```

The reader shows a six-digit code. In a third terminal in the same folder, replace `482913` with that code:

```sh
nix run .#comics-server -- admit 482913
```

To build either package yourself, run `nix build .#appimage` or `nix build .#flatpak`. The file appears under `result/`. Both use the same `reader-native` build. [Linux packages](.github/workflows/linux.yml) tests them on x86-64 and ARM64. Publishing a GitHub release whose tag matches the reader version (`v` followed by the version) attaches both formats and their checksums after the tests pass.

## Read on another device

The server listens on `127.0.0.1:4288` by default. For another device, use a private connection such as an SSH tunnel or a trusted HTTPS proxy. Set `READER_SERVER` to the server URL when you start the reader. Don't expose the HTTP API to the public internet.

Pair only devices you trust. Rellure uses iroh discovery and relays so paired devices can share your place even when the server is offline. If you add a second server, start with an empty library. Servers copy the original files, not just the covers.

Panel detection is optional and off by default. The standard build doesn't include a narration model.

<sub>Rellure takes its name from <i>reliure</i>, French for bookbinding. The comic in the pictures was drawn for this page.</sub>
