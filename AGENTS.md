# AGENTS.md — supermessage

Guidance for AI coding agents working in this repository. Read this first for current architecture and development rules. [README.md](README.md) records implemented capabilities; dated documents in `docs/` preserve their original decisions and assessments and must be checked against the code.

## Project overview

supermessage is a **cross-platform Matrix chat client** targeting **iOS, Android, Windows, macOS, and Linux with one shared Rust core** and desktop, SwiftUI and Compose frontends.

It is the **Communication layer (client)** of the Synthetic Organization suite (AgentPod + Superpipeline + Matrix + org control plane) — the human-facing, agent-aware Matrix client for a mixed human/AI-agent organization. Generic-client quality is the baseline; the differentiators are agent-aware rendering of suite events (Superpipeline cards/runs, permission requests, station status), approvals from chat (Superpipeline gate resolution), and fleet/mission awareness. See `docs/positioning.md`.

**Current status (September 2026):** desktop Tauri/Svelte and native iOS/Android
clients share `crates/supermessage-core` through Tauri commands and UniFFI.
The [README capability table](README.md#status-early-with-active-desktop-and-native-clients)
covers messaging, attachments, edits/deletes, rooms, search, recovery and suite
cards. Gate choices use `FocusedTimeline::send_gate_decision` on all three
frontends. AgentPod permission answers use `Session::send_permission_answer` on
iOS and desktop (the desktop `send_permission_answer` command) for a v1
request: it takes a room id, needs no focused timeline or sync, and awaits the
homeserver; the content is still ordinary chat text. A harness permission.v2 is
answered bound to its request with `Session::send_permission_answer_v2` on all
three (the desktop `send_permission_answer_v2` command). iOS notification actions likewise use
`Session::send_gate_decision_to`; both share their content builders with the
focused-timeline path. Gates are answerable
from the notification by operator decision of 2026-09-27.

**Before planning work, inspect both the UI caller and its core implementation.**
`src-tauri/src/lib.rs` registers the desktop commands; mobile calls go through
`crates/supermessage-ffi`. Registration is not proof of a reachable UI or
successful live delivery. [docs/parity-gap-analysis.md](docs/parity-gap-analysis.md)
is a dated August assessment with a drift note, not a current feature inventory.
Do not repeat its old command count or missing-feature claims.

**Validation boundaries:** local unit/contract checks do not prove a live gate
resolves, a message is delivered, encrypted history recovers across clients,
or a platform has a downloadable release. End-to-end checks require explicit
permission before posting into live rooms. Windows/macOS and native mobile
builds and device checks remain separate from Linux frontend/core checks.
Background push on iOS goes through the AgentPod hub's own push gateway
(`https://hub.agentpod.dev/_matrix/push/v1/notify`, operator decision of
2026-09-28) to the Notification Service Extension, which decrypts through
`Core::notification_for`; it is not yet verified on a device. Android has
background push through UnifiedPush (the distributor's own Matrix gateway, no
fallback), covered by unit tests and a fake-distributor instrumented test; a
live push through ntfy, a push in Doze and a real lock-screen answer are
pending the owner. Desktop has no background push. Keep dated verification reports in their
original context rather than presenting them as current evidence.

Remaining follow-ups:

- **Hardening.** `start_sync`/`start_room_list` are `pub` and rely on every caller holding the lifecycle mutex — making them private would make that structural. `logout` holds that mutex across an untimed HTTP call, so a hung homeserver blocks the next login for its duration. `gapSync`'s `void doResync` has no `.catch`, so a rejected resync becomes an unhandled rejection.
- **Deferred minors** from the task reviews, notably: no `event.isComposing` guard in the composer (CJK IME Enter sends prematurely), and the login error slot's `min-h-10` is unproven at narrow widths.

## Repository layout

```
README.md            — current capabilities, validation/release caveats and build entry point
treaty.json          — the treaty release this client pins and the crossings it consumes;
                       `./scripts/treaty.sh verify` checks it (CI's `treaty` job)
vendor/treaty/       — copies of treaty's data, byte for byte, written by
                       `./scripts/treaty.sh sync`; Rust reads them with include_str!
                       and the iOS kit tests as resources. Never edit one by hand.
docs/tech-stack.md   — full stack decision record: choices, rationale, risks, protocol choices, milestones
docs/positioning.md  — suite context, boundaries (hard rules), near-term wedge, milestone adjustments
                       NOT IN THIS REPOSITORY. Internal strategy notes, git-ignored and unpublished.
                       References to it below are deliberate and will not resolve in a public clone;
                       every rule it sets that binds this codebase is restated here in full.
package.json         — frontend manifest (pnpm)
svelte.config.js     — SvelteKit, adapter-static, SPA mode
vite.config.js       — Vite + Tailwind v4 plugin; fixed port 1420 for Tauri
design/tokens.toml   — THE design source: 16 colour roles x 3 appearances, plus
                       type, radius, elevation, motion and layout. Generated into
                       five targets; NEVER edit a generated file, CI diffs them.
docs/design-language.md — the rules the tokens cannot carry (what amber means,
                       serif vs sans, which radius is which). Supersedes the
                       2026-08-13 console-design spec as authority.
scripts/generate-tokens.py — the generator; scripts/tokens/ is its package
src/app.css          — behaviour only: safe areas, user-select, motion budget
src/lib/tokens.css   — generated, do not edit
src/routes/          — desktop login, room shell, search, recovery and room actions
crates/supermessage-core/ — shared Matrix state, protocol and view-model logic
  src/tls.rs         — rustls provider selection (ring)
  src/session.rs     — ownership seam for the logged-in matrix_sdk::Client
crates/supermessage-ffi/ — UniFFI boundary for native clients
src-tauri/           — desktop host and Tauri config
  src/lib.rs         — app setup, tracing, command registration
  src/commands.rs    — thin command wrappers around the shared core
  gen/android/       — generated Android Studio project (committed)
android/             — the native Android app (Gradle, over the Rust core via UniFFI)
  core/              — the FFI boundary module: generated Kotlin bindings + jniLibs
  kit/               — Kotlin-side domain/state layer, no Compose UI
  app/               — the Compose app: adaptive three-pane shell, views
```

## Decided technology stack

| Layer | Choice | License |
|---|---|---|
| App shells | Tauri 2 on desktop; SwiftUI on iOS; Kotlin/Compose on Android | MIT/Apache-2.0 |
| Matrix SDK | matrix-rust-sdk in `supermessage-core`, with UniFFI for mobile | Apache-2.0 |
| Desktop frontend | Svelte 5, SPA mode, no SSR | MIT |
| Styling | Tailwind CSS v4 design tokens | MIT |
| Headless primitives | Bits UI (Radix-equivalent for Svelte) | MIT |
| Mobile UI | Native SwiftUI and Kotlin/Compose | Platform framework / Apache-2.0 |
| Desktop skins | Per-OS token themes over Tauri native chrome (Fluent-inspired Windows, hand-rolled HIG macOS, libadwaita CSS vars Linux) | — |
| Message list | virtua (Svelte virtualizer) for the inverted chat timeline | MIT |
| JS ↔ Rust bridge | Tauri commands/events + Svelte stores | — |
| Push (iOS) | AgentPod hub's push gateway → APNs, with a Notification Service Extension | Infrastructure outside this repo, not linked |

**Wired so far:** Tauri 2, matrix-sdk 0.19.1 (`markdown` + `bundled-sqlite`), Svelte 5 + SvelteKit (SPA), Tailwind v4, Bits UI, virtua. Native mobile hosts use UniFFI. Framework7 was an earlier proposal, superseded by the native iOS and Android implementations. Shared design tokens feed each host.

## Architecture rules (from docs/tech-stack.md — treat as binding)

- The Matrix client lives **entirely in the Rust core** (tokio). The webview is a dumb renderer: Svelte stores mirror core state streamed over Tauri events; user intents go down as Tauri commands. Use windowed/delta updates to bound IPC serialization cost.
- Exactly one `matrix_sdk::Client` per logged-in account, owned by the core.
- Hosts own platform UI and adapters; shared Rust owns Matrix state, protocol parsing and view-model decisions. Keep host-specific rendering out of the core.

## Product boundaries (hard rules from docs/positioning.md)

- Matrix conversation ≠ ACP execution transcript ≠ Superpipeline work activity. supermessage is **not** an ACP client and **not** a work-state board; it renders links and projections of those, never their truth.
- Correlate rooms to work via `missionId/cardId/taskId/runId` + `matrixRoomId/matrixEventId`; never attach a whole Matrix room to one run.
- Agent identity, Station, ACP Session, and Superpipeline Run are distinct linked objects — render them as such.
- Do not build a homeserver (the homeserver stays external) and do not own org membership (the P1 Organization layer will). The Application Service bridge (server half) lives outside this repo.
- Custom "rich card" event types must be **versioned, documented, suite-shared schemas** with plain-text fallback so Element/Cinny remain usable clients. Never client-private hacks.

## Matrix protocol choices

- **Auth:** two providers behind `core::auth::AuthProvider`.
  `m.login.password` (`auth/password.rs`) is offered on every homeserver.
  OAuth 2.0 (MSC3861, `auth/oauth.rs`) is offered beside it only when the
  homeserver advertises authorization server metadata with a registration
  endpoint (MSC2965 `auth_metadata`; `Session::login_options`). The homeserver
  is the authorization server; the client registers dynamically (MSC2966) as
  a native public client with `client_uri` `https://supermessage.dev`, signs in
  with the authorization code grant and PKCE, and never names an identity
  provider or a suite host, so it works against any homeserver. Redirect URIs,
  which the homeserver's dynamic registration must allow: iOS
  `dev.supermessage.ios:/oauth/callback` (`ASWebAuthenticationSession`),
  Android `dev.supermessage:/oauth/callback` (a Custom Tab, caught by
  `MainActivity`'s intent filter), desktop `http://127.0.0.1:<port>/`, a
  loopback port chosen per sign-in (`src-tauri/src/commands_oauth.rs`, the
  system browser). The OAuth session and its client id are stored under
  `oauth_session`, a password session under `matrix_session`; which key is
  present decides the provider a restore goes through, so a password session
  from an older build restores unchanged. An OAuth client is built with
  `handle_refresh_tokens`, writes every refresh back to the secret store from
  the SDK's session callbacks, and holds the SDK's cross-process refresh lock
  under the process name (`main`, `nse`): on iOS the notification extension
  restores the same session from the shared keychain, and a refresh token
  replayed by the other process would remove the device. A refresh the server
  refuses (expired, revoked, a reused refresh token, an admin sign-out) is
  heard by `auth::oauth::spawn_expiry_watch`, which asks the homeserver with
  the refused access token, unrefreshed, whether the device survived
  (`device_survives`: `soft_logout`, asked after the refusal because the
  refusal itself can remove the device) and records `Session::reauth`. The
  host gets the connection state `signed_out` with `keeps_device` or
  `new_device`, and asks the person to **sign in again** — nothing is signed
  out or deleted while it waits. `Session::oauth_reauth_start`/
  `oauth_reauth_finish_and_start` go back through the homeserver's page with
  the registered client id. When the device survives, the sign-in names it
  (MSC2967 device scope) and finishes on the active client, so the store,
  keys and history stay; the homeserver's copy of the device's keys is then
  checked (`device_keys_on_server`), and a device made again empty is revoked
  and answered `DeviceRemoved` (one more sign-in). When it did not survive,
  the sign-in makes a new device into `store-<device id>` beside the old
  store, which replaces it only once the sign-in is done (`store_dir` key);
  earlier encrypted messages then need the recovery key. A sign-in as anyone
  else is refused, and the client rebuilt from the stored session so their
  tokens are never used. Password sessions have no watch and behave as
  before. Not yet: QR login (MSC4108), and account management links.
- **Sync:** Simplified Sliding Sync (MSC4186) via the SDK's SyncService; `/sync` v3 fallback for older servers.
- **E2EE:** SDK crypto (vodozemac): cross-signing, SSSS key backup, emoji/SAS device verification. Never hand-roll crypto.
- **Media:** authenticated media endpoints (spec ≥1.11).
- **Push:** `event_id_only` pushes via the AgentPod hub's own gateway (`https://hub.agentpod.dev/_matrix/push/v1/notify`, operator decision of 2026-09-28) → APNs; the app fetches and decrypts content itself. On iOS that is the Notification Service Extension (`apple/SupermessageNotificationService`, behind `SM_NSE`), linking the same Rust core: it restores the session quietly and calls `Core::notification_for`, which runs the SDK's `NotificationClient` in multi-process mode and words the notification through `core::notification` — the function the app's local notifications use too. The app (`main`) and the extension (`nse`) share the SDK stores in the App Group and the session in the keychain group `<team>.dev.supermessage.shared`, under the SDK's cross-process store lock. FCM is not wired.

## Build, test, and development commands

Package manager is **pnpm**. All commands run from the repo root unless noted.

```bash
pnpm install                 # frontend dependencies
pnpm tauri dev               # run the desktop app (Vite on :1420 + Rust core)
pnpm tauri build             # production desktop bundle
pnpm check                   # svelte-check (TypeScript + Svelte diagnostics)
pnpm build                   # frontend only -> build/

python3 scripts/generate-tokens.py                    # regenerate all five token targets
python3 -m unittest discover -s scripts/tests -t .    # the token contracts

cargo check --workspace      # core, FFI and desktop typecheck
cargo test --workspace       # execute tests in every member
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Android (SDK at `~/Android/Sdk`, NDK 29.0.14206865 installed; all four Rust
Android targets added):

```bash
export ANDROID_HOME="$HOME/Android/Sdk"
export NDK_HOME="$HOME/Android/Sdk/ndk/29.0.14206865"
pnpm tauri android dev       # requires a device or emulator
```

On a fresh machine the SDK is user-space and needs no root. Unzip Google's
`commandlinetools-linux-*_latest.zip` to `~/Android/Sdk/cmdline-tools/latest`
(checksum in `dl.google.com/android/repository/repository2-3.xml`), then:

```bash
SDK=~/Android/Sdk/cmdline-tools/latest/bin
$SDK/sdkmanager --install platform-tools "platforms;android-36" "build-tools;36.1.0" \
    "build-tools;36.0.0" "ndk;29.0.14206865" emulator "system-images;android-36;google_apis;x86_64" \
    "system-images;android-36.1;google_apis_ps16k;x86_64"
I36="system-images;android-36;google_apis;x86_64"
echo no | $SDK/avdmanager create avd -n supermessage-phone  -k "$I36" -d pixel_6
echo no | $SDK/avdmanager create avd -n supermessage-tablet -k "$I36" -d pixel_tablet
echo no | $SDK/avdmanager create avd -n supermessage-16k \
    -k "system-images;android-36.1;google_apis_ps16k;x86_64" -d pixel_9
```

Those profiles give the dp sizes listed under "The Android app"; `pixel_6`
is also what CI pins. There is no API 36 16 KB-page image, so the 16k AVD is
on 36.1. About 13 GB. Then build the libraries as described below.

**Do not verify the app with a bare `cargo run`/`cargo build` binary.** Tauri
debug builds load `build.devUrl` (`http://localhost:1420`), so without Vite
running the webview loads nothing and every `invoke` fails — which looks like a
broken app. Use `pnpm tauri dev`, or `pnpm tauri build` for a binary that has
the frontend embedded.

iOS/macOS builds need a Mac and are not possible on the current Linux machine;
WebKit visual QA has to happen elsewhere.

### Driving the real UI (end-to-end)

Per [Tauri's WebDriver docs](https://v2.tauri.app/develop/tests/webdriver/),
`tauri-driver` proxies to the platform's native WebDriver. Linux and Windows
only — macOS has no WKWebView driver.

```bash
sudo apt install webkit2gtk-driver     # Debian/Ubuntu; must match the installed webkit2gtk
cargo install tauri-driver --locked

pnpm tauri build --debug --no-bundle   # tauri-driver launches the BINARY, so the
                                       # frontend must be embedded; a plain debug
                                       # build loads devUrl and shows nothing
tauri-driver --port 4444 --native-port 4445 &
python3 scripts/e2e-drive.py src-tauri/target/debug/supermessage
```

`scripts/e2e-drive.py` talks raw W3C WebDriver over HTTP — no `webdriverio`
dependency. It asserts against the real DOM (room rows, `p.selectable`
message bodies, `span.italic` placeholders, the composer) using whatever
account the keyring currently holds, so it needs a logged-in session. It is a
diagnostic harness, not part of `pnpm test`. Note WebKitWebDriver returns lone
surrogates for astral-plane emoji; the script repairs them before printing.

Arch's `webkit2gtk-4.1` ships no `WebKitWebDriver`, so `tauri-driver` has
nothing to proxy to there. Use the WebDriver server a debug build embeds
(`tauri-plugin-wdio-webdriver`, on by default via the `wdio` feature) on
`127.0.0.1:4445` instead: run `pnpm dev`, then `target/debug/supermessage`.

The app is single-instance (`tauri-plugin-single-instance`), and every copy
shares the one instance, as it shares the data directory: `pnpm tauri dev`,
the e2e `target/debug/supermessage` and an installed release. Launching any of
them while another runs (even hidden in the tray) exits at once and raises the
other's window, so the new copy's WebDriver server never answers. Quit the
running copy first.

This harness is what caught the "opening a room shows one message" bug — it
is worth reaching for before trusting a UI claim made from code reading alone.

## Calls with agents (desktop)

Voice calls with a bridge-mode agent, behind the **Calls** setting in Account (off by
default, kept per device). The call protocol is [superdial](https://github.com/SuperJackfruitLabs/superdial) (MatrixRTC
membership, call keys, LiveKit with end-to-end encryption), an optional dependency of the
core behind the `calls` feature. Only `src-tauri` turns it on, for desktop targets; the FFI
crate never does, so iOS and Android build no livekit.

- `core::calls::model`: what the bar shows, the agent-identity rule for `superdial.state`, and
  the refusal copy ("Calls are not available for this agent yet").
- `core::calls::controller`: one call's state machine over `CallLink` and `CallAudio`.
- `core::calls::link`: `superdial::Call` over the session's client; a client to-device handler
  routes call keys and transcripts to it before `join`.
- `src-tauri/src/call_audio.rs`: microphone and speaker through cpal (PulseAudio host, which
  PipeWire serves; ALSA otherwise). `commands_call.rs`: the commands and `sm://call`.

Build needs: superdial is a git dependency on a release tag of
[SuperJackfruitLabs/superdial](https://github.com/SuperJackfruitLabs/superdial). livekit's
`webrtc-sys` downloads a prebuilt libwebrtc whose C++ glue needs **clang 21 or later** on Linux
(`CC=clang-21 CXX=clang++-21`, as CI sets them); cpal needs ALSA headers (`libasound2-dev` on
Debian/Ubuntu).

Development against the rtc-spike stack: build with `--features calls-dev-issuer` (it refuses
to compile without debug assertions) and run with `SUPERMESSAGE_CALLS_DEV_ISSUER=discover` to
use its lk-jwt-service as the token issuer. `SUPERMESSAGE_CALL_INPUT` / `SUPERMESSAGE_CALL_OUTPUT`
name audio devices (PipeWire null sinks in a headless test) instead of the defaults.

## The iOS app

Native SwiftUI, not a webview. `apple/` holds three targets and `project.yml`
generates the Xcode project — regenerate after adding a file:

```bash
cd apple && xcodegen generate && cd ..
xcodebuild test -project apple/Supermessage.xcodeproj -scheme SupermessageKit -destination 'platform=iOS Simulator,name=iPhone 16 Pro'
xcodebuild test -project apple/Supermessage.xcodeproj -scheme Supermessage    -destination 'platform=iOS Simulator,name=iPhone 16 Pro'
```

- `SupermessageFFI` — the generated bindings, **Swift 5**. UniFFI 0.28's
  output is not `Sendable`-clean; quarantining it is what lets everything else
  compile under strict concurrency.
- `SupermessageKit` — the boundary and the stores. **Imports no SwiftUI**, so
  the state layer stays testable and view code cannot leak into it.
- `Supermessage` — the views.

Three rules that are not style preferences:

1. **The app parses nothing, and decides nothing.** No markdown, no HTML, no
   `matrix.to`, no room-name splitting. Those arrive already decided on
   `TimelineRow` and `RoomRow` as `RichBlock`, `ItemView`, `MatrixLinkTarget`
   and `RoomIdentity`. The same goes for product rules: how the roster is
   ordered and grouped, how long silence takes to read as quiet, what a
   section is called when it is the only one — all of that is `core::roster`,
   and a host asks for `RosterSection`s rather than computing them. Two hosts
   each holding a copy is how they start disagreeing, which is exactly what
   happened before it moved.
2. **Events are delivered in order, by one consumer.** `EventPump` yields into
   a single `AsyncStream` and `Session` drains it with one `for await`. A task
   per event does not preserve order, and out-of-order diffs corrupt the
   reader's view in a way that looks like a rendering bug.
3. **No `Core` call on a cooperative thread.** `CoreClient` puts every one on
   a `DispatchQueue`, because they all block and the cooperative pool assumes
   tasks yield. `Task.detached` looks right and is not.

Amber (`Theme.signal`) means a pending decision and nothing else. Only
`DecisionCard` may use it.

**Push and the Notification Service Extension.** Three XcodeGen flags change
what signing needs and are off in a local `xcodegen generate`: `SM_PUSH` (the
`aps-environment` and time-sensitive entitlements), `SM_NSE`
(`SupermessageNotificationService`, `dev.supermessage.ios.nse`, and the shared
keychain group) and `SM_EXTENSIONS` (the widgets and the App Group both
extensions use). TestFlight and CI's last iOS step generate with all three, and
`SM_PUSH_GATEWAY_URL` names the gateway. With the App Group, `CoreLocation`
gives the app a core over `<App Group>/supermessage` holding the stores' lock
as `main`, and the extension one over the same directory as `nse`; the first
launch moves an earlier build's stores and keychain items there, in the core
(`storage::move_dir`, `secrets::MigratingStore`), so nobody is signed out.
What a notification says is `core::notification`, for both processes — the app
never words one itself. The app posts local notifications only for what it
sees first in the foreground.

**Never suspended holding the App Group's locks.** iOS kills an app it
suspends while it holds a lock on a file in a shared container
(`0xdead10cc` — TestFlight build 40, launched in the background by
ActivityKit, started sync and was killed 2.3 s later mid-write). So: the
stores are open only while the app is in the foreground or something holds
them (`StoreGuard.hold`, which also keeps the app awake); going into the
background, `StoreGuard` calls `Core::suspend` inside a background task —
sync stopped, then matrix-sdk's `Client::pause` closes every store
connection after the write under way commits. `Core::resume`,
`sync_resume`, `restore_session` and `restore_session_quietly` reopen them
first, in the core. A launch in the background restores quietly and starts
only what `BackgroundPolicy` allows there (the Live Activity's tokens, which
are HTTP with the in-memory access token); sync, the pusher, widget writes
and avatar fetches wait for the foreground. Anything new that iOS wakes the
app for goes inside `StoreGuard.hold`.
Quiet events (reactions, edits, turn cards) are kept from interrupting at three
layers — the hub gateway, the account push rules `register_pusher` installs,
and the extension's quiet one-line fallback (dropped instead only with
`SM_NSE_FILTERING`, Apple's filtering entitlement, not yet granted). Never a
blank notification: see `docs/agentpod-events.md` §6.

**Widgets.** What the Needs you and Agents widgets show is `core::widget`: a
JSON snapshot in `<App Group>/widgets/snapshot.json`, written by two
processes through `WidgetSnapshotWriter` (a `flock` around read → core merge →
atomic write). The extension merges each push it decides
(`widget::apply_notification` — a decision asked, an agent's line, a finished
turn, a gate's receipt); the app merges its roster over that when it runs
(`apply_roster`, where an older roster loses to a newer), the open room
(`apply_timeline`), and a `BGAppRefreshTask` (`WidgetRefresh`) catches up
while it is away. **The Home Screen is a recap, not live** (operator,
2026-09-29): WidgetKit defers and budgets the reloads a push asks for, so
the Agents widget lists what each agent did *since the app was last opened*
(`apply_opened`, on each foreground and background) — failed, then finished,
then said — from the `turn` counts the hub adds to an answer's push, which
the extension relays into `NotificationDto.turn`. A decision arriving or
leaving reloads at once; anything else at most every fifteen minutes
(`RELOAD_EVERY_MS`), and the timeline asks again on the same period. The snapshot carries *frames* — counts, the fleet line and
each agent's state from each moment one changes — so the widget, which has no
core, decides nothing, not even when "active" becomes "idle". A widget's
Allow/Reject/Approve is `AnswerDecisionIntent`, a `LiveActivityIntent` so it
runs **in the app's process** (the widget extension has no core, no keychain
group and a ~30 MB ceiling); the app asks the core whether the snapshot still
owes that answer (`widget::answer_for`) before sending it the way a
notification action does, and marks it *sent*, never resolved — only the
board's receipt removes a gate. `apple/SupermessageWidgets/Views` is compiled
into the app too, so the widgets' previews are in the preview gate.

**The fleet Live Activity** is what is live: one card for the whole fleet on
the Lock Screen (and simply, in the Dynamic Island), **started, updated and
ended by the hub's APNs pushes**, never by the app — spec
`docs/superpowers/specs/2026-09-29-fleet-live-activity-and-recap-widgets-design.md`.
The app only relays ActivityKit's push-to-start and per-activity update
tokens (`FleetActivityController` → `LiveActivityTokens`, with backoff) to
the core, which sends them to the hub's
`/_supermessage/v1/live-activity/tokens` on the push gateway's origin with
the session's access token (`core::live_activity`; the token never reaches
Swift), and deletes them on sign-out. `FleetActivityAttributes` mirrors the
hub's `ContentState` (the contract; decoded leniently, times in Unix
seconds), and treaty's `fleet-content-state.v1` cases
(`vendor/treaty/fixtures/agentpod-live-activity/examples.json`) pin it for both
sides. **This is the one place a person's words reach Apple:** agent
names, steps and a decision's question and options travel in plaintext in
the Live Activity pushes, by operator decision of 2026-09-29. Message pushes
stay `event_id_only`. The card's layout is `FleetActivityCard`
(`SupermessageWidgets/Views`, the "A + C" design of spec
`2026-09-30-fleet-card-a-plus-c-design.md`), previewed at the iPhone 13
mini's Lock Screen size against its 160pt limit, with a small form for the
watch's Smart Stack (`FleetWatchCard`); its decision is drawn by
`WidgetDecisionCard`, the one amber element. What the card says — the hero,
the track's stage, the words — is `FleetCard`, beside the contract in
`SupermessageKit/Notifications` and tested in the Kit, because the extension
that draws it has no core to ask. Agents' faces are files the app keeps in
`<App Group>/avatars` (`AgentAvatarCache`): the core names the agent and the
file (`Core::agent_avatar`, `widget::avatar_file_name`), and an index maps
user id to file for the extension (`AgentAvatarStore`).

**Reproducing timeline scrolling without an account:** launch a Debug build
with `-fixtureTimeline` (a long local room, `Previews/ScrollFixture.swift`) and
run `SupermessageUITests/TimelineScrollTests` while recording the simulator
(`xcrun simctl io <device> recordVideo out.mp4`), then read the frames. The
2026-09-23 scroll bugs were found this way. Two rules they taught: never put
a SwiftUI animation (`.animation(value:)`, `withAnimation`) where it wraps the
whole list, and never let the list's cells lie under the navigation bar — a
hosted cell grows by whatever safe area it overlaps, and the list re-lays its
neighbours every frame.

`-fixtureStreaming` does the same for a streaming answer: the fixture room,
then an agent answer delivered a sentence every ~0.45s, as a Guild agent's
arrives. `SupermessageUITests/StreamingStutterTests` checks it through
`StreamProbe`, which compares where each visible cell is drawn with where the
layout put it. A third rule from that bug: a streaming cell's resize must not
animate. The list animates self-sizing by default, so every new line snapped
the history up and then glided it back. `TimelineCollection` lays out without
animation while a turn streams. The bug is invisible to layout, so measure it
on screen (presentation layer or video), not with `onGeometryChange`.

The app icon is generated, not hand-drawn. The mark's geometry lives in
`scripts/tokens/emit_mark.py` and its colours and icon grounds in
`design/tokens.toml` (`[brand]`); `python3 scripts/generate-tokens.py` writes
`assets/logo.svg`, every favicon, and Android's launcher-icon resources, and CI's
token job fails on drift. The rasters cannot be drawn on that runner, so
`python3 assets/build-icon.py` renders them by hand — the three variants iOS
asks for (light, dark and tinted) into `apple/Supermessage/Assets.xcassets`,
the desktop set in `src-tauri/icons`, and the landing page's
`apple-touch-icon.png` — and needs `librsvg` and ImageMagick
(`brew install librsvg imagemagick`). Read `emit_mark.py`'s doc comment before
changing the mark — it records why it is drawn rather than traced.

Design: `docs/superpowers/specs/2026-08-18-native-ios-app-design.md`.
The AgentPod event contract this client consumes: `docs/agentpod-events.md`.

## The Android app

Native Kotlin/Compose, not the Tauri webview path. `android/` is a three-module
Gradle build — `:core` (the FFI boundary: generated Kotlin bindings + jniLibs),
`:kit` (domain/state, no Compose dependency, enforced by two independent
checks), `:app` (Compose, the adaptive three-pane shell) — consuming the same
Rust core as iOS through the same UniFFI bindings. The shell picks pane count
from its own measured width, not from `WindowSizeClass`, for the reason
recorded at `directiveFor()` in `RootScaffold.kt`: the default directive ties
pane count to the real window instead of the width the shell was actually
given, which is the same substitution that put iOS's info panel off the side
of an iPad. Tests pass on both `supermessage-phone` and `supermessage-tablet`
AVDs, portrait and landscape.

`docs/superpowers/specs/2026-08-20-android-app-design.md` specs the module
layout and `docs/superpowers/specs/2026-08-20-android-scaffold-design.md`
specs the adaptive shell built on top of it; both are binding.
### Instrumented tests must be run under CI's conditions, not this machine's

Three device differences have each cost a CI round-trip on this repo, and all three were
findable locally:

| | local default | CI |
|---|---|---|
| timezone | Asia/Kolkata | UTC |
| screen | 1080x2400 | pinned `pixel_6`, previously unpinned |
| clipping | tall enough to hide the bug | not |

`scripts/android-ci-parity.sh` sets the emulator to CI's timezone and geometry. **Run it,
then run the suite twice — once at pixel_6 height and once at `wm size 1080x1280`.** A test
that only passes at one height is asserting on layout luck, and this repo has produced six
of them.

Two traps behind those failures, both worth knowing:

- **`onNodeWithText("2", substring = true)`** matched one node here and two on CI, because
  the timezone changed how a fixture timestamp rendered. A single-character substring
  matcher is almost always this bug waiting to happen.
- **`Box(Modifier.requiredSize(w, 800.dp))`** as a test shell is *taller than a short
  device*, so its content is clipped by the window and `performScrollTo` cannot reach it.
  Require the **width** — that is what `paneCountFor` reads — and let height follow the
  device.

And note the AVD cache key must contain every input that shapes the AVD. It did not contain
the profile, so pinning `profile: pixel_6` was silently ignored for a whole run: the cache
hit restored the old device and the create step was skipped.

### Changing the FFI surface changes **two** sets of checked-in bindings

Add or alter anything in `supermessage-ffi` and both the Kotlin **and** the Swift
bindings go stale. Both are committed; both are diffed by their own CI job. Regenerating
one and not the other is a mistake that has been made twice on this repo, and it does not
surface as a compile error — iOS fails its *runtime* checksum check
(`uniffi_..._checksum_constructor_core_new() != <n>`), which reads like a mystery.

**The Swift bindings can be regenerated on Linux**, even though the XCFramework cannot.
`uniffi-bindgen` reads crate metadata, which is platform-independent, so the host `.so`
works in place of the iOS library:

```bash
cargo build -p supermessage-ffi
STAGE=$(mktemp -d)
cargo run -q -p supermessage-ffi --bin uniffi-bindgen -- generate \
    --library target/debug/libsupermessage_ffi.so --language swift --no-format --out-dir "$STAGE"
mkdir -p "$STAGE/headers" && mv "$STAGE"/*.h "$STAGE/headers/"
cat "$STAGE"/*.modulemap > "$STAGE/headers/module.modulemap" && rm -f "$STAGE"/*.modulemap
rm -rf apple/Generated && cp -r "$STAGE" apple/Generated
```

Verified twice against a macOS CI run: the output is identical to what
`build-xcframework.sh` produces there. `--no-format` is what keeps it reproducible.

`scripts/build-android-libs.sh` builds the four ABIs and generates the
Kotlin — the same `#[uniffi::export]` definitions that produce the Swift, so
no new Rust is needed. The script runs green on this machine, unmodified:

```bash
cargo install cargo-ndk                                    # the one missing piece
export ANDROID_NDK_HOME="$HOME/Android/Sdk/ndk/29.0.14206865"
./scripts/build-android-libs.sh                            # ~15 min, four ABIs
```

**Run it in a fresh checkout before touching Gradle**, and again whenever the
FFI surface changes. The `.so` files are *not* in the repo — `.gitignore` drops
`android/core/src/main/jniLibs/`, because they are 362MB across four ABIs and
the x86 slice alone is over GitHub's 100MB per-file limit. A clone therefore
has the generated Kotlin but no libraries behind it, and Gradle never invokes
cargo, so the missing half shows up as a link error at runtime rather than as a
build failure. The generated Kotlin *is* checked in, exactly as the generated
Swift is, and for the same reason: it is the boundary's shape, and a moved API
should appear in review.

**Every Gradle command below runs from `android/`, not the repo root** — it is
its own Gradle project, separate from the pnpm/cargo one at the top of this
file:

```bash
cd android
./gradlew test                                    # :core and :kit unit tests (JVM, no emulator)
./gradlew :app:testDebugUnitTest                   # :app unit tests (JVM, no emulator)
./gradlew :core:connectedDebugAndroidTest          # :core instrumented tests (needs a device)
./gradlew :app:connectedDebugAndroidTest           # :app instrumented tests (needs a device)
```

`:kit`'s tests are JVM-only, but a handful (`RosterArrangementTest`) call the
real Core rather than just constructing its plain data classes — that is
what makes `RosterArrangement` thin instead of a second copy of the roster's
rules. Reaching Rust from a desktop JVM test needs a *host* build, distinct
from the four cross-compiled `.so`s above: `target/debug/libsupermessage_ffi.so`,
which `./gradlew test` does not build for you any more than it builds the
Android ABIs.

```bash
cargo build -p supermessage-ffi                    # once, or whenever the FFI surface changes
```

Skip this and run `:kit:test` anyway and it **fails**, not skips — same
posture as the missing-`.so` check above, for the same reason: a quiet skip
here would mean these tests silently stop running in CI and nobody notices.
The failure names the exact file and the exact command. If you deliberately
don't want to build Rust right now, `-Pkit.allowMissingHostCore=true` opts
out and skips those tests instead, saying so in the skip message.

The instrumented suites need a running device or emulator (`adb devices`).
Available AVDs: `supermessage-tablet` (800dp portrait / 1280dp landscape),
`supermessage-phone` (411/914dp), `supermessage-16k` (411/923dp) — the shell's
pane-count tests are written to be device-independent (`requiredSize`, not
`size`; bounds compared against the shell's own rect, not the device's), so
any of them should pass any of these tests, but the tablet is the one that
exercises three panes.

Two things there that are easy to get wrong and expensive to find later. Play
requires 16 KB page support, which needs *both* halves — ring as the active
provider (`core::tls`, done) and `-Wl,-z,max-page-size=16384` at link time (in
the script). And `gen/android/` is the Tauri webview path, which is closer to
working and is deliberately **not** the plan; the spec says why.

## Testing strategy

`cargo test --workspace` covers core, FFI and desktop tests; `pnpm test` runs
the frontend Vitest suite. A bare Cargo command from `src-tauri` selects only
the shell and does not run its dependencies' unit tests.

During the shared view-model migration, the
render classification, rich-text parsing, the custom-event registry, room
identity, matrix-link parsing, mention collection, previews and affordances
all moved into the core, taking their tests with them, so iOS and Android
cannot disagree with this app about any of them. CI selects jobs by changed paths and runs workspace tests,
`clippy -D warnings`, frontend checks and a dependency-licence gate when their
inputs change. Report actual commands and results rather than fixed test counts.

### A test that has never failed is not yet a regression test

This is the single most repeated defect on this project. **Four separate
times** a test was written, shipped green, and later shown to pass against a
deliberately broken implementation. In every case the code happened to be
correct and the test was worthless — which is worse than no test, because it
buys unearned confidence and stops the next person looking.

The failures were not careless. Each was a plausible-looking assertion:

- An assertion that was a *tautology* — `[...s].join("") === s` holds for every
  string, including one containing the lone surrogate it was meant to catch.
- An assertion whose *fixture masked the clause under test* — a date-divider
  case that broke a sender-run on a mismatched sender, so the kind check it
  claimed to verify never ran.
- An assertion against a bound that could not be crossed — the naive cut landed
  exactly on a code-point boundary because the limit was even and the character
  two units wide.
- An assertion whose outcome depended on the *scheduler* — `tokio::select!`
  randomises branch order, so a sequence-continuity test sometimes exercised
  the path where a restarted counter still looks correct.

So: **mutate the implementation, watch the test fail, restore, and record what
you saw.** For anything touching ordering, concurrency or a boundary, run the
mutated version several times — the scheduler case passed on some runs and not
others, and one green run proves nothing. Falsification is the standard here,
not thoroughness.

Two quality requirements from `docs/tech-stack.md` shape the rest:

- **Per-engine visual QA** across WebKit (iOS/macOS), WebView2 (Windows), and WebKitGTK (Linux, including the oldest supported distro version).
- A **native-feel behavior budget** (non-negotiable checklist): iOS keyboard webview-resize fix, safe-area handling, haptics via `tauri-plugin-haptics`, native popup context menus (no HTML dropdowns for OS-level actions), platform scrollbar discipline, system font stacks/Dynamic Type, strict `user-select` discipline.

Already honored in `src/app.css` and `src/app.html`: `viewport-fit=cover` plus
`--inset-*` safe-area variables, per-platform system font stack, and
`user-select` off on chrome / on for `.selectable` content. The rest is open.

## Security and license considerations

- **Dependency licenses:** all runtime dependencies must be permissively
  licensed (MIT / Apache-2.0 / BSD) **or MPL-2.0 used unmodified**. MPL-2.0 is
  file-level copyleft: it obliges publishing changes to those files and
  explicitly permits combination into a larger work under other terms. Thirteen
  MPL-2.0 crates arrive unavoidably with matrix-sdk (`eyeball`, `eyeball-im`,
  `imbl`, `imbl-sized-chunks`, `bitmaps`, `readlock`, `readlock-tokio`,
  `as_variant`) and Tauri (`cssparser`, `cssparser-macros`, `dtoa-short`,
  `selectors`, `option-ext`). **Strong and network copyleft (GPL / AGPL /
  LGPL) remain banned** — that requirement is what eliminated
  Flutter/matrix-dart-sdk and trixnity. If you modify an MPL-2.0 file, publish
  the change.
- **AGPL projects are reference-only, never copy code:** Element X apps, trixnity-messenger/Tammy, mautrix. If an Application Service bridge is ever co-designed, prefer Ruma/ruma-appservice (MIT); avoid mautrix (AGPL).
- **The push gateway is the AgentPod hub's own** (operator decision of 2026-09-28), not Sygnal, whose maintained element-hq form is AGPL-3.0. It is infrastructure, not a dependency — the client never talks to it (the homeserver POSTs to it); the client only registers an `event_id_only` pusher naming it.
- E2EE via vodozemac only; never hand-roll cryptography. Note the product call (docs/positioning.md): org rooms are unencrypted by design (knowledge extraction, AS-bridge incompatibility); E2EE stays available for external/DM contexts but is not on the critical path.
- Push content is fetched and decrypted by the app itself (`event_id_only` pushes) — do not route message content through the push gateway. **One deliberate exception** (operator, 2026-09-29): the hub's fleet Live Activity pushes carry agent names, the current step, and a pending decision's question and options in plaintext through Apple, because a Live Activity cannot fetch and decrypt anything itself. Nothing else a person or agent wrote may be added to those pushes without the same kind of decision.

## Original milestone sequence (historical planning context)

These are the original stages, not a current completion checklist. Native
mobile implementations supersede the webview/Framework7 proposals below; use
the README capability table and source for present behavior.

- **M0 — spine:** Tauri scaffold; Rust core syncs a real account on `id.agentpod.dev` (password login); Svelte stores mirror room list/timeline; virtua message list; send/receive plaintext. Dogfood immediately against real agent users.
- **M1 — agent-aware client:** custom event rendering framework + schema drafts (card/run/permission/station), deep links, graceful plain-text fallback. E2EE is "available, not blocking".
- **M2 — daily driver:** media, replies/reactions/edits, receipts/typing, iOS keyboard fix, Android 16KB/ring fix, Framework7 mobile skin + desktop skins.
- **M3 — push + approvals:** a push gateway (in the event, the AgentPod hub's own rather than Sygnal — 2026-09-28); FCM/APNs; Superpipeline gate notifications → Matrix → approve/reject end-to-end; then iOS NSE.
- **M4 — mission surfaces:** spaces/mission rooms, presence-from-org-state, fleet event rooms, multi-account, settings polish, store submissions.

## Known risks to keep in mind when writing code

- Native mobile lifecycle, background execution and push need platform-specific validation. The current iOS app uses SwiftUI, so old WKWebView keyboard proposals do not describe its UI.
- aws-lc-rs crashes on Android 16KB-page devices ([matrix-rust-sdk#6442](https://github.com/matrix-org/matrix-rust-sdk/issues/6442), still open as of Aug 2026). **The `ring` backend cannot be selected purely by features:** matrix-sdk (0.18, and still 0.19.1 through its default `rustls-aws-lc-rs`) depends on `reqwest` with its `rustls` feature, which resolves to `__rustls-aws-lc-rs` and turns on `rustls/aws_lc_rs`. Cargo features are additive, so aws-lc-rs is compiled in no matter what this crate declares. The mitigation is runtime, in `crates/supermessage-core/src/tls.rs`: we also enable `rustls/ring` and install ring as the process-wide provider at the top of `run()`. This is also load-bearing for correctness — with two providers compiled in, rustls has no implicit default and `ClientConfig::builder()` panics unless one is installed. **Anything that constructs TLS must run after `install_ring_provider()`.** Verify on a real 16KB-page device at M2; if it still crashes, the remaining lever is a `[patch.crates-io]` forcing reqwest's `rustls-no-provider` feature.
- IPC cost of streaming timelines to the webview — use windowed/delta updates.

## Related repositories (not part of this workspace's code)

The suite's other surfaces live in sibling repos: **AgentPod** (fleet console/node-agent, agents already have Matrix accounts on `id.agentpod.dev`) and **Superpipeline** (cards/tasks/runs/gates, REST+MCP, approvals, notifications). supermessage integrates with them via links, projections, and the Matrix room/event IDs — it must not own their state.

## Native verification workflow

For a native parity, generated-binding, or platform-verification task, use the
[repository-owned verification skill](.agents/skills/sjl-native-verification/SKILL.md).
It follows the boundaries above and records the actual evidence available for
each host. This candidate skill does not establish a new supported platform or
a completed device test by being present in the checkout.
