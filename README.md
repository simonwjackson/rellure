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

---

Rellure opens comics and books from your own folders and remembers where
you stop. One computer is all you need.

## Use

[Start your library](docs/install.md#start-your-library) with Nix, then
choose how to open the reader on the same computer.

| | |
| --- | --- |
| [AppImage](docs/install.md#appimage) | Run the reader from a single file. |
| [Flatpak](docs/install.md#flatpak) | Install the reader for your user account. |
| [Nix](docs/install.md#nix) | Run the reader directly from the flake. |

[Download the preview packages](docs/install.md#downloads) for Linux with
Wayland (x86-64 or ARM64).

## Support

| | |
| --- | --- |
| ✅ | Comics in CBZ, CBR and PDF |
| ✅ | DRM-free EPUBs with light and dark pages |
| ✅ | Offline reading |
| ✅ | Optional [sync between devices](docs/devices.md) |
| 🧪 | Panel detection with `comics-server-panels` |
| 🧪 | Narration samples with a speech model and mpv |

## Docs

| | |
| --- | --- |
| [install](docs/install.md) | Open your first book on one computer. |
| [devices](docs/devices.md) | Add another device if you want to sync your place or copy your books. |
| [build](docs/build.md) | Build the Linux packages from source. |

## Notes

- The local library listens on `127.0.0.1:4288`. Keep its HTTP API private.
- Rellure takes its name from *reliure*, French for bookbinding.
- The screenshots feature *Moth & Lantern*, an original comic for this README.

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
