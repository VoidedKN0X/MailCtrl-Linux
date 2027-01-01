# Changelog

What changed in each release of MailCtrl for Linux, newest first. Every release on the [Releases page](https://github.com/VoidedKN0X/MailCtrl-Linux/releases) has the same notes, with the download and its SHA-256.

This file follows the release list in the app's AppStream metadata (`data/com.vknxworks.MailCtrl.metainfo.xml`), which is what GNOME Software shows.

## v1.0.44 (2027-01-02)

**Fixed:** when "Send later" couldn't use a typed time, such as 71 as the hour, it went on with the time from before without a word. Now the field turns red, a line says that there is no such time, and OK waits until it is right.

**Fixed:** tapping the hour or the minute opens the on-screen keyboard. Any minute can be typed; "+" and "-" still go by five.

**Improved:** With the phone on its side and the keyboard open, a long title takes one line instead of two, and the field you type in stays in sight in a few more cases.

**Under the hood:** the libraries for the connection to the keyring are up to date.

## v1.0.43 (2027-01-01)

**Security update: one made-up mail could fill the phone's memory.** The library that reads mails (mail-parser) set no limit for the lines at the top of a mail. A mail of 25 MB with an endless list of recipients took over 1 GB of memory, and for that it only had to be in the folder you open. MailCtrl now uses version 1.0.6, which reads at most 1 MB of such lines for each part of a mail and leaves out the rest. We don't know of anyone this happened to.

**Also repaired:** the library for the phone's keyring (zbus) had flaws with which another program on the phone could cut MailCtrl off from the keyring or fill its memory.

Tested on a PC with the phone's system and a stand-in mail server: made-up mails of 25 and 60 MB, with an endless list of recipients and with millions of empty lines at the top, read by the old and the new version; 368 test mails, with attachments, HTML and many character sets, read exactly alike by both; "Forgot PIN?" with the keyring refused, closed, late and silent; 400 starts, half of them on one processor core and half of them with the app lock on. On a Fairphone 6: the update from 1.0.42 with a PIN, a wrong and the right PIN, and four locked starts. Not tried: a real mail server, and the big mails in the whole app.

## v1.0.42 (2027-01-01)

**Fixed:** **A time typed wrong is no longer taken as another one.** When you chose when a message is sent or comes back, letters, an emptied field, 24 hours or 60 minutes could become a time you hadn't typed. Now the time from before stays.

- Sizes have a decimal comma in Dutch, French and German.
- A file read at the very moment it is saved for the first time no longer counts as damaged.

Tested on a PC with the phone's system against a stand-in mail server: letters, an emptied field, 24, 60 and 7 typed, and a message planned for 07:30 kept with that time; all pages in German with large text; a missing and a damaged lock file. On a Fairphone 6: the update from 1.0.41 with a PIN, a wrong and the right PIN, and locking again. Not tried: a real mail server.

## v1.0.41 (2026-12-31)

**Fixed:** **An account keeps its own port when you edit it.** For an account with a port of its own (like 2525 or 25), opening its settings put the usual port of its encryption there instead, and saving then stored that one. If sending or receiving stopped after you had saved an account's settings, look at the ports once.

- Closing the window to choose or save a file no longer ends the app now and then (a fault in GTK's file window).

Tested on a PC with the phone's system against a stand-in mail server: an account edited with its port kept, a wrong port refused, an identity added, filters and an away message saved and read again, a key made and shown, a reply sent, drafts kept after ending the app. On a Fairphone 6: the update from 1.0.40 with a PIN, a wrong and the right PIN, and locking again.

## v1.0.40 (2026-12-30)

**Fixed: "Forgot PIN?" asks the keyring first.** When the phone's keyring stayed shut, what MailCtrl keeps on the phone could already be erased although the app lock stayed on. Now nothing is erased until the keyring is open.

Checked on a PC with the phone's system and made-up data: "Forgot PIN?" with the phone's question refused, the keyring's question closed, not answered, and answered after 25 seconds, and with the PIN typed in the meantime; the pages on a screen of 360 points, in German and French, also with large text. On a Fairphone 6: updated from the last version with an app PIN, a wrong and the right PIN, five starts. Not tried: a real finger on the screen.

## v1.0.39 (2026-12-30)

**Better with large text:** the names of empty fields are shorter and shown whole, with a line under them where that says more. The lists you choose from show every choice whole, and the encryption of a server stands under its name.

**Better with large text:** a sheet with buttons at the bottom is as high as what is in it.

Checked on a PC with the phone's system and made-up data: the pages in German and French with large text and long names; the keyring's password refused, "Tap to try again", the password, and the mail is there; the app lock turned on and off with both keyring services; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated from the last version with an app PIN, a wrong and the right PIN, five starts. Not tried: a real finger on the screen.

## v1.0.38 (2026-12-30)

**Fixed:** turning the app lock off could lose a draft that was saved at that very moment. It is now kept.

**Faster:** with a keyring that is still locked, the window shows after about 2.6 seconds. Before, it took about 5.6.

**Fixed:** a PIN typed while the phone asks for the keyring's password now says "Waiting for the keyring", and MailCtrl opens by itself after the answer.

**Better with large text:** page titles go on in a second or third line, and the names in the tab bar are shown whole.

Checked on a PC with the phone's system and made-up data: the keyring's password asked and answered late, also with a PIN typed in the meantime; the app lock turned off while a draft was saved again and again; the pages in German with large text and long names; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated from the last version with an app PIN, a wrong and the right PIN, five starts. Not tried: a real finger on the screen.

## v1.0.37 (2026-12-30)

**Fixed:** a damaged picture in a message could keep the phone busy until MailCtrl was closed, and the pictures in every message opened after it stayed empty. MailCtrl now leaves such a picture out. For the same reason it doesn't show JPEG XL pictures or drawings (SVG) in messages; you can still open them as attachments with another app.

**Fixed:** a picture in a message that says only its width or only its height, as in many newsletters, had a large empty space above and below it. It now keeps its shape.

**Fixed:** with the phone on its side, a wrong PIN typed on a keyboard moved the lock page to its end, and "Wrong PIN" was out of sight. It was also out of sight when you had scrolled down to the last digits: the page now goes back to its top after a wrong PIN.

Checked on a PC with the phone's system and a made-up mail server: messages with damaged pictures, with drawings made to keep a phone busy, and with ordinary JPEG, PNG and WebP pictures; a newsletter with pictures of all kinds of sizes at normal and large text; 18 pages in German and French with large text; the lock page on its side; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated over 1.0.36 with an app PIN, and "Forgot PIN?" refused and confirmed with a stand-in for the phone's question. Not tried: a real mail server, damaged pictures on the phone itself, the phone's own password question with a real password, and a real finger on the screen.

## v1.0.36 (2026-12-30)

**Fixed:** a folder with a long name shows its name beside the buttons, over two lines if needed. Before, it lay under the buttons.

Checked on a PC with the phone's system and a made-up mail server: folders with long names at normal and large text, with every button at the top tapped, with messages selected and with a folder renamed; "Forgot PIN?" refused and confirmed; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated over 1.0.35 with an app PIN, a folder with a long name at normal and large text, and "Forgot PIN?" refused and confirmed with a stand-in for the phone's question. Not tried: a real mail server, the phone's own password question with a real password, and a real finger on the screen.

## v1.0.35 (2026-12-30)

**Changed:** "Forgot PIN?" on the lock screen asks for your phone's password before it deletes anything. A wrong password, or closing the question, deletes nothing.

**Fixed:** with a keyboard, Enter on the PIN page always gives the PIN. Before, it could press a number button instead.

**Fixed:** with large text, page titles and headings go over two lines, and the buttons under a message are no longer cut off. The date goes under the sender, so more of the name fits. The flag and archive symbols are as large as the bin beside them.

Checked on a PC with the phone's system and a made-up mail server: "Forgot PIN?" with a wrong and a closed question, with a fingerprint during the question, and with two taps at once (nothing was deleted each time), and confirmed (the account, the messages on the phone and the keys were gone); messages, senders, folders and attachments with very long names; all pages at large text in German and French; 200 starts one after another, half of them with the app lock on. On a Fairphone 6: updated over 1.0.34 with an app PIN, and "Forgot PIN?" refused and confirmed with a stand-in for the phone's question. Not tried: a real mail server, the phone's own password question with a real password, and a real finger on the screen.

## v1.0.34 (2026-12-29)

**Fixed: a tap in a long message no longer makes the page jump, and a link asks about the right address.** In a message longer than the screen, the first tap could jump to its end, and the question "Open this link?" could then name another link than the one you tapped. A page also scrolls when your finger starts on the text of a message or on a long list of recipients; before, it stood still and marked the text. After you close a selection the list stays where you were. Swiping back from the edge works inside a folder, and a tap beside the tabs at the bottom reaches the message under it. The field you type in stays in sight when the window is low or the text is large, also in the filters. Pictures in a message follow the width when the window is turned. Tested on a PC with the phone's system, a simulated finger and a made-up mail server: all of this, making a filter and an answer while away, and 100 starts in a row. On a Fairphone 6: the update from 1.0.33 with a PIN and mail from before, a wrong PIN refused, selecting, opening and tapping a message, locking and unlocking. Not tried: a real mail server, a real finger on the phone, and turning the phone itself.

## v1.0.33 (2026-12-28)

**Fixed: the end of a long message stays in sight after you turned the phone.** When you wrote a message and turned the phone sideways and back, its last lines could be gone from the screen. The same for your signature and for the text of a filter. In large text the answers of a question, such as "Delete for good", are whole. The app lock's PIN is kept more carefully: when the phone's storage is full or its keyring doesn't take a new PIN, MailCtrl says so and your old PIN keeps working, and your PIN and accounts stay when the phone's keyring service, gnome-keyring, is replaced by its successor oo7. A rare case in which the app wouldn't have opened is gone; it was found in another Ctrl app and never seen in MailCtrl. Tested on a PC with the phone's system and a made-up mail server: all of this, a full storage, "Forgot PIN?" and 100 starts in a row. On a Fairphone 6: the update from 1.0.32 with a PIN and mail from before. Not tried: a real mail server, a real finger, and turning the phone itself.

## v1.0.32 (2026-12-28)

**Better: the button "Undo" after archiving or deleting is whole, also with large text.** With large text it stands under the message; before, it could be shortened. What it does is the same: the message only moves on the server once the bar is gone. Tried on a PC with the phone's system and on a Fairphone 6, with a stand-in mail server; not with a real one or a real finger.

## v1.0.31 (2026-12-27)

**Fixed:** A password that your mail server refused is no longer sent again by itself, also not by the checks in the background: you are told once, and opening the app, pulling down to refresh or sending a message sends it once more. Before, it went out again at every check, and two connections at once could send it twice, which can block your address or account. "Try later" from the server doesn't count as a refusal. A damaged saved password is named as such. The day for "Send later" and "Snooze" is picked in a new calendar. When the app locks while you are changing your PIN and a finger opens it again, the current PIN is asked first once more; before, a new PIN could be set without it. When the app lock comes on while Settings checks your PIN, that page asks for it again after you unlock. Unlocking with your fingerprint: the app asks for your finger on every lock while it is in front, stops asking when you leave it, and tries once more when another program has the reader. When you leave Settings while it asks for your finger to turn this on, it stays off. Before, the reader could stay busy after you left, so that nothing else could use it (found by reading the code). After this update the app asks for your PIN once before your fingerprint opens it again, and a finger that is added to the phone later opens it only after your PIN and turning this on again. A picture in a message that has very many pixels no longer takes all of the memory, which could end the app: it isn't shown, and stays in the list of attachments. Drawings (SVG) in a message are treated the same way. Several large photos in a message are decoded one after another. The delete key of the PIN page has a name for screen readers. The dots of a long PIN fit on the screen with very large text too. Short messages at the bottom are no longer broken inside a word, and long ones stay inside their frame. With very large text, pages are no longer wider than the screen. Checked with a stand-in mail server on a Fairphone 6 and on a PC with the phone's system; the very large pictures only on the PC, and the fingerprint only with a stand-in reader, not with a real finger.

## v1.0.30 (2026-12-26)

**Fixed:** When the app lock came on while "Turn off app lock" was still waiting for this phone's keyring, no PIN opened MailCtrl any more and only "Forgot PIN?" was left (seen with 1.0.29); now the lock stays on and your PIN opens it. Turning on "Unlock with fingerprint" asks for your PIN first. Leaving the PIN page in Settings while the PIN is being checked no longer turns anything on or off afterwards. A message you deleted or moved no longer stays out of sight when your mail server keeps answering incompletely: after three tries on three occasions it comes back in its list, and MailCtrl says so. When the Trash that MailCtrl knows is gone on the server, it looks for the account's folders again, instead of only showing the server's error. A message you send goes out as soon as the Undo time is over; before, it could take up to 15 seconds more. Checked with a stand-in mail server on a Fairphone 6 and on a PC with the phone's system; a real fingerprint hasn't been tried.

## v1.0.29 (2026-12-26)

**Fixed:** Deleting a message never deletes it for good by itself any more. When the server's list of folders came back empty or without Trash, MailCtrl took the account for one that has no Trash and deleted the message on the server for good. Now it goes to Trash, waits, or MailCtrl asks "Delete for good?" first. Messages deleted without a connection come back in their list when the account has no Trash, and MailCtrl says how many. Answers from the server with something missing no longer empty a list or remove the copies on the phone, and filter rules missing from the server's list aren't written over. Saving the settings or an attachment no longer cuts an older file short when the phone is full, and says when something may be missing. The fault was found by reading the code; automatic tests then showed it in 1.0.28, and so did a Fairphone 6 with made-up mail and a test server. Seen there with this version: the question, answered with yes and with no, also with the app locked in between; an ordinary delete that goes to Trash; and the update from 1.0.28 with a PIN and two messages deleted without a connection. Only in automatic tests: the other incomplete answers and the filter rules. Not tried: the question for several messages at once, and real mail providers.

## v1.0.28 (2026-12-25)

Short vibrations on tabs, PIN keys, switches, swipes and a long press; they follow the phone's feedback setting. The keys of the PIN page stay in place while its text changes. Removing an account leaves none of its lists or messages behind, also when mail was just being fetched. A test wake-up that is sent on to another address now says so. Seen on a Fairphone 6 with made-up mail and a test server: the update from 1.0.27 with a PIN, the PIN page at large text, which places ask for a vibration, the removal of an account, and the test wake-up. Removing an account while mail is being fetched was only tried in an automatic test. Not tried: the fingerprint, and whether the vibrations can be felt.

## v1.0.27 (2026-12-25)

What can't be read, because a file is damaged or the phone is full, no longer counts as empty: MailCtrl says so, keeps the file and stays on the careful side. Messages waiting in a damaged list are not sent by themselves. When MailCtrl doesn't know the Trash folder, it asks the server before it deletes. Removing an account also removes a damaged list of accounts that was kept, and says so first. Copies of messages kept on the phone are no longer lost when the keyring answers late: 1.0.26 lost them when the keyring was silent at the start (the mail itself stayed on the server). It could also delete the attachments of a draft that had been put aside. Seen on a Fairphone 6 with made-up mail and a test server: the update from 1.0.26 with a PIN and a draft, damaged files, a held message that was cancelled, and deleting while the Trash folder wasn't known. Full storage was only tried in automatic tests, and the fingerprint wasn't tried. OpenPGP keys or certificates that are damaged by themselves are only noticed when they are first used.

## v1.0.26 (2026-12-25)

**Fixed:** emptying Trash or Junk while the connection breaks deleted mail that arrived in between as well, for good; now only what was in the folder when you asked. When your mail server refuses something you did without a connection, the message comes back in the list and MailCtrl says so; before, it stayed away. On a server that can only delete everything marked as deleted at once, MailCtrl no longer takes along what another app marked, and says why. **New:** drafts, waiting messages, snoozed messages and message lists that can't be opened are no longer shown as empty: MailCtrl says so, and how many drafts and messages it is about when this phone's keyring lost their key.

## v1.0.25 (2026-12-25)

**Changed:** a message you send without a connection now waits by itself and goes out once there is one; before, it became a draft. **Fixed:** when the phone's storage could not be written while a message was going out, it could be sent twice; now it is only handed over once that is noted, and nothing is sent that cannot be kept. A draft that cannot be saved is said, stays in the list and is tried again. When a message may already have arrived, MailCtrl now also says that sending it again may deliver it twice.

## v1.0.24 (2026-12-25)

**Fixed:** a message you flag, unflag and flag again without a connection now ends up flagged on the server; the same for read and unread. If the keyring loses MailCtrl's key more than once, messages waiting to be sent that were put aside the time before are no longer deleted.

## v1.0.23 (2026-12-24)

Security: while MailCtrl is locked, open menus and windows are hidden too; what you were writing is there again after your PIN. The question for a key's passphrase or a certificate file's password stays open while it's checked; after a slow check of a wrong one it could stop responding, going by the code.

## v1.0.22 (2026-12-24)

With the app lock on, opening the menu of a text field no longer locks the app. The search field and the fields of a new message have a name for screen readers.

## v1.0.21 (2026-12-24)

Drafts keep their attachments: until now a message you left half-written, or whose sending you cancelled, lost its files. Each file is copied into MailCtrl when you add it, encrypted, and the copy is removed when the message is sent or thrown away. A recipient you hadn't finished typing is kept too.

## v1.0.20 (2026-12-24)

A message with very many parts is now shown to the end: after 40 parts, or 6 MB of text, the rest was left out without a word. If something really is left out, a mark now says so. Long words and addresses break without a made-up hyphen.

## v1.0.19 (2026-12-24)

Security fix, please update if you read encrypted mail (OpenPGP or S/MIME). When only a part of a message was encrypted, "Show everything" in 1.0.18 put the unencrypted text around it and the decrypted text into one page; 1.0.17 did the same for messages that were encrypted and also had a good signature. Somebody who changed such a message on its way could make your decrypted text part of the address of a picture, and so receive it as soon as pictures from the internet loaded: when you tapped Load, or by itself with "Always load" or a sender you had allowed. Versions up to 1.0.16 didn't put the two together. Now every part is a page of its own, under "Not encrypted" and "Encrypted", and pictures from the internet never load next to decrypted text. In an encrypted message they load only when you tap Load for that message, whatever you chose for all mail or for the sender; in S/MIME messages without a good signature they stay blocked. Reply and Forward say which text and files weren't encrypted. If you didn't open a partly encrypted message with "Show everything", nothing could leave this way.

## v1.0.18 (2026-12-24)

**New:** make, rename and delete your own folders. Deleting asks first, says how many messages are in the folder and moves them to Trash; Inbox, Sent and Trash can't be touched. Addresses with letters like ü work when your mail server supports them. **Fixed:** when only a part of a message was encrypted, MailCtrl now says so and keeps everything else apart (text, files and pictures around it used to be shown as if they were encrypted too, or were left out without a word). A picture that the text doesn't show is listed as an attachment. Snoozed messages no longer count as unread. A moved message isn't copied twice when the connection drops halfway. The wait after five wrong PINs runs on while the app is closed and doesn't start again when it is over. Short notes at the bottom stay on one line.

## v1.0.17 (2026-12-24)

Security fix, please update. Somebody who passes on or changes a signed message could add text of their own to it, and MailCtrl showed that text under "Signed by" as if the sender had signed it too. An extra part inside a signed message did this only in 1.0.16; text before or after a signed block in the message did it in 1.0.16 and older versions. Now only what the signature really covers stands under "Signed by". If there is more in the message, MailCtrl says so and shows it when you ask, without the signature. The subject and the sender's name are never covered by a signature. Nothing on your phone or server has to be changed; if a signed message asked you for something important, open it again after the update.

## v1.0.16 (2026-12-24)

**New:** filters that run on your mail server (sort, mark or forward mail, and an answer while you're away), encrypted mail with elliptic-curve S/MIME certificates, and changes you make without a connection are kept and done later. What you write is kept as a draft by itself. **Fixed:** a message is never sent twice or lost when the connection drops, all text of a message is shown, many odd characters and file names are read correctly, a keyring that doesn't answer no longer costs you a password or a PIN try, "Tap to try again" works in a folder, and sheets show all their choices.

## v1.0.15 (2026-12-23)

The titles for choosing and changing the app PIN fit in French at large text.

## v1.0.14 (2026-12-23)

Tapping a message in the list or in search opens it (in earlier versions it did nothing). Forgot the PIN: everything MailCtrl keeps on the phone is deleted before the lock comes off, asked twice, and an interrupted reset is finished at the next start. Fixed with real mail servers: new mail missed after another device deleted messages, deleted messages that stayed in the list, a closed connection used again, folder names with quotes, and a busy server shown as a wrong password. The app opens faster.

## v1.0.13 (2026-12-22)

**New:** search looks through the mail on your phone at once, also without a connection, and then asks your server. Suggestions while you type a recipient, which never showed up before, now do; with a new switch under Settings they can also come from your phone's address book. Picking a suggestion no longer selects the whole field.

## v1.0.12 (2026-12-22)

Tapping the tab you are already on scrolls its list back to the top.

## v1.0.11 (2026-12-22)

Security: the OpenPGP library was updated to a version with a fix in its RSA code; your existing keys and encrypted mail keep working. Messages now sit above the tab bar and the Write button and show their whole text.

## v1.0.10 (2026-12-16)

The app lock is harder to get around: the PIN is also tied to a secret in the phone's keyring, the lock stays on when its settings file is removed and the app locks when the phone's screen locks. A new mail server without encryption is only accepted on a home or private address (saved accounts keep working). Instant notifications no longer suggest a public push server: enter your own first. The last message in a list scrolls clear of the Write button.

## v1.0.9 (2026-12-16)

Final review on a real phone: layout and text fixes (labels no longer cut off, in all four languages), lower idle CPU use where found, and screenshots for GNOME Software. Details in the commits.

## v1.0.8 (2026-12-15)

The floating tab bar sits lower: 12 px above the bottom edge instead of higher up, with lists, mini player, buttons and toasts moved along.

## v1.0.7 (2026-12-15)

Fixes from a security review and testing on a real phone: the app lock checks one PIN at a time (also for Enter on a keyboard), plus app-specific fixes listed in the commits.

## v1.0.6 (2026-12-15)

Full review: memory leaks fixed, lower idle battery use, smoother scrolling with the Android blur, text grows with the system text size, no keyboard popping up on page open, a "Run in the background" switch where the app can run in the background, translations and dates in your language, and many smaller look and stability fixes.

## v1.0.5 (2026-12-14)

Can hand its notifications to NtfyCtrl, the shared ntfy service: one small background process for all Ctrl apps instead of each app staying resident. Notifications look exactly the same. Without NtfyCtrl the app works on its own as before.

## v1.0.4 (2026-12-14)

Screens line up with the Android app: content and top bars 20 px from both edges, no doubled top bar padding.

## v1.0.3 (2026-12-14)

The Ctrl Tonal look of the Android app: colours from one tone (colour from the system accent by default), floating tab bar, new cards, switches and top bars, new app icon, system fonts. Unread ring with sweep and glow; the inbox-zero island bobs.

## v1.0.2 (2026-12-14)

A missing icon was replaced with the phone's own.

## v1.0.1 (2026-12-13)

A keyring that failed to answer could make the app replace its encryption key (losing saved data) or stop the app PIN from working; now it waits and asks you to unlock the keyring.

## v1.0.0 (2026-12-13)

First release.
