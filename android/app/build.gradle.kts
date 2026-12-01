import java.time.Duration

plugins {
    alias(libs.plugins.android.application)
    // No org.jetbrains.kotlin.android here: AGP 9.3.1 (this repo's version, per
    // Task 1's catalog) has built-in Kotlin support, and applying the separate
    // Kotlin Gradle plugin on top of it is a hard configuration error as of
    // AGP 9.0. See :core's build file, which established this pattern first.
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.roborazzi)
}

/**
 * The lowest version code this project will ever emit.
 *
 * Bump it when a build has shipped with a higher number from CI and the repo
 * should not be able to go backwards — it is a floor, not the value used.
 */
// Plain `val`, not `const val`: a .kts script body is a function body, and
// Kotlin allows `const` only at true top level or in an object.
val VERSION_CODE_FLOOR = 13

android {
    namespace = "dev.supermessage"
    compileSdk = 36

    defaultConfig {
        // NOT dev.supermessage.app — that is the Tauri build's id, and reusing
        // it means the two cannot be installed side by side.
        applicationId = "dev.supermessage"
        minSdk = 31
        targetSdk = 36
        // The build number, and the same rule iOS uses.
        //
        // Play rejects an upload whose versionCode it has already seen, and
        // #35 flagged that nothing enforced the increase — a human
        // remembering to bump a counter is a release rejected at the worst
        // moment. CI passes the run number; `coerceAtLeast` keeps the
        // committed value an actual floor rather than a comment claiming to
        // be one, which is the exact bug the iOS workflow shipped with and
        // had to fix.
        //
        // A local build with nothing set gets the floor, so `assembleDebug`
        // needs no environment.
        versionCode = maxOf(
            System.getenv("ANDROID_VERSION_CODE")?.toIntOrNull() ?: 0,
            VERSION_CODE_FLOOR,
        )
        versionName = "0.1.11"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    // Signing for release, from the environment and nowhere else.
    //
    // No keystore path, alias or password appears in this file or anywhere in
    // the repository. When the environment is unset — every local build, and
    // every CI job that is not a release — `findByName` returns null, the
    // release build type is simply unsigned, and `assembleDebug` is
    // unaffected. A missing secret therefore produces an unsigned artifact
    // that Play refuses, rather than a build that fails confusingly.
    //
    // This is the *upload* key, not the app signing key. Play App Signing
    // holds the latter, which means a leaked upload key is rotated through
    // the Play Console rather than being the end of the application's
    // identity — unlike iOS, where the distribution key is the real one.
    signingConfigs {
        val keystorePath = System.getenv("ANDROID_KEYSTORE_PATH")
        if (keystorePath != null) {
            create("upload") {
                storeFile = file(keystorePath)
                storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("ANDROID_KEY_ALIAS") ?: "upload"
                keyPassword = System.getenv("ANDROID_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("upload")
            // Minification stays off, for the reason the debug dependency
            // block a few lines down already gives: this project ships a
            // UniFFI boundary reached reflectively through JNA, and R8 cannot
            // see those call sites. Turning it on is a real size win and a
            // real risk, and it wants its own change with its own testing
            // rather than riding along with the first release.
            isMinifyEnabled = false
        }
    }

    buildFeatures { compose = true }

    // Robolectric needs the merged resources to inflate anything.
    testOptions { unitTests { isIncludeAndroidResources = true } }

    // The debug APK bundled all four ABIs' copies of libsupermessage_ffi.so
    // (matrix-sdk's dependency tree, ~100MB per ABI unstripped) into one
    // 595MB file. Splitting gives each ABI its own APK — the one a tester
    // installs carries only the .so it can actually run — while the
    // universal APK is kept too, since dropping it costs nothing but a
    // slightly longer `assembleDebug` and it is still the only option for an
    // ABI nobody thought to name here.
    //
    // No per-ABI versionCode override (the usual companion to this block,
    // via applicationVariants.all { outputs... }): that scheme exists so the
    // Play Store can tell a device which of several same-versionCode APKs to
    // serve, and it applies to *APKs*. The Play release is an App Bundle,
    // which splits by ABI on Google's side from a single artifact, so the
    // scheme is unnecessary there too. These splits remain what a human
    // sideloads: `assembleDebug` still yields one APK per ABI plus a
    // universal one.
    splits {
        abi {
            isEnable = true
            reset()
            include("arm64-v8a", "armeabi-v7a", "x86_64", "x86")
            isUniversalApk = true
        }
    }

    // No explicit sourceSet wiring: AGP 9's built-in Kotlin support
    // auto-discovers src/main/kotlin, src/test/kotlin and src/androidTest/kotlin
    // (this repo's AGP 9.3.1). The old AndroidSourceSet.kotlin.srcDir()
    // accessors throw a ClassCastException against this AGP's source set type
    // — the same failure :core's and :kit's build files document.

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }
    // No kotlin { jvmToolchain(21) }: :core and :kit express the target level
    // once, via compileOptions above, and this module matches them.
}

// Resolves the JNA jar exactly as published, with no artifact transform in
// the way. `isTransitive = false` because only the one artifact is wanted —
// its dependencies already arrive through :core.
val jnaUntransformed = configurations.create("jnaUntransformed") {
    isTransitive = false
}

dependencies {
    implementation(project(":kit"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)

    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    // Both tooling artifacts are debug-scoped, and the two halves of that are
    // one decision rather than two.
    //
    // `ui-tooling-preview` was `implementation`, so the annotation shipped in
    // release. It can only move here because the @Preview functions live in
    // `src/debug/kotlin` — a preview in `src/main` would no longer compile.
    // `ui-tooling` is the renderer, which this project never declared at all;
    // without it a @Preview is an annotation nothing draws.
    //
    // R8 was never going to save this: there is no `buildTypes` block in this
    // file, so minification is off and "ship it and let R8 strip it" would
    // have stripped nothing.
    debugImplementation(libs.compose.ui.tooling)
    debugImplementation(libs.compose.ui.tooling.preview)
    implementation(libs.compose.material3)
    // The design language's icon rule: each platform draws from its own
    // system set — SF Symbols on iOS, Material here. Before this, Android had
    // no icons at all: the jump-to-newest control was `Text("↓")`, a body-font
    // arrow that scaled with `fontScale` and outgrew its own button.
    implementation(libs.compose.material.icons)
    implementation(libs.material3.adaptive.navigation.suite)
    implementation(libs.adaptive)
    implementation(libs.adaptive.layout)
    implementation(libs.adaptive.navigation)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.datastore.preferences)
    // Background push (M6 Task 4): the distributor wakes SupermessagePushService.
    implementation(libs.unifiedpush.connector)
    // The home-screen widgets (M7 Android): Glance draws what the core's
    // `widgetView` says. The previews are debug-only, like Compose's.
    implementation(libs.glance.appwidget)
    debugImplementation(libs.glance.preview)
    debugImplementation(libs.glance.appwidget.preview)
    testImplementation(libs.glance.appwidget.testing)
    implementation(libs.androidx.work.runtime)
    // The process's own foreground/background (Apache-2.0, androidx; the pin of the other
    // lifecycle libraries): the widgets' recap follows the app, not an Activity.
    implementation(libs.androidx.lifecycle.process)

    // `StubCore`, which every FakeCore in this module extends. See :kit's
    // build file for why it is a test fixture and not a test source file.
    testImplementation(testFixtures(project(":kit")))
    androidTestImplementation(testFixtures(project(":kit")))

    testImplementation(libs.junit)
    // SessionViewModelTest drives suspend functions via runTest — kotlinx's
    // own test dispatcher, not this repo's real Dispatchers.IO. :kit exposes
    // kotlinx-coroutines-core transitively (its api dependency), but not the
    // test artifact, so :app needs its own like :kit's test source does.
    testImplementation(libs.kotlinx.coroutines.test)
    testImplementation(libs.robolectric)
    testImplementation(libs.androidx.work.testing)
    testImplementation(libs.roborazzi)
    testImplementation(libs.roborazzi.compose)
    testImplementation(libs.roborazzi.preview.scanner)
    testImplementation(libs.composable.preview.scanner)
    testImplementation(platform(libs.compose.bom))
    testImplementation(libs.compose.ui.test.junit4)

    // JNA's own bootstrap library, on the test classpath *untransformed*.
    //
    // Three previews reach a type whose class initialiser loads the core —
    // AccountPanel's and NewRoomPanel's — and on a host JVM `Native.load`
    // looks for `libjnidispatch.jnilib` as a classpath **resource**.
    //
    // A plain `testImplementation(libs.jna)` is not enough here, which cost a
    // run to establish. Two JNA artifacts reach an AGP unit-test classpath and
    // neither carries the native: `:core`'s `jna@aar` never had it, because an
    // AAR packages native code as Android jniLibs — and the plain jar arrives
    // as `jna-5.17.0-runtime.jar`, an AGP-transformed copy with the
    // `com/sun/jna/**` natives stripped. Both were checked; both contain zero
    // entries matching `jnidispatch`.
    //
    // So the jar is resolved through a configuration of its own and added as a
    // *file*, which no artifact transform touches.
    jnaUntransformed(libs.jna)
    testRuntimeOnly(files(jnaUntransformed))

    androidTestImplementation(libs.androidx.test.junit)
    // androidx.test.ext:junit 1.2.1 no longer pulls in androidx.test:runner
    // transitively (see :core's build.gradle.kts) — the class named by
    // testInstrumentationRunner above. :app currently gets it transitively
    // through compose-ui-test-junit4, but that is not this module's own
    // dependency to rely on; declared explicitly, as :core does.
    androidTestImplementation(libs.androidx.test.runner)
    androidTestImplementation(platform(libs.compose.bom))
    androidTestImplementation(libs.compose.ui.test.junit4)
    debugImplementation(libs.compose.ui.test.manifest)
}

// The framework jar Robolectric runs SDK 35 on, resolved by Gradle and copied
// to the one directory Robolectric's offline mode reads, under the file name
// it looks for (`<artifact>-<version>.jar`, which is Gradle's own name for it).
// Only SDK 35's jar is there, so a test asking for another SDK fails offline
// too; add that SDK's jar to the configuration with it.
val robolectricAndroidAll = configurations.resolvable("robolectricAndroidAll") {
    isTransitive = false
}
dependencies { add("robolectricAndroidAll", libs.robolectric.android.all) }
val robolectricJars = tasks.register<Sync>("robolectricJars") {
    from(robolectricAndroidAll)
    into(layout.buildDirectory.dir("robolectric-jars"))
}

// Hands the directory to Robolectric as a tracked input: a different jar
// reruns the tests, and the path, which differs between checkouts, is not part
// of the build-cache key (only the jar's name and content are).
abstract class RobolectricOffline : CommandLineArgumentProvider {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val jarDir: DirectoryProperty

    override fun asArguments() = listOf(
        "-Drobolectric.offline=true",
        "-Drobolectric.dependency.dir=${jarDir.get().asFile.absolutePath}",
    )
}

// Points JNA at a *host* build of libsupermessage_ffi for :app's unit tests,
// the same way :kit's build file does and for the same reason: the
// Android-ABI .so's under core/src/main/jniLibs cannot be loaded by a desktop
// JVM, and Cargo — never this Gradle build — produces the host one at the
// workspace's target/debug.
//
// :app needs it because PreviewScreenshotTest renders every @Preview, and a
// few of those reach a type whose class initialiser loads the core.
tasks.withType<Test>().configureEach {
    // A hung test (a worker waiting on a scheduler that never runs, say) fails the
    // task instead of holding the machine-wide lock for as long as it likes.
    // The whole suite takes minutes; Robolectric cannot take a per-test timeout
    // (it needs the main thread), so the bound is on the task.
    timeout.set(Duration.ofMinutes(20))

    // The previews used to be opt-in, because rendering them took 31 minutes
    // on CI. That was never the rendering: 41 of the 48 draw in under a
    // second and the median is 0.3s. Seven were spinners that never settle,
    // and one of those ran for 2h18m on its own. With those excluded — see
    // PreviewScreenshotTest.NEVER_SETTLES — the suite is **24 seconds**, so
    // it runs everywhere, always, and gates every pull request.
    maxParallelForks = (Runtime.getRuntime().availableProcessors() / 2).coerceAtLeast(1)

    // UTC, so a rendered clock does not depend on where the machine is.
    //
    // The baseline's first run on CI failed six frames, and the diff images
    // showed the whole difference was `11:30 PM` against `6:00 PM` — this
    // machine is IST, the runner is UTC. `TimelineRow` formats an absolute
    // `timestampMs` through the *default* zone, so a reference recorded here
    // can never match one verified there.
    //
    // The fixtures' relative times were already made deterministic by passing
    // a fixed `Instant` for `now`; this is the half that was missed, and it
    // was invisible until the gate ran somewhere other than where it was
    // recorded.
    systemProperty("user.timezone", "UTC")

    // Coroutine debug mode off, and it is worth an order of magnitude.
    //
    // kotlinx.coroutines turns it on under tests, and it renames the thread
    // on **every dispatch** so a stack trace can say `@coroutine#1`. That is
    // a native call. A Compose animation dispatches per simulated frame, and
    // Robolectric's clock has no real delay between frames — so a preview
    // showing a spinner pays `Thread.setNativeName` millions of times.
    //
    // Measured on `ComposerSending`, which shows a CircularProgressIndicator:
    // **2 hours 18 minutes with it on, about 90 seconds with it off.** The
    // other pathological cost in that loop is Robolectric's own
    // ShadowDisplayEventReceiver doing a `Class.forName` per vsync, which is
    // not ours to fix — but it is affordable once this one is gone.
    //
    // The previews in NEVER_SETTLES stay excluded regardless: a spinner has
    // no canonical frame. What this changes is the blast radius of getting
    // that list wrong — with debug off, such a preview fails in ninety
    // seconds with an idle timeout instead of burning a CI job for hours.
    systemProperty("kotlinx.coroutines.debug", "off")

    systemProperty(
        "jna.library.path",
        layout.projectDirectory.dir("../../target/debug").asFile.absolutePath,
    )

    // Robolectric runs offline, on the framework jar Gradle fetched (above).
    //
    // Left to itself, Robolectric downloads that jar from Maven Central as the
    // tests start, into a ~/.m2 that a fresh CI runner does not have. Seven of
    // about forty-five CI runs to 2026-11-28 failed every test class at
    // MavenArtifactFetcher with an IOException, and each passed on a rerun.
    // Gradle retries a download on a transient network error, and keeps the
    // jar in its dependency cache, which setup-gradle carries between CI runs.
    // A Robolectric bump or an SDK without its jar fails here at once ("Path
    // is not a file: …robolectric-jars/…"), never falling back to the network.
    jvmArgumentProviders.add(
        objects.newInstance<RobolectricOffline>().apply {
            jarDir.fileProvider(robolectricJars.map { it.destinationDir })
        },
    )
}

// A one-line check that the version code rule behaves, without needing an
// AAB, the JNI libs, or a Play account:
//
//     ./gradlew -q :app:printVersion
//     ANDROID_VERSION_CODE=42 ./gradlew -q :app:printVersion
//
// It exists because the rule is `maxOf(env, floor)` and both halves are easy
// to get backwards — the iOS workflow shipped with exactly that bug, claiming
// a floor it did not enforce.
tasks.register("printVersion") {
    val code = android.defaultConfig.versionCode
    val name = android.defaultConfig.versionName
    doLast { println("versionCode=$code versionName=$name") }
}
