#!/bin/sh
# Cross-build MailCtrl for the phone (aarch64 Alpine/postmarketOS, musl).
#   scripts/build-phone.sh [cargo args...]   e.g. --release
set -eu
cd "$(dirname "$0")/.."
SR="${CHATCTRL_SYSROOT:-$HOME/.cache/chatctrl-linux/sysroot-aarch64}"
[ -d "$SR/usr/include/gtk-4.0" ] || { echo "no sysroot: run scripts/make-sysroot.sh" >&2; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR="$SR"
export PKG_CONFIG_LIBDIR="$SR/usr/lib/pkgconfig:$SR/usr/share/pkgconfig"
export CC_aarch64_unknown_linux_musl="$PWD/scripts/aarch64-cc"
export AR_aarch64_unknown_linux_musl=llvm-ar
export CFLAGS_aarch64_unknown_linux_musl="-O2"
exec nice -n 10 cargo build -j 6 --target aarch64-unknown-linux-musl "$@"
