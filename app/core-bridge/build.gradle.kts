// The boundary to dtt-core (Rust, D12) through UniFFI (D13).
//
// The build consumes, from ../core/android/ (git-ignored, relative to app/):
//   kotlin/uniffi/dtt_core/dtt_core.kt     UniFFI-generated Kotlin bindings
//   jniLibs/<abi>/libdtt_core.so           arm64-v8a, armeabi-v7a, x86_64 (NDK 30, --platform 29)
// Nothing from there is copied into this module. If it is missing the build stops and says how
// to produce it (core/README.md), or run the opt-in task: ./gradlew :core-bridge:buildCore
// Override the locations with -Pdtt.core.bindingsDir=... and -Pdtt.core.jniLibsDir=...
import java.util.Properties

plugins {
    alias(libs.plugins.android.library)
}

val repoRoot: File = rootDir.resolve("..").canonicalFile
val coreAndroid: File = repoRoot.resolve("core/android")
val bindingsDir: File = providers.gradleProperty("dtt.core.bindingsDir").map { file(it) }
    .getOrElse(coreAndroid.resolve("kotlin"))
val jniLibsDir: File = providers.gradleProperty("dtt.core.jniLibsDir").map { file(it) }
    .getOrElse(coreAndroid.resolve("jniLibs"))
val coreAbis = listOf("arm64-v8a", "armeabi-v7a", "x86_64")

android {
    namespace = "dtt.a800s.core"
    compileSdk {
        version = release(libs.versions.compileSdk.get().toInt()) {
            minorApiLevel = libs.versions.compileSdkMinor.get().toInt()
        }
    }
    buildToolsVersion = libs.versions.buildTools.get()
    defaultConfig {
        minSdk = libs.versions.minSdk.get().toInt()
        // Keep rules for the UniFFI bindings and JNA, applied to any app that minifies with this
        // library (docs/research/toolchain.md, "Android").
        consumerProguardFiles("consumer-rules.pro")
    }
    compileOptions {
        val v = JavaVersion.toVersion(libs.versions.jvm.get())
        sourceCompatibility = v
        targetCompatibility = v
    }
    sourceSets {
        getByName("main") {
            kotlin.directories.add(bindingsDir.path)
            jniLibs.directories.add(jniLibsDir.path)
        }
    }
    testOptions {
        unitTests {
            // Mapping tests only: they build UniFFI records and never load libdtt_core.
            isReturnDefaultValues = true
            // Opt-in host smoke test against a host build of libdtt_core (no phone):
            //   -Pdtt.core.hostLibDir=<dir holding libdtt_core.dylib/.so>, see app/README.md.
            // Also against a real camweb in mock mode (needs ffmpeg), with the host library:
            //   -Pdtt.camweb.bin=<path to a host build of camweb>
            // And on a card recorderd writes (CoreRecorderdTest; skipped without it):
            //   -Pdtt.recorderd.bin=<path to a host build of recorderd>
            val hostLibDir = providers.gradleProperty("dtt.core.hostLibDir").orNull
            val camwebBin = providers.gradleProperty("dtt.camweb.bin").orNull
            val recorderdBin = providers.gradleProperty("dtt.recorderd.bin").orNull
            all {
                it.useTestNG {
                    if (hostLibDir == null) excludeGroups("host", "camweb") else if (camwebBin == null) excludeGroups("camweb")
                }
                if (hostLibDir != null) it.systemProperty("jna.library.path", hostLibDir)
                if (camwebBin != null) it.systemProperty("dtt.camweb.bin", camwebBin)
                if (recorderdBin != null) it.systemProperty("dtt.recorderd.bin", recorderdBin)
                it.testLogging {
                    events("failed")
                    exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
                }
            }
        }
    }
    lint {
        lintConfig = file("lint.xml")
    }
}

// ---- Fail early, and clearly, when the core outputs are missing ----

