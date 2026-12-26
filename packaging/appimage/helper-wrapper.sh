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
# WPE keeps its page processes in a sandbox made by bubblewrap and xdg-dbus-proxy, which the image does not carry. Without
# them, or where the system forbids bubblewrap (Ubuntu may), WPE aborts; the pages are only Blizzard's own, so run unsandboxed then.
if [ ! -x /usr/bin/xdg-dbus-proxy ] || ! /usr/bin/bwrap --unshare-pid --ro-bind / / --proc /proc /bin/sh -c : 2>/dev/null; then
    export WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1
fi
exec "$APPDIR/usr/libexec/bnet-client/@NAME@" "$@"
