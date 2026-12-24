# Changelog

Changes people will notice, newest first. Add an entry under `## Unreleased` with each such
change; before a tag, a release-prep PR runs `sh .github/release/prep-release.sh vX.Y.Z`, which
stamps the section `## vX.Y.Z — YYYY-MM-DD`, and the desktop release notes quote it. Releases up
to v0.1.2 predate this file.

## Unreleased

- An agent's request for access to a repository now shows as a card a workspace owner or admin
  can answer, on iOS and Android, instead of plain text that could only be denied. The card shows
  every detail of the request as it was sent: the agent, the system, the repository, the access
  asked for, for how long after approval, the card, how it was requested, the deadline, the
  request id and the agent's reason, word for word. "Grant access" is offered only when the whole
  request can be shown, and the answer is tied to exactly the request you saw; the board still
  decides whether you may grant it. "Deny" is always there. A request that isn't in the agreed
  form stays plain text. As for SuperToolkit approvals, the notification only opens the card, and
  the desktop can deny but sends you to your phone to grant.

## v0.1.11 — 2026-12-01

- On the desktop, an agent's permission request now shows what the agent would do before you
  answer: the tool, the exact command or input, each file it would write, where, and any link it
  attached, which opens in your browser. You can allow it from the desktop, once, for this run or
  always as the request offers, where before the desktop could only reject and sent you to your phone or the
  console. The answer is tied to the exact request you saw. When the request can't be shown in
  full, the desktop still offers only Reject and says why. After you answer, the card says it is
  waiting for the agent to confirm, not the board.
- An agent's permission request can now be rejected from its notification, on iOS, Android and
  desktop. Until now the notification for a request that shows what the agent would do offered
  only "Open". "Reject" answers it exactly as the card's Reject does, for this once; it never
  means "never allow", and a request without exactly one option that says it is for this once
  still only offers "Open". There is still no Allow on the notification: allowing needs the card,
  which shows what would run. On Android the widget then says "Sent: Reject".
- A link inside an approval or permission card's preview now shows its full address under its
  label on iOS and Android, so you see where it goes before you allow anything, not only what the
  sender called it. A link that reads as one site but opens another is no longer treated as a
  link anywhere: an address with a name or password before the site
  (`https://docs.example.com@evil.example`), a backslash, a missing site, a site written in
  percent-encoding or as a number, or anything but letters, digits, dots and hyphens in the site
  name. A preview with such a link can't be approved from the app; such a link on a card or a
  check result is not offered.
- An agent's turn card now says what kind of thing each tool did and which files it touched, in a
  quieter line under the tool ("edit · src/a.rs, src/b.rs +2 more"). Until now that was shown only
  while the turn ran, so once it finished the record no longer said which files a tool touched.
  The paths are shown as the agent sent them, three at most, with a count of the rest, on one line:
  a line break, a control character or a mark that would reorder the text is not kept. This
  applies on iOS, Android and desktop.
- A failed turn's card now names the harness that ran it, and says "Trying again may help." or
  "Trying again won't help." when AgentPod said which. When it did not say, the card says nothing
  about retrying. This applies on iOS, Android and desktop.
- When a failed check sends a card back, the card of overdue checks now keeps what the board said
  about the check ("lint: failure") and an "Open the result" link, as the reply beside it does. A
  failed check on a card still waiting shows them too, under its line. The link opens only an
  `https://` address, and the address is written out under it so you can see where it goes; that
  is true of every check's result link now. When a failure does not link a result, the check keeps
  the link it had. An overridden check no longer shows what its failure said. On desktop, a check's
  result link is offered for the first time. This applies on iOS, Android and desktop.

## v0.1.10 — 2026-12-01

- An agent's live answer, reasoning and tool rows are now shown only when they come from a member
  of that room. Until now any Matrix user could send them to your devices and have them drawn in
  any of your rooms as if the agent were writing. This applies on iOS, Android and
  desktop.
