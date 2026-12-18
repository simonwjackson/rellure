<p align="center">
  <img src="assets/masthead.svg" width="100%" alt="Rellure. Pick up where you left off.">
</p>

<p align="center">Read your comics and EPUBs on Linux.</p>

<p align="center">
  <a href="clients/native/Cargo.toml"><img src="assets/badge-version.svg" height="28" alt="Version 0.1.0"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-rust.svg" height="28" alt="Rust 2021 edition"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-slint.svg" height="28" alt="Slint 1.14.1"></a>
  <a href="clients/native/Cargo.toml"><img src="assets/badge-platform.svg" height="28" alt="Linux, Wayland"></a>
</p>

<p align="center">
  <img src="assets/1-comics.png" width="100%" alt="Read one panel at a time. The phone shows a full comic page. The tablet shows a close-up of the moth flying past a lighthouse.">
</p>
<p align="center">
  <img src="assets/2-books.png" width="100%" alt="The text fits your screen. The same chapter fills two columns on the tablet and one on the phone.">
</p>
<p align="center">
  <img src="assets/3-place.png" width="100%" alt="Your tablet picks up on page 4. A moth carries your place in Moth &amp; Lantern from your phone to your tablet.">
</p>
<p align="center">
  <img src="assets/4-places.png" width="100%" alt="Which page do you want to keep? The phone saved page 3 and the tablet saved page 5. Each has a Keep button.">
</p>

---

Point Rellure at the folders where you keep your books. Once you pair your
devices, they can sync your place even when your library server is offline.

## Use

To try Rellure on one computer, you’ll need a Linux desktop with Wayland
and [Nix](https://nixos.org/download/) with flakes enabled.

Start the server with your own folders or use `~/Comics` and `~/Books`:

```sh
mkdir -p ~/Comics ~/Books
nix run github:simonwjackson/rellure#comics-server -- \
  --root ~/Comics --epub-root ~/Books
```

Leave the server running and open the reader in a second terminal:

```sh
nix run github:simonwjackson/rellure#reader-native
```

In a third terminal, pair the reader with your server. Replace `482913`
with the six-digit code the reader shows you:

```sh
nix run github:simonwjackson/rellure#comics-server -- admit 482913
```

## Support

| Feature | What you can do |
| --- | --- |
| Formats | Open CBZ, CBR, PDF and DRM-free EPUB files. |
| Offline reading | Download a book and sync your place when you reconnect. |
| Linux | Run the reader on x86-64 or ARM64 with Wayland. |
| Panels (experimental) | Use `comics-server-panels` instead of `comics-server` to detect panels. |
| Narration (experimental) | Play a short sample with a speech model and mpv. |

## Docs

| Guide | What it covers |
| --- | --- |
| [Install](docs/install.md) | Run Rellure with Nix, AppImage or Flatpak. |
| [Devices](docs/devices.md) | Pair a reader, download a book or add a server. |
| [Build](docs/build.md) | Build the Linux packages and publish a release. |

## Notes

- The server listens on `127.0.0.1:4288`. Keep the HTTP API private.
- Rellure takes its name from *reliure*, French for bookbinding.
- The screenshots feature *Moth & Lantern*, an original comic for this README.