val checkCoreOutputs = tasks.register("checkCoreOutputs") {
    description = "Checks that ../core/android holds the dtt-core bindings and libraries."
    val bindings = bindingsDir.resolve("uniffi/dtt_core/dtt_core.kt")
    val libs = coreAbis.map { jniLibsDir.resolve("$it/libdtt_core.so") }
    inputs.files(listOf(bindings) + libs).optional()
    doLast {
        val missing = (listOf(bindings) + libs).filterNot { it.isFile }
        if (missing.isNotEmpty()) {
            throw GradleException(
                "dtt-core Android outputs are missing:\n" + missing.joinToString("\n") { "  $it" } +
                    "\n\nBuild them with the commands in core/README.md, section " +
                    "\"Android libraries and Kotlin bindings\" (run from the repository root),\n" +
                    "or run the opt-in task:  ./gradlew :core-bridge:buildCore\n" +
                    "(needs rustup targets aarch64/armv7/x86_64-linux-android, cargo-ndk 4.1.2 and NDK 30).",
            )
        }
    }
}
tasks.named("preBuild") { dependsOn(checkCoreOutputs) }

// ---- Opt-in: run the core/README.md commands ----

val ndkVersion = providers.gradleProperty("dtt.core.ndkVersion").getOrElse("30.0.16248370")
val ndkHome: String = System.getenv("ANDROID_NDK_HOME") ?: run {
    val props = Properties()
    rootDir.resolve("local.properties").takeIf { it.isFile }?.reader()?.use { props.load(it) }
    val sdk = props.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: "${System.getProperty("user.home")}/Library/Android/sdk"
    "$sdk/ndk/$ndkVersion"
}
val hostLib = if (System.getProperty("os.name").lowercase().contains("mac")) "libdtt_core.dylib" else "libdtt_core.so"

val buildCoreLibs = tasks.register<Exec>("buildCoreLibs") {
    group = "dtt-core"
    description = "cargo ndk: libdtt_core.so for arm64-v8a, armeabi-v7a, x86_64 (API 29)."
    workingDir = repoRoot
    environment("ANDROID_NDK_HOME", ndkHome)
    commandLine(
        listOf("cargo", "ndk") + coreAbis.flatMap { listOf("-t", it) } +
            listOf("--platform", "29", "-o", jniLibsDir.path, "rustc", "--release", "-p", "dtt-core", "--lib", "--features", "uniffi", "--crate-type", "cdylib"),
    )
}
val buildCoreHost = tasks.register<Exec>("buildCoreHost") {
    group = "dtt-core"
    description = "Host build of libdtt_core (unstripped) to read the UniFFI metadata from."
    workingDir = repoRoot
    commandLine("cargo", "rustc", "-p", "dtt-core", "--lib", "--features", "uniffi", "--crate-type", "cdylib")
}
val buildCoreBindings = tasks.register<Exec>("buildCoreBindings") {
    group = "dtt-core"
    description = "uniffi-bindgen: Kotlin bindings into core/android/kotlin."
    dependsOn(buildCoreHost)
    workingDir = repoRoot
    commandLine(
        "cargo", "run", "-p", "dtt-core", "--features", "bindgen", "--bin", "uniffi-bindgen", "--",
        "generate", "--no-format", "--language", "kotlin", "--out-dir", bindingsDir.path, "target/debug/$hostLib",
    )
}
tasks.register("buildCore") {
    group = "dtt-core"
    description = "Builds core/android/ (libraries and Kotlin bindings) with the core/README.md commands."
    dependsOn(buildCoreLibs, buildCoreBindings)
}

dependencies {
    api(project(":camera"))
    implementation(libs.coroutines.core)
    implementation(libs.serialization.json)
    // UniFFI's Kotlin runtime loads libdtt_core through JNA. Android AAR variant (bundles
    // libjnidispatch.so per ABI). Licence: Apache-2.0 OR LGPL-2.1; used under Apache-2.0.
    implementation(libs.jna) { artifact { type = "aar" } }
    // The bindings mark the API-34 system cleaner path with @RequiresApi (android_cleaner = true).
    implementation(libs.androidx.annotation)

    testImplementation(libs.kotlin.test.testng)
    testImplementation(libs.testng)
    // Desktop JNA (with libjnidispatch for the host) for the opt-in host smoke test only.
    testRuntimeOnly(libs.jna)
}
