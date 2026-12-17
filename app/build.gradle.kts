// DTT OS app for the 70mai A800S. See README.md.
// AGP 9 compiles Kotlin itself (built-in Kotlin). Declaring the Kotlin JVM plugin here also pins the
// Kotlin Gradle plugin version that AGP uses to the catalog's `kotlin` version.
plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.android.lint) apply false
    alias(libs.plugins.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.compose) apply false
    alias(libs.plugins.kotlin.serialization) apply false
}
