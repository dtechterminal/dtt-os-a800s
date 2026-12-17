// Throwaway connection spike (PLAN §10 action 2). See README.md.
// AGP 9 compiles Kotlin itself (built-in Kotlin); declaring the Kotlin JVM plugin here also pins
// the Kotlin Gradle plugin version used by AGP to the catalog's `kotlin` version.
plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.compose) apply false
}
