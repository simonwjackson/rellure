{ pkgs, reader, server }:

let
  arch = pkgs.stdenv.hostPlatform.uname.processor;
  id = "io.github.simonwjackson.Rellure";
  name = "Rellure-${reader.version}-${arch}";
  platform = {
    x86_64 = {
      loader = "/lib64/ld-linux-x86-64.so.2";
      sha256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d";
    };
    aarch64 = {
      loader = "/lib/ld-linux-aarch64.so.1";
      sha256 = "00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444";
    };
  }.${arch};
  runtime = pkgs.fetchurl {
    url = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-${arch}";
    inherit (platform) sha256;
  };
  robotoLicense = pkgs.fetchurl {
    url = "https://raw.githubusercontent.com/googlefonts/roboto-3-classic/v3.015/OFL.txt";
    sha256 = "061402327a96aadb0bfb694a960ed289ecd38d383e396243831ab81feb109c41";
  };
  literataLicense = pkgs.fetchurl {
    url = "https://raw.githubusercontent.com/googlefonts/literata/3.103/OFL.txt";
    sha256 = "8742963604cd89dc81437811a850018fc03b2bfad686d7422c8235967c87614e";
  };
  # The library the reader starts when it has no other, and the PDF tools
  # it runs. Their libraries are copied in; see packaging/bundle-libs.
  pdf = pkgs.poppler-utils;
  closure = pkgs.closureInfo { rootPaths = [ server pdf ]; };
  # Use the tested ELF, not the Nix wrapper. The distro or Flatpak runtime
  # supplies glibc, libgcc and the Wayland and graphics driver stack.
  payload = pkgs.runCommand "${name}-payload" {
    nativeBuildInputs = [ pkgs.patchelf pkgs.desktop-file-utils pkgs.librsvg pkgs.nukeReferences ];
    allowedReferences = [ ];
  } ''
    set -euo pipefail
    install -Dm755 ${reader}/bin/.reader-native-wrapped "$out/bin/rellure-bin"
    # Overwrite the string first: removing DT_RUNPATH alone leaves the
    # old Nix store paths in the ELF string table.
    patchelf --set-rpath "" "$out/bin/rellure-bin"
    patchelf --remove-rpath --set-interpreter ${platform.loader} "$out/bin/rellure-bin"
    test -z "$(patchelf --print-rpath "$out/bin/rellure-bin")"
    test "$(patchelf --print-interpreter "$out/bin/rellure-bin")" = ${platform.loader}
    install -m755 ${../packaging/rellure} "$out/bin/rellure"
    library="$out/lib/rellure"
    install -Dm755 ${server}/bin/.comics-server-wrapped "$library/comics-server"
    bash ${../packaging/bundle-libs} "$library" ${closure}/store-paths ${platform.loader}
    # The PDF tools bring their own glibc, run through its loader.
    install -Dm755 -t "$library/pdf" ${pdf}/bin/pdftoppm ${pdf}/bin/pdfinfo
    bash ${../packaging/bundle-libs} "$library/pdf" ${closure}/store-paths ${platform.loader} --own-libc
    install -m755 ${../packaging/pdf-tool} "$library/pdftoppm"
    install -m755 ${../packaging/pdf-tool} "$library/pdfinfo"
    install -m755 ${../packaging/comics-server} "$out/bin/comics-server"
    mkdir -p "$out/share/rellure/fonts" "$out/share/licenses/rellure"
    cp -L ${reader.fonts}/*.ttf "$out/share/rellure/fonts/"
    cp ${robotoLicense} "$out/share/licenses/rellure/Roboto-OFL.txt"
    cp ${literataLicense} "$out/share/licenses/rellure/Literata-OFL.txt"
    install -Dm644 ${../packaging/rellure.desktop} "$out/share/applications/${id}.desktop"
    desktop-file-validate "$out/share/applications/${id}.desktop"
    icons="$out/share/icons/hicolor/256x256/apps"
    mkdir -p "$icons"
    rsvg-convert ${../assets/mark.svg} -o "$icons/${id}.png"
  '';
in
{
  appimage = pkgs.runCommand "${name}-appimage" {
    nativeBuildInputs = [ pkgs.squashfsTools ];
  } ''
    set -euo pipefail
    mkdir -p AppDir/usr "$out"
    cp -r ${payload}/. AppDir/usr/
    ln -s usr/bin/rellure AppDir/AppRun
    ln -s usr/share/applications/${id}.desktop AppDir/${id}.desktop
    ln -s usr/share/icons/hicolor/256x256/apps/${id}.png AppDir/${id}.png
    ln -s ${id}.png AppDir/.DirIcon
    file="$out/${name}.AppImage"
    mksquashfs AppDir root.squashfs -noappend -all-root -no-xattrs -comp zstd \
      -processors "$NIX_BUILD_CORES"
    cat ${runtime} root.squashfs > "$file"
    chmod 755 "$file"
    "$file" --appimage-extract
    cmp squashfs-root/usr/bin/rellure-bin ${payload}/bin/rellure-bin
  '';

  flatpak = pkgs.runCommand "${name}-flatpak" {
    nativeBuildInputs = [ pkgs.flatpak pkgs.ostree ];
  } ''
    set -euo pipefail
    export HOME="$TMPDIR/home" XDG_RUNTIME_DIR="$TMPDIR/runtime"
    mkdir -m700 "$HOME" "$XDG_RUNTIME_DIR"
    mkdir -p build/files "$out"
    cp -r ${payload}/. build/files/
    chmod -R u+w build
    substitute ${../packaging/metadata} build/metadata --replace-fail '@ARCH@' '${arch}'
    flatpak build-finish --command=rellure --socket=wayland --device=dri --share=network build
    flatpak build-export --disable-sandbox repo build stable
    flatpak build-bundle --arch=${arch} --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
      repo "$out/${name}.flatpak" ${id} stable
    ostree init --repo=check-repo --mode=archive-z2
    flatpak build-import-bundle check-repo "$out/${name}.flatpak"
    ostree --repo=check-repo cat app/${id}/${arch}/stable /files/bin/rellure-bin | cmp - ${payload}/bin/rellure-bin
  '';
}
