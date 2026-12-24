import java.time.Duration

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
}

// "fake" (simulated camera, default) or "core" (dtt-core through UniFFI). See gradle.properties.
val cameraBackend = providers.gradleProperty("dtt.camera").getOrElse("fake")
require(cameraBackend == "fake" || cameraBackend == "core") { "dtt.camera must be fake or core" }

android {
    namespace = "dtt.a800s"
    compileSdk {
        version = release(libs.versions.compileSdk.get().toInt()) {
            minorApiLevel = libs.versions.compileSdkMinor.get().toInt()
        }
    }
    buildToolsVersion = libs.versions.buildTools.get()

    defaultConfig {
        applicationId = "dtt.a800s"
        minSdk = libs.versions.minSdk.get().toInt() // WifiNetworkSpecifier is API 29
        // Must stay >= 31: AOSP only grants a local-only secondary STA (STA+STA) to apps targeting S+.
        targetSdk = libs.versions.targetSdk.get().toInt()
        // Release builds take both from the tag: -Pdtt.versionCode=10200 -Pdtt.versionName=1.2.0
        // (tools/release/version.sh, RELEASING.md). Local and CI debug builds keep 1 / 0.1.0.
        versionCode = providers.gradleProperty("dtt.versionCode").map(String::toInt).getOrElse(1)
        versionName = providers.gradleProperty("dtt.versionName").getOrElse("0.1.0")
        buildConfigField("String", "CAMERA_BACKEND", "\"$cameraBackend\"")
        buildConfigField("String", "MAPLIBRE_VERSION", "\"${libs.versions.maplibre.get()}\"")
        // Where the app finds its own and the camera's updates: the GitHub Releases of this
        // repository (app/README.md "Updates"). The one place the slug lives.
        buildConfigField("String", "UPDATE_REPO", "\"dtechterminal/dtt-os-a800s\"")
        // Only the ABIs dtt-core is built for (core/README.md); JNA ships more, which would load
        // JNA but not libdtt_core.
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }

    // Two Android Auto entries need two packages (Android Auto lists one app per package, and
    // prefers a Car App Library service over a media service in the same package):
    // - full: the phone app; in the car "A800S rear", the media card and player (RearMediaService).
    // - live: "A800S live", only the live view on the car's map surface (LiveCarAppService). It
    //   has no camera link of its own: it streams from the full app's LiveBridgeProvider.
    // Same code and signing key; each flavour's manifest declares only its own components.
    flavorDimensions += "app"
    productFlavors {
        create("full") {
            dimension = "app"
            isDefault = true
        }
        create("live") {
            dimension = "app"
            applicationId = "dtt.a800s.live"
        }
    }

    buildTypes {
        release {
            // R8 (full mode, the AGP default) shrinks, optimises and obfuscates the code, then
            // unused resources are dropped. Keep rules: proguard-rules.pro here, core-bridge's
            // consumer-rules.pro (UniFFI, JNA) and the rules the libraries ship (MapLibre, Media3,
            // Car App Library, Glance, kotlinx.serialization). See docs/research/toolchain.md.
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    // The simulated camera's generated sample frames (labelled SIMULATED) ship only in the fake
    // build; the real build has no sample pictures to fall back to.
    if (cameraBackend == "fake") {
        sourceSets["main"].assets.directories += "src/simulated/assets"
    }
    compileOptions {
        val v = JavaVersion.toVersion(libs.versions.jvm.get())
        sourceCompatibility = v
        targetCompatibility = v
    }
    // The language can be chosen in the app: a bundle must carry all of them.
    bundle { language { enableSplit = false } }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    testOptions {
        unitTests {
            // View-model tests run on the JVM against android.jar stubs; they touch no Android API.
            isReturnDefaultValues = true
            all {
                it.useTestNG()
                it.testLogging {
                    events("failed")
                    exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
                }
                // A runaway coroutine test must fail the build, not hang it.
                it.timeout.set(Duration.ofMinutes(5))
            }
        }
    }
    lint {
        lintConfig = file("lint.xml")
        abortOnError = true
        warningsAsErrors = false
        checkDependencies = false
    }
}

/**
 * Files for the camera that the repository keeps outside the app, carried as assets/[folder]/, so
 * there is one copy of each binary. A checkout without them builds an app that sends none.
 */
abstract class CarriedAssets : DefaultTask() {
    @get:Input
    abstract val folder: Property<String>

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val packs: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val out: DirectoryProperty

    @TaskAction
    fun copy() {
        val dir = out.get().asFile.resolve(folder.get())
        dir.deleteRecursively()
        dir.mkdirs()
        packs.files.filter { it.isFile }.forEach { it.copyTo(dir.resolve(it.name)) }
    }
}

/** The speed-camera alert voices (API §18.2); without one the camera chimes. */
val speedcamVoice = tasks.register<CarriedAssets>("speedcamVoiceAssets") {
    folder = "speedcam"
    packs.from(fileTree(rootDir.resolve("../voice/packs")) { include("speedcam-*.dttvoice") })
}

/** The languages of the camera's screen (API §10.8), made by `shell-sim --language-packs`; its firmware has English only. */
val screenLanguages = tasks.register<CarriedAssets>("screenLanguageAssets") {
    folder = "screen"
    packs.from(fileTree(rootDir.resolve("../shell/packs")) { include("*.dttlang") })
}

androidComponents {
    // Only the phone app talks to the camera; the live package carries nothing for it.
    onVariants(selector().withFlavor("app" to "full")) { v ->
        v.sources.assets?.addGeneratedSourceDirectory(speedcamVoice, CarriedAssets::out)
        v.sources.assets?.addGeneratedSourceDirectory(screenLanguages, CarriedAssets::out)
    }
    // The live package never loads dtt-core or MapLibre (it draws decoded video only), so it ships
    // no native libraries; and its code is the full app's, so the full flavour's unit tests cover it.
    beforeVariants(selector().withFlavor("app" to "live")) { v ->
        v.hostTests[com.android.build.api.variant.HostTestBuilder.UNIT_TEST_TYPE]?.enable = false
    }
    onVariants(selector().withFlavor("app" to "live")) { v ->
        v.packaging.jniLibs.excludes.add("**/*.so")
    }
}

dependencies {
    implementation(project(":camera"))
    implementation(project(":core-bridge"))

    // All Apache-2.0 (AndroidX, Kotlin, kotlinx). The Car App Library brings Guava (Apache-2.0);
    // Glance brings a shaded protobuf (BSD-3-Clause).
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.compose.ui)
    implementation(libs.compose.ui.tooling.preview)
    debugImplementation(libs.compose.ui.tooling)
    implementation(libs.activity.compose)
    implementation(libs.core.ktx)
    implementation(libs.lifecycle.viewmodel.compose)
    implementation(libs.lifecycle.runtime.compose)
    implementation(libs.lifecycle.service)
    implementation(libs.lifecycle.viewmodel.navigation3)
    implementation(libs.navigation3.runtime)
    implementation(libs.serialization.core)
    // Performance garage and settings on the phone (ui/perf/PerfStore.kt).
    implementation(libs.serialization.json)
    implementation(libs.coroutines.android)
    implementation(libs.car.app)
    implementation(libs.car.app.projected)
    // Android Auto media card (UI-11 variant A): a MediaLibraryService whose artwork is the newest
    // rear still. Media3 is Apache-2.0 and brings androidx.media and Guava (Apache-2.0).
    implementation(libs.media3.session)
    implementation(libs.media3.common)
    // The Viewer plays clips with ExoPlayer (Apache-2.0), from the phone's copy (ui/library/PlayCache.kt).
    implementation(libs.media3.exoplayer)
    // Baseline profile installer for sideloaded (GitHub) installs: docs/research/toolchain.md.
    implementation(libs.profileinstaller)
    implementation(libs.glance.appwidget)
    implementation(libs.glance.material3)
    // Newer WorkManager than Glance asks for: see the note on "work" in libs.versions.toml.
    implementation(libs.work.runtime)
    // Maps (README "Maps"): MapLibre Native, BSD-2-Clause. Brings OkHttp/Okio, Timber, Gson and
    // MapLibre's geojson/turf (Apache-2.0) and gestures (BSD-2-Clause). No Play Services, no Mapbox SDK.
    implementation(libs.maplibre.android)
    implementation(libs.okhttp)
    // QR pairing (UI-12): CameraX (Apache-2.0; AndroidX, Guava listenablefuture) shows the preview
    // and hands frames to ZXing core (Apache-2.0, no dependencies), which decodes the code.
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    implementation(libs.zxing.core)
    // S9: the biometric or screen-lock prompt (Apache-2.0; brings AndroidX fragment, appcompat).
    implementation(libs.biometric)
    implementation(libs.biometric.compose)

    testImplementation(libs.kotlin.test.testng)
    testImplementation(libs.testng)
    testImplementation(libs.coroutines.test)
}

// `./gradlew assembleDebug testDebugUnitTest lint` (README) keeps covering this module: with the
// two flavours AGP names the unit tests testFullDebugUnitTest and lints one variant by default.
tasks.register("testDebugUnitTest") {
    group = "verification"
    description = "Unit tests of the full flavour (the live flavour runs the same code)."
    dependsOn("testFullDebugUnitTest", "checkTexts")
}
// The keys of tr() and trn(), and the translations in assets/i18n (README "Languages").
tasks.register<Exec>("checkTexts") {
    group = "verification"
    description = "Checks the texts to translate and their translations."
    commandLine("python3", rootProject.file("../tools/i18n/extract.py").path, "--check")
}
tasks.named("lint") { dependsOn("lintLiveDebug") }
