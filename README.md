# MailCtrl for Linux phones

[![Tests](https://github.com/VoidedKN0X/MailCtrl-Linux/actions/workflows/ci.yml/badge.svg?branch=main&event=push)](https://github.com/VoidedKN0X/MailCtrl-Linux/actions/workflows/ci.yml) [![Latest release](https://img.shields.io/github/v/release/VoidedKN0X/MailCtrl-Linux?label=release)](https://github.com/VoidedKN0X/MailCtrl-Linux/releases/latest) [![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)

A native GTK4/libadwaita version of [MailCtrl](https://github.com/VoidedKN0X/MailCtrl), the
private, Google-free email app, for Linux phones (postmarketOS/Alpine, Phosh). Written in Rust,
talking straight to your own mail servers over IMAP and SMTP, with the Ctrl series look of the
Android app. No Android runtime, no emulation, and no web browser engine: HTML mail is turned into
native GTK text.

## Screenshots

<p><img src="data/screenshots/1-inbox.png" width="200" alt="The inbox"> <img src="data/screenshots/2-message.png" width="200" alt="Reading a message"> <img src="data/screenshots/3-folders.png" width="200" alt="Folders"></p>

## Features

Everything MailCtrl for Android does, on a Linux phone:

- **Several accounts**, each with its own name, colour, signature and notifications, and
  **identities and aliases** to send from, each with its own name and signature
- **All inboxes**: every account's inbox together, newest first, tagged with the account's name
  and colour, or one account at a time; each account chooses whether it's in it
- **All your folders** with unread counts; Sent, Drafts, Archive, Junk and Trash are found by
  themselves (special-use folders or their usual names)
- **Conversations**: a message and its answers show as one row; tap it to see them all
- **Read mail safely**: HTML messages are shown without scripts, styles that could hide things,
  forms or frames; links show where they really go and ask before opening your browser; pictures
  from the internet stay blocked until you tap **Load** or **Always from this sender** (Settings ›
  Reading shows and edits that list, or **Always load** for all mail); pictures sent inside the
  message always show
- **Dark messages**: HTML mail follows the dark theme, with **Show original colours** per message
- **Plain-text messages** with tappable links and addresses, and **Unsubscribe** when a newsletter
  offers it
- **Write, reply, reply all and forward**, with Cc and Bcc, attachments (from the file chooser or
  files opened with MailCtrl), the original attachments when forwarding, **recipient suggestions**
  from the addresses you've mailed before (and from the phone's address book, if you switch that on),
  and Ctrl+Enter to send
- **Drafts** kept on the phone, encrypted, while you type, with copies of their attachments, so a message you started is never lost
- **Works without a connection**: archive, delete, move, flag or read messages, and the server gets
  it as soon as there is a connection
- **Filters on your mail server** (ManageSieve): rules picked from choices that sort, mark or forward
  new mail also when your phone is off, an **answer while you're away**, and the scripts another
  program made there
- **Send later** at a time you pick, **Undo send** for 5 to 30 seconds, and **Snooze** a message
  until later, all done on the phone (see below)
- **Attachments**: open them with another app, or save them wherever you like
- **Archive, delete, flag, mark read or unread, move and junk** messages; select several with a
  long press; **swipe actions** you choose for left and right, with **Undo** for archive and delete;
  mark a whole folder read, empty Junk and Trash
- **Search** in the inbox, Sent, Archive or every folder: what's on the phone shows at once, also
  without a connection (senders, subjects, and the text of kept messages), then the server is asked
- **New-mail notifications** with **Mark as read** and **Delete**, from MailCtrl's own background
  checks (every 15 minutes to 3 hours), **instantly with ntfy**, or instantly over an **open
  connection (IMAP IDLE)**; **Notification content** picks sender and subject, sender only or just
  "New mail"
- **OpenPGP built in** (rPGP): read and send encrypted and signed PGP/MIME (and inline) mail, make
  (Curve25519 or RSA 4096) or import keys, contacts' keys from files, attachments or Autocrypt,
  **Look up** a missing key through the recipient's domain (WKD), the subject encrypted too
  (protected headers), Autocrypt **Send my key** per account, and the passphrase remembered in
  memory for a time you choose
- **S/MIME too**: import your certificate from a .p12/.pfx file, read, check and send S/MIME signed
  and encrypted mail (SHA-256, AES-256 and AES-GCM, RSA and elliptic-curve certificates), keep contacts' certificates from their signed mail or
  import .cer/.crt/.pem files; signatures are checked against the phone's certificate authorities
- **Any IMAP provider**: known addresses only need a password (with a **Make an app password**
  button for Gmail, Yahoo and iCloud), anything else takes a server address; **Proton Mail**
  through hydroxide or Proton Mail Bridge; SSL/TLS, STARTTLS (required, never optional) or none for
  your own network; COMPRESS=DEFLATE when the server offers it; a connection **speed test**
- **Self-signed certificates** you choose to trust, matched by their exact SHA-256 fingerprint
- **Fast lists**: the message list is kept on the phone (senders, recipients and subjects
  encrypted) and refreshed by fetching only what changed; the newest 50 messages of a folder are
  **downloaded ahead and kept encrypted** (up to 300 MB, oldest-opened go first), or only in memory
  when you turn **Keep messages on this phone** off
- **mailto: links** open the composer (MailCtrl registers as a mail handler), and **Write** is a
  launcher action
- **Back up and restore** settings and account details (never passwords) in the Android app's file
  format
- **App lock** with its own PIN (600,000 rounds of PBKDF2), fingerprint unlock through fprintd, a
  wait after wrong PINs that survives restarts, **Lock again** after 0 to 60 minutes away or only
  at restart, drafts encrypted with the PIN while locked, passwords sealed with it too while
  notifications are off, and **Forgot PIN?** (asks for your phone's password, deletes everything
  MailCtrl keeps on the phone, then turns the lock off; your mail on the server stays)
- The **Ctrl Tonal** look of MailCtrl for Android: every screen built from deep tones of one
  colour family (soft light ones in light mode), worked out from the phone's accent colour with
  **Colour from wallpaper** (on by default) or from MailCtrl's own indigo; cards and settings groups
  as solid 28px blocks, row icons in small tiles, accent switches that tick, the unread count in a
  glowing ring on the Inbox, the "MailCtrl" wordmark, square back buttons, and a floating pill tab
  bar that blurs what scrolls under it (solid with **Reduce transparency**). System, Light, Dark and Black themes,
  system fonts only, and English, Dutch, French and German following the phone's language
- **Short vibrations** when you switch tabs, flip a switch or type your PIN; a firmer one when you
  hold a message, when a swipe on one does its action, and after a wrong PIN. They follow the
  phone's own feedback setting (feedbackd): on silent nothing vibrates. The app has no switch of its
  own for them.
- Easter egg: an empty inbox is **Inbox zero**, with a small bobbing island

### Send later, Undo send and Snooze

Mail servers have no standard way to do these, so MailCtrl does them on the phone. A message sent
later is put together at once (signed or encrypted then) and kept encrypted until it's due;
MailCtrl sends it while it runs, also with its window closed (it keeps running in the background
and starts at login while something is waiting). Profile picture › **Scheduled and snoozed** lists
them: send now, cancel (it becomes a draft again), or show a snoozed message again now. Snoozing
only hides a message on this phone; nothing changes on the server.

### Notifications and ntfy

Turn on notifications under profile picture › **Notifications**. MailCtrl then keeps running in
the background (and starts at login) to check your inboxes. With [NtfyCtrl](https://github.com/VoidedKN0X/NtfyCtrl-Linux) installed and switched on, MailCtrl doesn't keep running for this: NtfyCtrl's small service wakes it for each push or check. It then only keeps running for the open connection below, and while a message waits to be sent later or is snoozed. For instant notifications:

- **Instant with an open connection** keeps one IMAP IDLE connection to each notifying account's
  inbox open; the server says so the moment mail arrives. It uses more battery.
- **Instant with ntfy**: enter your ntfy server (or `https://ntfy.sh`) and copy the **push
  address**. MailCtrl subscribes to it itself. Have something that watches your mailbox post to
  that address when mail arrives, for example [goimapnotify](https://gitlab.com/shackra/goimapnotify):

  ```yaml
  configurations:
    - host: 127.0.0.1
      port: 1143
      tls: false
      username: you@proton.me
      password: your-bridge-password
      boxes:
        - mailbox: INBOX
          onNewMail: 'curl -s -d wake https://ntfy.example.org/upYourTopic'
  ```

A wake-up carries no mail: MailCtrl ignores what's in it and checks your servers itself.
Notification buttons carry a secret, so other programs can't use them to touch your mail.

## Install on your phone (postmarketOS / Alpine, aarch64)

**With apk (recommended).** Add the [Ctrl apk repository](https://github.com/VoidedKN0X/ctrl-apk) to the phone once (three commands, in its README), then:

```sh
sudo apk add mailctrl
```

It installs in `/usr` with everything it needs, and updates with the rest of the system (`sudo apk upgrade`, or GNOME Software's updates).

**Or by hand, from a release:**

Download `MailCtrl-Linux-<version>-aarch64-alpine.tar.gz` from the
[latest release](https://github.com/VoidedKN0X/MailCtrl-Linux/releases/latest), then on the phone:

```sh
sudo apk add gtk4.0 libadwaita gnome-keyring
tar xzf MailCtrl-Linux-*-aarch64-alpine.tar.gz && cd MailCtrl-Linux-*-aarch64-alpine
sh install.sh
```

Open MailCtrl, type your address and password and tap **Sign in**. MailCtrl checks both servers
before saving anything. For addresses it knows that's all; for others it guesses the servers
(`imap.` and `smtp.` plus your domain) or shows the server settings to fill in. OpenSSL's
`libssl3`/`libcrypto3` are already on every Alpine system.

## Built by GitHub

**Built by GitHub, not on a personal computer.** Releases are built by [GitHub Actions](.github/workflows/ci.yml)
from the code in this repository, natively on aarch64 in Alpine edge, after the tests pass; the job that
builds has no secrets and the job that publishes runs none of the app's code.

**Check a download.** Compare `sha256sum MailCtrl-Linux-<version>-aarch64-alpine.tar.gz` with the SHA-256 in
the release notes, and check where it was built with the [GitHub CLI](https://cli.github.com/):
`gh attestation verify MailCtrl-Linux-<version>-aarch64-alpine.tar.gz -R VoidedKN0X/MailCtrl-Linux --signer-workflow VoidedKN0X/ctrl-apk/.github/workflows/app-release.yml`
(the release workflow is shared by all Ctrl apps and lives in the Ctrl apk repository).

## Privacy

MailCtrl has no server of its own and no analytics. It only talks to:

- **the mail servers of your accounts** (IMAP and SMTP)
- **the websites whose pictures a message shows**, only when you load its pictures or chose to always
  load them
- **a recipient's mail domain**, only when you tap to look up their OpenPGP key
- **your ntfy server**, only when you turn on push

The links on the You page and the links you tap open in your browser.

## Security

Found a security problem? Please don't open a public issue: [report it privately](https://github.com/VoidedKN0X/MailCtrl-Linux/security/advisories/new). [SECURITY.md](SECURITY.md) says what counts, which versions get fixes and how releases are built and protected.

## Not possible on Phosh

**Hide in screenshots** and **Hide in recent apps** (apps can't hide
themselves from screenshots or the app switcher there; the switches are kept for settings files),
the Android battery-optimisation row (Linux has no per-app battery limits), the "Waiting for new
mail" foreground-service notification (not needed: MailCtrl just keeps running in the
background), **Share to MailCtrl** from other apps' share sheets (Phosh has none: open a file with
MailCtrl or attach it in the composer, and attachments are opened with "Open with" instead of
shared), hiding notification text on the lock screen (Phosh's own setting), keeping other windows
from drawing over the PIN pad (Wayland doesn't allow that anyway), and the Android Keystore (passwords and the data key live in the keyring,
gnome-keyring, instead). HTML mail is shown without a web engine, so it keeps its text, links,
lists, quotes, tables, headings, colours and pictures, but not exact CSS layout such as columns
side by side. JPEG XL pictures and drawings (SVG) in a message aren't shown: a damaged one, or one made for
it, would keep the phone busy. The app icon is the Android one on its own tile (Phosh has no themed,
monochrome icons). Very old .p12 files encrypted with RC2 need OpenSSL's legacy provider.

## Build

Building from source, the tests and the test hooks: see [DEVELOPMENT.md](DEVELOPMENT.md).

License: GPL-3.0-only, like MailCtrl.

## Support the project

MailCtrl is free and open source. If it's useful to you, you can support development on [GitHub Sponsors](https://github.com/sponsors/VoidedKN0X). Bugs and ideas are welcome in the [issue tracker](https://github.com/VoidedKN0X/MailCtrl-Linux/issues). Starring the repo helps too.

## The Ctrl series

Native apps for self-hosted services and everyday tools, all with the same design. Most of them exist for Android and for Linux phones (postmarketOS / Phosh). The Android apps install from their Releases page or the [CtrlF-Droid](https://github.com/VoidedKN0X/CtrlF-Droid) F-Droid repo, the Linux apps with apk from the [Ctrl apk repository](https://github.com/VoidedKN0X/ctrl-apk).

| App | What it's for | Android | Linux |
| --- | --- | --- | --- |
| AdCtrl | Control your AdGuard Home DNS server | [AdCtrl](https://github.com/VoidedKN0X/AdCtrl) | [AdCtrl-Linux](https://github.com/VoidedKN0X/AdCtrl-Linux) |
| ArrCtrl | Radarr, Sonarr, Prowlarr, Bazarr, qBittorrent, autobrr and Cleanuparr in one app | [ArrCtrl](https://github.com/VoidedKN0X/ArrCtrl) | [ArrCtrl-Linux](https://github.com/VoidedKN0X/ArrCtrl-Linux) |
| AskCtrl | Chat with Claude, OpenAI and your own AI servers, with your own keys | [AskCtrl](https://github.com/VoidedKN0X/AskCtrl) | [AskCtrl-Linux](https://github.com/VoidedKN0X/AskCtrl-Linux) |
| AuthCtrl | Offline two-factor authenticator with an encrypted vault | [AuthCtrl](https://github.com/VoidedKN0X/AuthCtrl) | [AuthCtrl-Linux](https://github.com/VoidedKN0X/AuthCtrl-Linux) |
| BeamCtrl | TV remote for phones with an IR blaster | [BeamCtrl](https://github.com/VoidedKN0X/BeamCtrl) | – |
| BinCtrl | Waste collection calendar for Belgium, with reminders | [BinCtrl](https://github.com/VoidedKN0X/BinCtrl) | [BinCtrl-Linux](https://github.com/VoidedKN0X/BinCtrl-Linux) |
| CallCtrl | Phone app: dialer, call history and in-call screen | [CallCtrl](https://github.com/VoidedKN0X/CallCtrl) | – |
| CameraCtrl | Private camera with RAW (DNG) on every lens | [CameraCtrl](https://github.com/VoidedKN0X/CameraCtrl) | [CameraCtrl-Linux](https://github.com/VoidedKN0X/CameraCtrl-Linux) |
| ChatCtrl | Matrix chat client for matrix.org and self-hosted Synapse | [ChatCtrl](https://github.com/VoidedKN0X/ChatCtrl) | [ChatCtrl-Linux](https://github.com/VoidedKN0X/ChatCtrl-Linux) |
| ClockCtrl | Alarms, timers, stopwatch and world clock | [ClockCtrl](https://github.com/VoidedKN0X/ClockCtrl) | [ClockCtrl-Linux](https://github.com/VoidedKN0X/ClockCtrl-Linux) |
| ContactCtrl | Contacts: browse, edit, import and export | [ContactCtrl](https://github.com/VoidedKN0X/ContactCtrl) | – |
| CordCtrl | Unofficial, native Discord client | [CordCtrl](https://github.com/VoidedKN0X/CordCtrl) | [CordCtrl-Linux](https://github.com/VoidedKN0X/CordCtrl-Linux) |
| CraftyCtrl | Manage Minecraft servers on Crafty Controller | [CraftyCtrl](https://github.com/VoidedKN0X/CraftyCtrl) | [CraftyCtrl-Linux](https://github.com/VoidedKN0X/CraftyCtrl-Linux) |
| DateCtrl | Calendar for the calendars on your phone and your accounts | [DateCtrl](https://github.com/VoidedKN0X/DateCtrl) | [DateCtrl-Linux](https://github.com/VoidedKN0X/DateCtrl-Linux) |
| DiagCtrl | Offline phone tests and reports | [DiagCtrl](https://github.com/VoidedKN0X/DiagCtrl) | – |
| DocCtrl | Private, offline viewer for PDFs, e-books and comics | [DocCtrl](https://github.com/VoidedKN0X/DocCtrl) | [DocCtrl-Linux](https://github.com/VoidedKN0X/DocCtrl-Linux) |
| FilesCtrl | File manager with NFS, SMB, SFTP, FTP and WebDAV | [FilesCtrl](https://github.com/VoidedKN0X/FilesCtrl) | [FilesCtrl-Linux](https://github.com/VoidedKN0X/FilesCtrl-Linux) |
| FluxCtrl | Native Fluxer chat client with voice and video calls | [FluxCtrl](https://github.com/VoidedKN0X/FluxCtrl) | [FluxCtrl-Linux](https://github.com/VoidedKN0X/FluxCtrl-Linux) |
| FrigateCtrl | Watch and review your Frigate NVR cameras | [FrigateCtrl](https://github.com/VoidedKN0X/FrigateCtrl) | [FrigateCtrl-Linux](https://github.com/VoidedKN0X/FrigateCtrl-Linux) |
| GalleryCtrl | Private, offline gallery with an encrypted vault | [GalleryCtrl](https://github.com/VoidedKN0X/GalleryCtrl) | [GalleryCtrl-Linux](https://github.com/VoidedKN0X/GalleryCtrl-Linux) |
| HomeCtrl | Native app for your Home Assistant | [HomeCtrl](https://github.com/VoidedKN0X/HomeCtrl) | [HomeCtrl-Linux](https://github.com/VoidedKN0X/HomeCtrl-Linux) |
| ImmichCtrl | Photos and backup for your Immich server | [ImmichCtrl](https://github.com/VoidedKN0X/ImmichCtrl) | [ImmichCtrl-Linux](https://github.com/VoidedKN0X/ImmichCtrl-Linux) |
| JellyCtrl | Movies, shows, music and Live TV from Jellyfin | [JellyCtrl](https://github.com/VoidedKN0X/JellyCtrl) | [JellyCtrl-Linux](https://github.com/VoidedKN0X/JellyCtrl-Linux) |
| LijnCtrl | Live De Lijn bus and tram departures | [LijnCtrl](https://github.com/VoidedKN0X/LijnCtrl) | [LijnCtrl-Linux](https://github.com/VoidedKN0X/LijnCtrl-Linux) |
| LinkCtrl | Connect your phone and computer (KDE Connect) | [LinkCtrl](https://github.com/VoidedKN0X/LinkCtrl) | [LinkCtrl-Linux](https://github.com/VoidedKN0X/LinkCtrl-Linux) |
| LumenCtrl | Private, offline photo and video editor | [LumenCtrl](https://github.com/VoidedKN0X/LumenCtrl) | [LumenCtrl-Linux](https://github.com/VoidedKN0X/LumenCtrl-Linux) |
| **MailCtrl** (this app) | Email for Gmail and Proton Mail | [MailCtrl](https://github.com/VoidedKN0X/MailCtrl) | [MailCtrl-Linux](https://github.com/VoidedKN0X/MailCtrl-Linux) |
| MapsCtrl | Private, offline maps and navigation | [MapsCtrl](https://github.com/VoidedKN0X/MapsCtrl) | [MapsCtrl-Linux](https://github.com/VoidedKN0X/MapsCtrl-Linux) |
| MemoCtrl | Notes on your Memos server | [MemoCtrl](https://github.com/VoidedKN0X/MemoCtrl) | [MemoCtrl-Linux](https://github.com/VoidedKN0X/MemoCtrl-Linux) |
| NaviCtrl | Music player for Navidrome servers | [NaviCtrl](https://github.com/VoidedKN0X/NaviCtrl) | [NaviCtrl-Linux](https://github.com/VoidedKN0X/NaviCtrl-Linux) |
| NtfyCtrl | Shared ntfy push service for the Ctrl apps, with topics and history | – | [NtfyCtrl-Linux](https://github.com/VoidedKN0X/NtfyCtrl-Linux) |
| PaperCtrl | Scan and browse documents on Paperless-ngx | [PaperCtrl](https://github.com/VoidedKN0X/PaperCtrl) | [PaperCtrl-Linux](https://github.com/VoidedKN0X/PaperCtrl-Linux) |
| PrintCtrl | Bambu Lab printers through Bambuddy, and Spoolman spools | [PrintCtrl](https://github.com/VoidedKN0X/PrintCtrl) | [PrintCtrl-Linux](https://github.com/VoidedKN0X/PrintCtrl-Linux) |
| ProxCtrl | Manage your Proxmox VE server | [ProxCtrl](https://github.com/VoidedKN0X/ProxCtrl) | [ProxCtrl-Linux](https://github.com/VoidedKN0X/ProxCtrl-Linux) |
| RecorderCtrl | Private, offline voice recorder | [RecorderCtrl](https://github.com/VoidedKN0X/RecorderCtrl) | [RecorderCtrl-Linux](https://github.com/VoidedKN0X/RecorderCtrl-Linux) |
| ReelCtrl | Video and music player for the files on your phone and network streams | [ReelCtrl](https://github.com/VoidedKN0X/ReelCtrl) | [ReelCtrl-Linux](https://github.com/VoidedKN0X/ReelCtrl-Linux) |
| RideCtrl | Offline maintenance, fuel and mod log for your vehicles | [RideCtrl](https://github.com/VoidedKN0X/RideCtrl) | [RideCtrl-Linux](https://github.com/VoidedKN0X/RideCtrl-Linux) |
| SeerrCtrl | Request movies and shows on Seerr / Jellyseerr | [SeerrCtrl](https://github.com/VoidedKN0X/SeerrCtrl) | [SeerrCtrl-Linux](https://github.com/VoidedKN0X/SeerrCtrl-Linux) |
| SendCtrl | Send files and text to nearby devices with LocalSend | [SendCtrl](https://github.com/VoidedKN0X/SendCtrl) | [SendCtrl-Linux](https://github.com/VoidedKN0X/SendCtrl-Linux) |
| ShutterCtrl | Remote control and photo transfer for Canon cameras | [ShutterCtrl](https://github.com/VoidedKN0X/ShutterCtrl) | – |
| SkyCtrl | Weather, air quality, pollen and warnings for your places | [SkyCtrl](https://github.com/VoidedKN0X/SkyCtrl) | [SkyCtrl-Linux](https://github.com/VoidedKN0X/SkyCtrl-Linux) |
| SoundCtrl | JBL headphones and speakers, without the account | [SoundCtrl](https://github.com/VoidedKN0X/SoundCtrl) | – |
| SumCtrl | Offline calculator, unit converter and work tools | [SumCtrl](https://github.com/VoidedKN0X/SumCtrl) | [SumCtrl-Linux](https://github.com/VoidedKN0X/SumCtrl-Linux) |
| SynapseCtrl | Administer your Matrix Synapse server | [SynapseCtrl](https://github.com/VoidedKN0X/SynapseCtrl) | [SynapseCtrl-Linux](https://github.com/VoidedKN0X/SynapseCtrl-Linux) |
| TalkCtrl | Cardo intercom settings, radio and updates | [TalkCtrl](https://github.com/VoidedKN0X/TalkCtrl) | – |
| TapoCtrl | Tapo plugs, bulbs and cameras on your home network | [TapoCtrl](https://github.com/VoidedKN0X/TapoCtrl) | [TapoCtrl-Linux](https://github.com/VoidedKN0X/TapoCtrl-Linux) |
| TextCtrl | Private SMS and MMS messaging | [TextCtrl](https://github.com/VoidedKN0X/TextCtrl) | – |
| TrueCtrl | Monitor and manage your TrueNAS server | [TrueCtrl](https://github.com/VoidedKN0X/TrueCtrl) | [TrueCtrl-Linux](https://github.com/VoidedKN0X/TrueCtrl-Linux) |
| TubeCtrl | YouTube without ads, with SponsorBlock, Return YouTube Dislike and DeArrow | [TubeCtrl](https://github.com/VoidedKN0X/TubeCtrl) | [TubeCtrl-Linux](https://github.com/VoidedKN0X/TubeCtrl-Linux) |
| VaultCtrl | Bitwarden and Vaultwarden password manager | [VaultCtrl](https://github.com/VoidedKN0X/VaultCtrl) | [VaultCtrl-Linux](https://github.com/VoidedKN0X/VaultCtrl-Linux) |
| WakeCtrl | Keep the screen awake, per app or while charging | [WakeCtrl](https://github.com/VoidedKN0X/WakeCtrl) | – |
| WrtCtrl | Manage your OpenWrt router | [WrtCtrl](https://github.com/VoidedKN0X/WrtCtrl) | [WrtCtrl-Linux](https://github.com/VoidedKN0X/WrtCtrl-Linux) |

## License

MailCtrl for Linux is free software under the GNU General Public License v3 (GPL-3.0-only). See [LICENSE](LICENSE).
