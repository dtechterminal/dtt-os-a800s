// Pure Kotlin (no Android) logic: report formatting, SSID matching, band/channel maths.
// Tested by `selfTest`, a plain main() runner, so the spike needs no JUnit (EPL) dependency.
plugins {
    alias(libs.plugins.kotlin.jvm)
}

kotlin {
    jvmToolchain(libs.versions.jvm.get().toInt())
}

val selfTest = tasks.register<JavaExec>("selfTest") {
    group = "verification"
    description = "Runs the logic self-tests (exit code 1 on any failure)."
    classpath = sourceSets["test"].runtimeClasspath
    mainClass.set("dtt.spike.connect.logic.SelfTestKt")
}

tasks.named("check") { dependsOn(selfTest) }
