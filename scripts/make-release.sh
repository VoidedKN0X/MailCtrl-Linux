#!/bin/sh
# Builds the phone release tarball: MailCtrl-Linux-<version>-aarch64-alpine.tar.gz
# (mailctrl, icon, desktop entry, install.sh).
set -eu
cd "$(dirname "$0")/.."
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
sh scripts/build-phone.sh --release
R=target/release-pkg/MailCtrl-Linux-$V-aarch64-alpine
rm -rf "$R"; mkdir -p "$R"
cp target/aarch64-unknown-linux-musl/release/mailctrl "$R/"
cp data/com.vknxworks.MailCtrl.desktop data/com.vknxworks.MailCtrl.metainfo.xml data/icons/com.vknxworks.MailCtrl.png LICENSE "$R/"
cat > "$R/install.sh" <<'INST'
#!/bin/sh
# Installs MailCtrl for the current user (no root). Run on the phone:  sh install.sh
# Needs: gtk4.0 libadwaita gnome-keyring
#   sudo apk add gtk4.0 libadwaita gnome-keyring
set -eu
cd "$(dirname "$0")"
mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
install -m 755 mailctrl ~/.local/bin/
sed "s#^Exec=mailctrl#Exec=$HOME/.local/bin/mailctrl#" com.vknxworks.MailCtrl.desktop > ~/.local/share/applications/com.vknxworks.MailCtrl.desktop
install -m 644 com.vknxworks.MailCtrl.png ~/.local/share/icons/hicolor/256x256/apps/
pkill -x mailctrl 2>/dev/null || true
echo "MailCtrl installed. Open it from the app grid."
INST
chmod +x "$R/install.sh"
tar -czf "$R.tar.gz" -C target/release-pkg "$(basename "$R")"
sha256sum "$R.tar.gz" | sed 's# .*/#  #' > "$R.tar.gz.sha256"
echo "$R.tar.gz"
