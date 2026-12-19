#!/bin/sh
# Starts a web helper with the GTK environment of the AppImage. Only the helpers get it, so games started from the
# launcher do not inherit the bundled GTK paths.
HERE="$(dirname "$(readlink -f "$0")")"
export APPDIR="${APPDIR:-$(readlink -f "$HERE/../..")}"
for hook in "$APPDIR"/apprun-hooks/*.sh; do
    [ -f "$hook" ] && . "$hook"
done
# WebKit's https support is a GIO module that has to come from the image, not the host.
export GIO_EXTRA_MODULES="$APPDIR/usr/lib/gio/modules"
exec "$APPDIR/usr/libexec/bnet-client/@NAME@" "$@"
