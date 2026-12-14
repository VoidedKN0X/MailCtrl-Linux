# MailCtrl for Linux phones: development

## Build

```sh
scripts/make-sysroot.sh                          # once: the phone's libraries (Alpine aarch64)
scripts/build-phone.sh --release                 # cross-build for the phone
PHONE=user@172.16.42.1 scripts/install-phone.sh  # build and install into the phone's ~/.local
scripts/make-release.sh                          # the release tarball
cargo run                                        # run on this computer for testing
cargo test                                       # unit tests (MIME, OpenPGP, S/MIME, HTML, threads)
```

`MAILCTRL_TEST=1` runs a separate test instance (its own app ID and keyring items; point
`XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` at a temporary folder too). There, `MAILCTRL_TEST_FRAMES=12` scrolls the visible
tab for 4 s after 12 s and prints the frame times (`CTRL_BLUR=0` turns the tab bar's blur off,
`CTRL_BLUR_RADIUS=20` sets its radius).

Translations come from the Android app's strings: `python3 -I scripts/i18n.py table . <MailCtrl>/app/src/main/res`
(with `data/i18n/manual-*.json` for the Linux-only wording).

## Test builds

Everything above that reads `MAILCTRL_…` or `CTRL_BLUR…` variables (test instances, opening
screens, the frame test, filling in forms) only exists in builds with the `testhooks` cargo feature, which
is off by default and never used by `scripts/make-release.sh`:

```sh
scripts/build-phone.sh --release --features testhooks
cargo test --features testhooks
```

Release builds contain none of it (`strings mailctrl | grep -i MAILCTRL_` finds nothing).
