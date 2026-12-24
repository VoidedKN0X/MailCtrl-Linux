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

### Long runs and large text (test builds)

`MAILCTRL_TEST_SOAK=5` goes back to the first screen and opens the next screen every 5 s, round and round
(`MAILCTRL_TEST_SOAK_ONLY=a,b` only those steps; `blank` is a plain page to compare with), to watch memory,
threads and file descriptors over 10 minutes. `MAILCTRL_TEST_FONT=1.25` or `CTRL_FONT_SCALE=1.25` scales text
like the system's text size and prints `TEST overflow` lines for anything wider than the window.
`CTRL_TEST_RELEASE=1` reports whether closed screens are freed (release.rs; `=0` keeps their handlers).
`CTRL_BLUR_TRACK=0` makes the bar blur again on every change (blurbar.rs v5 trackers off).
Run these in a private headless phoc (WLR_BACKENDS=headless, temp HOME/XDG, private D-Bus, throwaway keyring).

### Tests against a mail server

`scripts/server-tests.sh [test]` runs MailCtrl's own mail code against a real server, in a home of its own. It needs
two made-up accounts and **empties both**, so never use yours. `src/mail/server_tests.rs` says at the top which
variables to set; the filter tests also need `MAILCTRL_SRV_SIEVE`, the server's ManageSieve port.

## Releases

Releases are built by GitHub Actions, not on the PC (`.github/workflows/ci.yml`): bump `version` in
`Cargo.toml`, write the release note as the commit message's body, push to main. The tests run first;
then `scripts/make-release.sh` builds the tarball natively on aarch64 in Alpine edge, and the release is
published with the tarball, its SHA-256 and a build attestation.
