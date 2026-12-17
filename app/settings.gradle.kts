pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "dtt-a800s-app"

// :camera       pure Kotlin: the CameraRepository contract (API v1), the simulated camera, pure logic.
// :core-bridge  Android library: the slot for dtt-core's UniFFI bindings and jniLibs (core/android/).
// :phone        the Android application: UI, connection layer, tile, widget, Android Auto.
include(":camera", ":core-bridge", ":phone")