- On iOS and Android, a received picture or file opens on a tap. Until now a phone showed a 640px
  thumbnail of a picture and only the name of any other file, so a report, a log or a video an
  agent sent could not be opened at all.
  - iOS opens it in QuickLook, which zooms a picture, plays a video, reads a PDF or a text file,
    and shares or saves any of them.
  - Android hands it to the app that opens its type, or offers the share sheet when none does.
    Only a picture, a video, audio, a PDF or plain text is handed on as what it is: anything
    else, an SVG included, goes as plain bytes, so a sender cannot make a tap open a web page,
    import a contact, install a certificate or install an app. The file's name decides its type before what the
    sender declares.
  - The long press is still the message menu, and a second tap while a large file downloads is
    ignored.
  - The file is downloaded and decrypted into the app's cache the first time it is opened, kept
    there for the next time, and deleted at sign-out. iOS also deletes it at a start that finds
    no account; Android at every start. A file that finishes downloading after a sign-out is not
    opened; iOS deletes it then, and Android at its next start.
  - A file name is cut to 200 bytes, keeping its extension, and loses any marks that would
    reorder how it reads.
- Threads show in the main timeline, on iOS, Android and desktop. A reply sent in a thread says
  "In a thread" under it, and the message that started a thread says how many replies it has
  ("2 replies in a thread"). Until now a thread reply from another client looked like an ordinary
  message quoting whatever came before it in the thread; that quote, which the other client adds
  only for apps that do not know threads, is no longer drawn. Opening a thread on its own is not
  here yet. The count is the homeserver's when the message arrives, then counts the replies this
  device has, so after time offline it can read lower than the real number.
- Replying to a message that is in a thread now sends a reply within that thread that other apps
  show as a reply, quote included. Before, the quote was marked as one only apps without threads
  should show.

## v0.1.9 — 2026-11-30

- On iOS, Settings → Account says "Linked as @you:server" when your Matrix account is already
  linked to your Super Jackfruit account, instead of offering to link it again. The app asks
  Accounts each time the screen opens; if Accounts cannot say, the link button shows as before.

## v0.1.8 — 2026-11-30

- After you enter your recovery key on a new device, the room list now shows each encrypted room's
  last message without your opening the room first. Until now a room stayed blank until it was
  opened or got a new message if the app had been closed or relaunched since sign-in. This applies
  on iOS, Android and desktop.

## v0.1.7 — 2026-11-29

- Sign in with OAuth 2.0 (MSC3861), on iOS, Android and desktop, when your homeserver offers it:
  the sign-in screen offers it beside password only when the homeserver advertises an
  authorization server that lets clients register. The sign-in runs in the system browser (a
  Custom Tab on Android), and the session refreshes its tokens on its own. If the homeserver
  refuses a refresh, the app signs out and shows sign-in. Password sign-in and existing sessions
  are unchanged.
- On iOS, a widget or Live Activity button that answers a permission or a gate now asks you to
  unlock a locked iPhone first, as a notification's answer already did. The app also refuses to
  send such an answer while the phone is locked.
- A room that is not end-to-end encrypted now says **Not encrypted** in its header, on iOS, Android
  and desktop. On iOS, starting a new conversation with an agent first tells you it will not be
  encrypted, and lets you cancel. Which rooms are encrypted has not changed.
- The Android APKs on a release are now the release build, signed with the project's key
  (`supermessage_<version>_android-<abi>.apk`), where releases up to v0.1.6 carried the debug
  build. Moving from a debug-signed APK to this one needs the old app uninstalled first, which
  signs that device out; after that, each release installs over the one before.

## v0.1.6 — 2026-11-28

- On macOS, v0.1.5 asked for the microphone at every call. Its app was not signed as a bundle,
  which most likely kept macOS from holding the grant. The app is now ad-hoc signed as
  `dev.supermessage.app`, and CI checks each macOS build's signature. A new version may still ask
  once. The microphone prompt now names calls as well as voice messages.

## v0.1.5 — 2026-11-28

