<p align="center">
  <img src="assets/masthead.svg" width="100%" alt="Rellure. Pick up where you left off.">
</p>

<p align="center">A comic and EPUB reader for Linux on Wayland.</p>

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

---

Rellure serves books from your own folders. Once you pair your devices,
they can share your place even when the library server is offline.

## Use

With [Nix](https://nixos.org/download/) and flakes enabled, start the server:

```sh
mkdir -p ~/Comics ~/Books
nix run github:simonwjackson/rellure#comics-server -- \
  --root ~/Comics --epub-root ~/Books
```

In another terminal, start the reader:

```sh
nix run github:simonwjackson/rellure#reader-native
```

In a third terminal, enter the six-digit code from the reader in place of `482913`:

```sh
nix run github:simonwjackson/rellure#comics-server -- admit 482913
```

## Support

| | |
| --- | --- |
| ✅ | CBZ, CBR, PDF and DRM-free EPUB |
| ✅ | Offline reading and progress sync |
| ✅ | Linux on x86-64 and ARM64 |
| 🧪 | Panel detection (off by default) |
| 🧪 | Narration samples (with a speech model and mpv) |

## Docs

| | |
| --- | --- |
| [install](docs/install.md) | AppImage, Flatpak and Nix |
| [devices](docs/devices.md) | Pair another reader, keep a book offline or add a server |
| [build](docs/build.md) | Build the packages and publish a release |

## Notes

- The server listens on `127.0.0.1:4288`. Keep the HTTP API private.
- Rellure takes its name from *reliure*, French for bookbinding.
- The comic was drawn for this page.
