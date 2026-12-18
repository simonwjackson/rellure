# Devices

## Pair another reader

The reader looks for a server at `127.0.0.1:4288`. If the server runs on another machine, you can forward that port over SSH. Replace `user@server` with your SSH login:

```sh
ssh -N -L 127.0.0.1:4288:127.0.0.1:4288 user@server
```

Leave the tunnel open and start the [reader](install.md). If you already have a private HTTPS proxy, you can use it instead:

```sh
READER_SERVER=https://reader.example.org nix run github:simonwjackson/rellure#reader-native
```

Use the same address each time. Rellure keeps separate data for each server address. Don't expose the HTTP API to the public internet.

Check the six-digit code on the new device. On the server, replace `482913` with that code:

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