- On macOS, pressing Call quit v0.1.4. Its build left out the methods libwebrtc adds in
  Objective-C categories, which LiveKit calls as a call sets up its media. The macOS app now links
  them, and CI checks each macOS build for them.

## v0.1.4 — 2026-11-27

- On desktop, voice calls with an agent. Account → Calls ("Voice calls with agents") is off by
  default and kept per device. With it on, an agent's room has a Call button beside Info, and a
  call bar above the room pane shows the agent's name, the time in the call, the agent's own state
  (Connecting…, Listening, Thinking…, Speaking), Mute and Hang up.
  - What you say in a call is posted to the room as your message, marked as spoken.
  - The call uses MatrixRTC membership and LiveKit, end to end encrypted, through
    [superdial](https://github.com/SuperJackfruitLabs/superdial) v0.0.1.
  - If the agent cannot take calls, pressing Call reads "Calls are not available for this agent
    yet".
  - A new call waits until a hung-up one has left, and a leave that never returns is given up
    after 45 s.
  - iOS and Android build no calls.
- When one message in a room fails to send, the messages after it go out once it is dropped or
  sent, where before the room's queue stopped for good.
  - A message is dropped, and disappears from the timeline, when the homeserver refuses it (a 4xx
    other than 401, 408 or 429), or when its attachment is missing or of a type that cannot be
    sent.
  - Anything else (a network error, a rate limit, a store error) is retried, waiting from 2 s and
    doubling up to a minute.
- matrix-sdk 0.18.0 → 0.19.1.
- Linking a Super Jackfruit account follows treaty's URL shapes for the Accounts link page and its
  `supermessage://linked` callback (`accounts.matrix-link`, treaty 0.0.19): every vendored case
  runs through the address this client builds and the callback it reads. The callback is now
  refused when it has a path (`supermessage://linked/done?mxid=…`), a second `mxid`, or a user
  name, where before only its scheme and host were checked.
- A decision card the board cancelled — its card was moved by hand or archived before anyone
  decided — closes as "Cancelled — the card was moved or archived before anyone decided, so this
  gate can no longer be answered here." on every client, where it read "Decided". A decision this
  build does not know still closes the card and reads "Decided".

## v0.1.3 — 2026-11-23

- A turn that failed because the agent's gateway stopped answering reads "Agent disconnected"
  rather than a plain error (the `harness_disconnected` turn error kind).
- On iOS, a Lock Screen decision for a card waiting on a person (or of a kind this build does not
  know) opens the app instead of offering a permission's buttons.
- A voice note's transcript and an agent's spoken reply from a newer hub (a higher
  `schema_version`) are drawn best-effort rather than shown as the plain message.
- A tool row in a live turn opens onto the files it touched; the Input and Output sections, which
  no agent ever sent, are gone, as is a turn card's unused reasoning field.
- The Live Activity client sends only what the hub accepts: a push token of 32 to 512 hex digits,
  and device and activity ids of 1 to 255 characters.
- A card whose subject carries an expiry that is not a real RFC 3339 date-time (with seconds and
  an offset), or a revision that is not a whole number, is no longer read as bound.
- A v2 card draws up to twenty options, the contract's bound, and a v1 gate card with an empty
  `gate_id` offers no buttons.
- On iOS, Settings → Account → Link to your Super Jackfruit account, shown when the homeserver has
  an Accounts service.
- The client follows the suite's published contracts (Treaty 0.0.17): their data is vendored under
  `vendor/treaty/`, checked by `treaty verify` in CI, and every chat-activity and Live Activity
  case runs through the real readers.

- Desktop releases are published, with `SHA256SUMS` and a build-provenance attestation for each
  installer, from the installers main's CI built and tested for the tagged commit.
- Every release carries the four Android debug APKs again
  (`supermessage_<version>_android-<abi>-debug.apk` for arm64-v8a, armeabi-v7a, x86 and x86_64),
  built by main's CI for the tagged commit beside the desktop installers. A tag whose CI run lacks
  any of them is refused rather than released without it.
