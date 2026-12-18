# Add another device

You can [read on one computer](install.md) without adding any other devices. If you want to read elsewhere, you can link your devices. Rellure calls this a federation.

| Add | What it does |
| --- | --- |
| [Another reader](#pair-another-reader) | Syncs your place and keeps the books you choose for offline reading. |
| [Another library](#add-a-second-server) | Copies the original files so you can still get your books when the first computer is offline. |

## Pair another reader

Rellure looks for a library at `127.0.0.1:4288` before it starts its own. To use the library on your first computer from another device, forward that port over SSH. Replace `user@computer` with your SSH login:

```sh
ssh -N -L 127.0.0.1:4288:127.0.0.1:4288 user@computer
```

Leave the tunnel open and [open Rellure](install.md#get-rellure) on the new device. It uses the library through the tunnel instead of starting its own. If you already have a private HTTPS proxy, you can use it instead:

```sh
READER_SERVER=https://reader.example.org nix run github:simonwjackson/rellure#reader-native
```

Use the same address each time. Rellure keeps separate data for each server address. Don't expose the HTTP API to the public internet.

The new device shows a six-digit code. On the computer with your library, open **Devices** from **More** and select **Admit** beside the device with the same code.

If you run a library yourself, without the app, you can admit from a terminal instead. Replace `482913` with the code:

```sh
nix run github:simonwjackson/rellure#comics-server -- admit 482913
```

Only admit devices you trust. Paired devices use iroh discovery and relays to find each other. They can sync your place without going through the library server.

## Read offline

Hold a cover and turn on **Keep on this device**. Let the download finish before you disconnect.

If you read ahead on two devices while they're apart, Rellure shows both places when they reconnect. Select **Keep** beside the one you want.

## Add a second server

> [!WARNING]
> Start with an empty library on the second server. Servers copy the original files. Don't use this to merge two existing libraries.

Start the second server with its own empty folders. From that machine, use the first server's private URL to request pairing:

```sh
nix run github:simonwjackson/rellure#comics-server -- join https://reader.example.org
```

Admit the code on the first server. To check which devices are reachable, run:

```sh
nix run github:simonwjackson/rellure#comics-server -- members
```
