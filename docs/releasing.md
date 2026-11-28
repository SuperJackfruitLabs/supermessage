# Releasing

Three platforms, three paths, and one rule they share: **a build number is
spent the moment a store accepts it.** Apple and Google both reject a number
they have seen before, so every upload here is opt-in rather than the tail of
a command.

| Platform | Workflow | Trigger |
|---|---|---|
| Desktop — macOS, Linux, Windows | `ci.yml` `desktop` builds on every push to main; `release.yml` releases them | tag `v*`, or dispatch with a tag |
| Android — signed release APKs on the GitHub release | `ci.yml` `android-apks` builds on every push to main; `release.yml` releases them beside the desktop installers | tag `v*`, or dispatch with a tag |
| iOS — TestFlight | `testflight.yml` | dispatch, upload off by default |
| Android — Play internal | `play.yml` | dispatch, upload off by default |

## Desktop

Every push to `main` builds the desktop installers in CI's `desktop` job
(macOS universal `.dmg` and `.app.tar.gz`, Linux `.deb`, `.rpm` and
`.AppImage` on 22.04's glibc, Windows `.msi` and `.exe`) and keeps them as
`desktop-<target>-<sha>` artifacts for 30 days. The same push builds the
Android release APKs (CI's `android-libs` cross-compiles the core for the four
ABIs, `android-apks` assembles the `release` build type, signs it with the
upload keystore from `ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD`,
the same signing config `play.yml` uses, and checks each APK is signed, not by
a debug key, and not debuggable) and keeps the four per-ABI ones as one
`android-apks-<sha>` artifact for 30 days, named
`supermessage_<versionName>_android-<abi>.apk`. Without the keystore the job
fails and uploads nothing; it never publishes an unsigned or debug APK. A `v*` tag runs the suite's
shared release workflow (`.github/workflows/release.yml`, settings in
`.github/release-config.json`): it refuses a tag whose commit is not on
`main` or whose main CI run did not pass, and, through SuperMessage's own
check hook (`.github/release/check.sh`), one whose run lacks any of those
artifacts (three desktop, one Android) or let them expire. It fetches every
artifact of that run whose name ends in the commit sha
(`"artifact": "*-{sha}"`) without rebuilding, adds `SHA256SUMS` and a
provenance attestation for each, writes the notes (a summary, this version's section of `CHANGELOG.md` and the
grouped commits) and publishes the release as `SuperMessage vX.Y.Z`. The
installers are unsigned: macOS Gatekeeper and Windows SmartScreen warn on
first run until signing is set up. The APKs are for sideloading; releases up
to v0.1.6 carried the debug build, which a release-signed APK cannot install
over without uninstalling first. Re-run a release for an existing tag with
`gh workflow run release.yml --ref vX.Y.Z -f tag=vX.Y.Z`. The tag does not
touch TestFlight or Play: those uploads stay manual, below.

## 1. Build numbers

`CFBundleVersion` and `versionCode` both come from `github.run_number`,
floored at the value committed in `apple/project.yml` and
`android/app/build.gradle.kts`. One counter for both, so "build 7" names one
release rather than two unrelated artifacts.

The floor is a floor, not the value used. It exists because `run_number`
starts at 1 for a new workflow and would otherwise ship a number below one
already spent — the iOS workflow shipped with exactly that bug and had to be
fixed before the first upload. Check the rule locally:

    cd android && ./gradlew -q :app:printVersion
    ANDROID_VERSION_CODE=42 ./gradlew -q :app:printVersion

## 2. iOS

Signing is **manual**, not automatic, and that is deliberate: `automatic`
makes Xcode insist on cloud signing, which needs a cloud-managed distribution
certificate. This team's was created the ordinary way, so Xcode refuses with
`Cloud signing permission error` and — misleadingly — `No profiles were
found`, even when the profile exists and is ACTIVE.

So both halves of the identity come from the runner: the `Apple Distribution`
certificate from `IOS_DIST_P12_BASE64`, and the profile from
`IOS_PROFILE_BASE64`. Nothing is fetched during export, so nothing can be
refused.

**The profile expires 2027-08-31.** Rotating it is manual, and is the price
of an export that works. Regenerate through the App Store Connect API with
the team key, then replace the secret.

The job selects the **newest Xcode on the image** rather than pinning one.
Apple raises the SDK floor roughly yearly — an upload was refused for being
built with iOS 18.5 when 26 had become the minimum — and an image update
should absorb that rather than another failed upload.

## 3. Android

Play App Signing holds the real key; what is in secrets is the **upload**
key. A leaked upload key is rotated through the Play Console, unlike iOS,
where the distribution key is the identity itself.

`isMinifyEnabled = false`, deliberately. This project reaches its UniFFI
boundary reflectively through JNA, and R8 cannot see those call sites.
Enabling it is a real size win and a real risk, and wants its own change.

## 4. What a person still has to do

Neither store lets an API create the app record, and both have product
decisions behind the release:

- **App Store Connect** — the record exists (`SuperMessage - Matrix`).
- **Play Console** — the record must be created, plus the declarations Google
  requires before *any* track publishes, internal included: privacy policy
  URL, data safety form, content rating, target audience.
- **A Play service account** — Google Cloud project, service account, the
  Android Publisher API enabled, and access granted in the Play Console.
  `PLAY_SERVICE_ACCOUNT_JSON` holds its key.

## 5. Beta to production

**Promotion never rebuilds.** The same bytes that were tested are the bytes
that ship — select the TestFlight build and submit it, or promote the AAB
from internal to production. Not every tag is promoted, and gaps in shipped
versions are normal.

Review latency differs by roughly a day between the stores, so use **hold for
manual release after approval** on both and release together, rather than
letting Android ship first.

**Production is blocked on #60** — App Review requires a way to report
content and block users for anything carrying user-generated content, and a
Matrix client is squarely that. TestFlight *internal* needs none of it, which
is why iOS is shipping today.

Where #60 stands (2026-09-27): the core and FFI can block (`m.ignored_user_list`)
and report messages, rooms and users; **iOS** has the UI — Report… on a
message, block/report on a room's members, Report room… beside Leave and on
an invitation, a Blocked list and Help & support / Terms links in Account.
`supermessage.dev/support` and `/terms` publish the contact address, the
24-hour response commitment and the zero-tolerance clause. Still open before
production: **Android UI** (a follow-up issue), **terms acceptance at first
sign-in**, and confirming `support@superjackfruit.com` receives mail.
