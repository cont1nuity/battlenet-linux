#!/usr/bin/env bash
# Builds an x86_64 AppImage from the release binaries in target/release.
#
#   cargo build --release --locked --workspace
#   packaging/appimage/build.sh
#
# Run it on the oldest distribution you want the image to work on that has the libraries below (CI uses Arch, the only
# one with a WPE WebKit that has the platform API): the image carries GTK, WebKitGTK and WPE WebKit but uses the host's
# glibc and graphics drivers. Needs curl, patchelf, the GTK 3 / WebKitGTK 4.1 development packages (the login window) and
# WPE WebKit 2.54 or newer (the page view of shop, gifts and news).
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT=$PWD
VERSION=${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)}
OUT=${OUT:-$ROOT/dist}
TOOLS=$ROOT/build/tools
APPDIR=$ROOT/build/AppDir

mkdir -p "$TOOLS" "$OUT"
fetch() {
    [ -x "$TOOLS/$2" ] && return
    curl -fsSL "$1" -o "$TOOLS/$2.part"
    chmod +x "$TOOLS/$2.part"
    mv "$TOOLS/$2.part" "$TOOLS/$2"
}
fetch https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage linuxdeploy
fetch https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/master/linuxdeploy-plugin-gtk.sh linuxdeploy-plugin-gtk.sh
# Newer gdk-pixbuf (Arch) builds its loaders in and has no loader directory, which the plugin cannot copy: it gets an empty one.
sed -i 's|^copy_lib_tree "\$gdk_pixbuf_binarydir" "\$APPDIR/"$|if [ -d "$gdk_pixbuf_binarydir" ]; then copy_lib_tree "$gdk_pixbuf_binarydir" "$APPDIR/"; else mkdir -p "$APPDIR/${gdk_pixbuf_binarydir/$LD_GTK_LIBRARY_PATH//usr/lib}"; fi|' "$TOOLS/linuxdeploy-plugin-gtk.sh"
fetch https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage appimagetool

export PATH=$TOOLS:$PATH
export APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 DEPLOY_GTK_VERSION=3

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/libexec/bnet-client"

install -m755 target/release/bnet-client-gui target/release/bnet-client target/release/bnet-client-web target/release/bnet-client-login "$APPDIR/usr/bin/"
install -m755 packaging/appimage/AppRun "$APPDIR/AppRun"

