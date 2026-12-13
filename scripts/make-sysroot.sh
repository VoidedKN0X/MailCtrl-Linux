#!/bin/sh
# Build an Alpine aarch64 sysroot (the phone's libraries and headers) for
# cross-compiling MailCtrl for Linux phones. No root, no qemu, no device:
# downloads apk-tools-static and the Alpine keys, then installs signed
# packages into a plain folder.
#   scripts/make-sysroot.sh [dir]   # default ~/.cache/chatctrl-linux/sysroot-aarch64
set -eu
SYSROOT="${1:-$HOME/.cache/chatctrl-linux/sysroot-aarch64}"
MIRROR="${MIRROR:-https://dl-cdn.alpinelinux.org/alpine/edge}"
PKGS="musl-dev gcc linux-headers gtk4.0-dev libadwaita-dev libshumate-dev gstreamer-dev gst-plugins-base-dev libsecret-dev sqlite-dev openssl-dev qt6-qtbase-dev qt6-qtwebengine-dev libstdc++-dev"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
fetch_pkg() {
    file=$(curl -fsSL "$MIRROR/$1/x86_64/" | grep -o "href=\"$2-[0-9][^\"]*\.apk\"" | head -n1 | cut -d'"' -f2)
    [ -n "$file" ] || { echo "cannot find $2" >&2; exit 1; }
    curl -fsSL -o "$work/$file" "$MIRROR/$1/x86_64/$file"; echo "$work/$file"
}
tar -xzf "$(fetch_pkg main apk-tools-static)" -C "$work" sbin/apk.static 2>/dev/null
tar -xzf "$(fetch_pkg main alpine-keys)" -C "$work" usr/share/apk/keys 2>/dev/null
mkdir -p "$SYSROOT"
"$work/sbin/apk.static" --arch aarch64 --root "$SYSROOT" --initdb --no-scripts --no-cache \
    --usermode --keys-dir "$work/usr/share/apk/keys/aarch64" \
    -X "$MIRROR/main" -X "$MIRROR/community" add --upgrade $PKGS
echo "sysroot ready: $SYSROOT"
