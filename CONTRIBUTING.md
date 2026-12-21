# Contributing to MailCtrl for Linux

Thanks for wanting to help. MailCtrl for Linux is maintained by one person, so small, focused changes are the easiest to review and get in.

## Bugs and ideas

- **A bug:** open a [bug report](https://github.com/VoidedKN0X/MailCtrl-Linux/issues/new/choose) with the app's version, your phone and the steps to see it.
- **An idea:** open a [feature request](https://github.com/VoidedKN0X/MailCtrl-Linux/issues/new/choose). For anything bigger than a small fix, please ask in an issue before you write the code, so no work is wasted.
- **Security problems don't go in a public issue or pull request.** Report them privately: [Report a vulnerability](https://github.com/VoidedKN0X/MailCtrl-Linux/security/advisories/new) (see [SECURITY.md](SECURITY.md)).

Issues and pull requests are public. Take server addresses, account names, tokens and anything else personal out of text, logs and screenshots first.

## Build and test

You need Rust (stable) and the GTK 4 and libadwaita development packages. [DEVELOPMENT.md](DEVELOPMENT.md) has the details, including the build for the phone (`scripts/build-phone.sh`).

```sh
git clone https://github.com/VoidedKN0X/MailCtrl-Linux.git
cd MailCtrl-Linux
cargo run     # run it on your computer
cargo test    # run the tests
```

Every pull request is tested by GitHub Actions the same way, natively on aarch64 in Alpine (what the phone runs). Please run `cargo test` yourself first.

## Style

- Rust with GTK 4 and libadwaita; match the code around your change and keep it small. New dependencies need a good reason: the apps are kept small on purpose.
- Text people see is written in plain English in the code and translated in `data/i18n/` (Dutch, French and German). A new or changed text needs its translations; [DEVELOPMENT.md](DEVELOPMENT.md) says how.
- Keep `Cargo.lock` in the commit when dependencies change: releases are built from the locked list.
- No test data that is real: no real server addresses, accounts, tokens, names or phone numbers in code, tests, screenshots or commit messages.

## Pull requests

- One change per pull request, with a short description of what it does and how you tested it.
- Say what people will notice, in one or two plain sentences: that becomes the release note.
- By sending a pull request you agree that your contribution is licensed under the project's licence, GPL-3.0-only (see [LICENSE](LICENSE)).

## Releases

Releases are not made by hand. When the version in `Cargo.toml` goes up on `main`, GitHub Actions builds the release after the tests pass, publishes it with a SHA-256 file and a signed build record (artifact attestation), and the [Ctrl apk repository](https://github.com/VoidedKN0X/ctrl-apk) packages it. So please **don't change the version in a pull request** and don't attach builds: the maintainer bumps the version when releasing.