# WebKit's own helper processes, copied to the same place relative to the AppDir as on the build machine.
webprocess=$({ find /usr/lib /usr/lib64 /usr/libexec -type f -name WebKitWebProcess -path '*webkit2gtk-4.1*' 2>/dev/null || true; } | head -n1)
[ -n "$webprocess" ] || { echo "WebKitWebProcess of webkit2gtk-4.1 not found" >&2; exit 1; }
webdir=$(dirname "$webprocess")
webrel=${webdir#/usr/}
mkdir -p "$APPDIR/usr/$webrel"
cp -a "$webdir"/. "$APPDIR/usr/$webrel/"
rm -rf "$APPDIR/usr/$webrel/MiniBrowser" "$APPDIR/usr/$webrel/jsc"

# The same for WPE WebKit, whose helper processes the page view starts. (Its library finds them by the same kind of
# baked-in path, made relative below.) The WPE helpers are kept apart from WebKitGTK's: the two have different names.
wpeprocess=$({ find /usr/lib /usr/lib64 /usr/libexec -type f -name WPEWebProcess 2>/dev/null || true; } | head -n1)
[ -n "$wpeprocess" ] || { echo "WPEWebProcess (wpewebkit) not found" >&2; exit 1; }
wpedir=$(dirname "$wpeprocess")
wperel=${wpedir#/usr/}
mkdir -p "$APPDIR/usr/$wperel"
cp -a "$wpedir"/. "$APPDIR/usr/$wperel/"
rm -rf "$APPDIR/usr/$wperel/MiniBrowser"

# glib-networking's TLS module: without it WebKit cannot open any https page ("TLS support is not available"). The
# GTK plugin only copies it on some distributions, so it is bundled here and found through GIO_EXTRA_MODULES.
giotls=$({ find /usr/lib /usr/lib64 -type f -name libgiognutls.so 2>/dev/null || true; } | head -n1)
[ -n "$giotls" ] || { echo "libgiognutls.so (glib-networking) not found" >&2; exit 1; }
mkdir -p "$APPDIR/usr/lib/gio/modules"
cp "$giotls" "$APPDIR/usr/lib/gio/modules/"

# Bundle the libraries the programs need. The WebKit helpers go through the same step as executables and are moved
# afterwards.
# SKIP_GTK_PLUGIN=1 leaves the GTK plugin out (a quick try of the script; the login window then runs on the host's GTK setup).
plugin=(--plugin gtk)
[ -n "${SKIP_GTK_PLUGIN:-}" ] && plugin=()
args=(--appdir "$APPDIR" "${plugin[@]}"
      --executable "$APPDIR/usr/bin/bnet-client-gui" --executable "$APPDIR/usr/bin/bnet-client"
      --executable "$APPDIR/usr/bin/bnet-client-web" --executable "$APPDIR/usr/bin/bnet-client-login"
      --library "$APPDIR/usr/lib/gio/modules/libgiognutls.so"
      --desktop-file packaging/linux/bnet-client.desktop --icon-file packaging/linux/bnet-client.svg)
for helper in "$APPDIR/usr/$webrel"/WebKit*Process "$APPDIR/usr/$wperel"/WPE*Process; do
    [ -x "$helper" ] && args+=(--executable "$helper")
done
linuxdeploy "${args[@]}"
# The module loads gnutls and friends from the image, not from the host.
patchelf --set-rpath "\$ORIGIN/../.." "$APPDIR/usr/lib/gio/modules/libgiognutls.so"

# The web helpers keep to themselves in libexec; the wrappers in usr/bin start them with GTK set up (see helper-wrapper.sh).
for name in bnet-client-web bnet-client-login; do
    mv "$APPDIR/usr/bin/$name" "$APPDIR/usr/libexec/bnet-client/$name"
    patchelf --set-rpath "\$ORIGIN/../../lib" "$APPDIR/usr/libexec/bnet-client/$name"
    sed "s/@NAME@/$name/" packaging/appimage/helper-wrapper.sh > "$APPDIR/usr/bin/$name"
    chmod +x "$APPDIR/usr/bin/$name"
done

# linuxdeploy copies executables into usr/bin; put the WebKit helpers back and point them at the bundled libraries.
for helper in "$APPDIR/usr/$webrel"/WebKit*Process "$APPDIR/usr/$wperel"/WPE*Process; do
    [ -f "$helper" ] || continue
    name=$(basename "$helper")
    rm -f "$APPDIR/usr/bin/$name"
    rel=$(realpath --relative-to="$(dirname "$helper")" "$APPDIR/usr/lib")
    patchelf --set-rpath "\$ORIGIN/$rel" "$helper"
done
for lib in "$APPDIR/usr/$webrel"/injected-bundle/*.so "$APPDIR/usr/$wperel"/injected-bundle/*.so; do
    [ -f "$lib" ] && patchelf --set-rpath "\$ORIGIN/$(realpath --relative-to="$(dirname "$lib")" "$APPDIR/usr/lib")" "$lib"
done

# libwebkit2gtk and libWPEWebKit find their helpers by an absolute /usr path baked in at build time. Make it relative
# ("/usr" and "././" are the same length) to the working directory, which the web helpers set to <AppDir>/usr on start.
for lib in "$APPDIR"/usr/lib/libwebkit2gtk-4.1.so*; do
    [ -f "$lib" ] && [ ! -L "$lib" ] && sed -i -e 's|/usr|././|g' "$lib"
done
# WPE also starts bwrap and xdg-dbus-proxy by a /usr path, which must stay: only its helper directory is made relative.
# Its sandbox mounts that directory under the same name, which fails inside the read-only /lib of a system without WPE: hence "wpe/".
mkdir -p "$APPDIR/usr/wpe/$(dirname "$wperel")"
ln -sr "$APPDIR/usr/$wperel" "$APPDIR/usr/wpe/$wperel"
for lib in "$APPDIR"/usr/lib/libWPEWebKit-2.0.so*; do
    [ -f "$lib" ] && [ ! -L "$lib" ] && sed -i -e 's|/usr\(/lib[^/]*/wpe-webkit-2.0\)|wpe/\1|g' "$lib"
done

# appimagetool wants a PNG icon in the top level of the AppDir (named like Icon= in the desktop file) and makes .DirIcon
# from it; linuxdeploy only put the SVG into usr/share/icons.
command -v rsvg-convert >/dev/null || { echo "rsvg-convert (librsvg) not found" >&2; exit 1; }
rsvg-convert -w 256 -h 256 packaging/linux/bnet-client.svg -o "$APPDIR/bnet-client.png"
mkdir -p "$APPDIR/usr/share/icons/hicolor/256x256/apps"
cp "$APPDIR/bnet-client.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/bnet-client.png"

appimagetool --no-appstream "$APPDIR" "$OUT/battlenet-linux-$VERSION-x86_64.AppImage"
echo "built $OUT/battlenet-linux-$VERSION-x86_64.AppImage"
