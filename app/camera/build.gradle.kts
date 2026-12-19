// Pure Kotlin (no Android): the CameraRepository contract mirroring docs/API.md v1, the simulated
// camera (FakeCameraRepository) and the pure logic the screens use (UI-10 picture rules, pairing
// steps, trips, time sync policy). Android lint runs on it through com.android.lint.
plugins {
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.android.lint)
}

kotlin {
    jvmToolchain(libs.versions.jvm.get().toInt())
}

dependencies {
    api(libs.coroutines.core)
    // The simulated camera reads the speed-camera document the app sends; the tests read
    // contracts/vectors/*.json (Apache-2.0).
    implementation(libs.serialization.json)
    testImplementation(libs.kotlin.test.testng)
    testImplementation(libs.testng)
    testImplementation(libs.coroutines.test)
}

tasks.test {
    useTestNG()
    // The shared contract vectors (docs/API.md §16), checked against the placeholder parsers.
    val vectors = rootDir.resolve("../contracts/vectors")
    inputs.dir(vectors).withPropertyName("vectors").optional()
    systemProperty("dtt.vectors", vectors.absolutePath)
}

// So `./gradlew testDebugUnitTest` from app/ also runs this module's JVM tests.
tasks.register("testDebugUnitTest") {
    group = "verification"
    description = "Alias for test (JVM module), so the Android-wide task name covers it."
    dependsOn(tasks.test)
}

lint {
    lintConfig = file("lint.xml")
}
