#!/bin/bash
# Usage: package.sh <folder with the release programs> <version> <output folder>
set -euo pipefail

programs=$1
version=$2
output=$(realpath "$3")
here=$(dirname "$(realpath "$0")")
root=$(realpath "$here/../..")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Unexpected version: $version" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
name="Chroma-Native-$version-linux-x64"
id=dev.bwmp.ChromaNative
files=$work/$name
app=$files/lib/chroma-native

# The recorder's tray menu opens the program named chroma in its own folder.
install -D -m 755 "$programs/chroma-native" "$app/chroma"
for program in chroma-service chroma-overlay chroma-ctl; do
    install -D -m 755 "$programs/$program" "$app/$program"
done
install -D -m 644 "$root/assets/chroma.png" "$app/chroma.png"
install -d "$files/bin"
ln -s ../lib/chroma-native/chroma "$files/bin/chroma-native"
install -D -m 644 "$here/$id.desktop" "$files/share/applications/$id.desktop"
install -D -m 644 "$here/$id.metainfo.xml" "$files/share/metainfo/$id.metainfo.xml"
install -D -m 644 "$root/assets/chroma.svg" "$files/share/icons/hicolor/scalable/apps/$id.svg"
install -D -m 644 "$root/assets/chroma.png" "$files/share/icons/hicolor/256x256/apps/$id.png"
install -d "$files/share/doc/chroma-native"
{
    cat "$root/LICENSE"
    printf '\n---\n\nThe icons of the drawing tools are from Lucide:\n\n'
    cat "$root/crates/native/src/gnome/lucide-license.txt"
} > "$files/share/doc/chroma-native/copyright"

tar --create --gzip --owner=0 --group=0 --sort=name --file "$output/$name.tar.gz" -C "$work" "$name"

package=$work/package
mkdir -p "$package/DEBIAN" "$work/debian"
cp -a "$files" "$package/usr"
# dpkg-shlibdeps only runs beside a source package.
printf 'Source: chroma-native\n\nPackage: chroma-native\nArchitecture: amd64\n' > "$work/debian/control"
libraries=$(cd "$work" && dpkg-shlibdeps -O package/usr/lib/chroma-native/chroma{,-service,-overlay,-ctl})
libraries=${libraries#shlibs:Depends=}
# Loaded or started while running, so they aren't found above.
plugins="gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav, gstreamer1.0-pulseaudio, gstreamer1.0-pipewire"
display="libx11-xcb1, libxkbcommon-x11-0"
programs_used="ffmpeg, libglib2.0-bin, pulseaudio-utils, xdg-utils, wl-clipboard | xclip"
cat > "$package/DEBIAN/control" <<CONTROL
Package: chroma-native
Version: $version
Architecture: amd64
Maintainer: bwmp
Installed-Size: $(du -sk "$package/usr" | cut -f1)
Depends: $libraries, $display, $plugins, $programs_used
Recommends: gnome-keyring | keepassxc, xdg-desktop-portal
Section: video
Priority: optional
Homepage: https://github.com/bwmp-dev/Chroma
Description: Record, trim and share clips and screenshots
 Chroma keeps the last moments of the screen ready to save as a clip. Clips
 can be trimmed, and screenshots drawn on, before they are shared.
CONTROL
dpkg-deb --root-owner-group --build "$package" "$output/$name.deb"
