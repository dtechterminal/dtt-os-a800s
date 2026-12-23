package dtt.a800s.camera

import dtt.a800s.camera.logic.SettingsBackup
import java.time.Instant
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

class SettingsBackupTest {
    private fun enum(id: String, vararg v: String) = SettingSpec(id, "G", id, null, SettingType.ENUM, v.map { SettingOption(it, it) }, apply = ApplyMode.LIVE)
    private fun of(type: SettingType, id: String) = SettingSpec(id, "G", id, null, type, min = 1, max = 5, apply = ApplyMode.LIVE)
    private val at = Instant.parse("2026-12-24T10:00:00Z")

    @Test
    fun secretsAndFreeTextAreNotKept() {
        val doc = SettingsDoc(
            listOf(enum("a", "x"), of(SettingType.STRING, "HomeName"), enum("WifiPassword", "p"), enum("home_ssid", "s")),
            mapOf("a" to "x", "HomeName" to "Home", "WifiPassword" to "p", "home_ssid" to "s"),
        )
        val b = SettingsBackup.of("cam", doc, at, "085a965d")
        assertEquals(mapOf("a" to "x"), b.values)
        assertEquals(b, assertNotNull(SettingsBackup.decode(b.encode())))
        assertNull(SettingsBackup.decode("{}"))
        assertNull(SettingsBackup.decode("not json"))
    }

    @Test
    fun onlyWhatTheCameraHasAndTakes() {
        val b = SettingsBackup("old", at, mapOf("a" to "y", "same" to "x", "gone" to "1", "level" to "9", "on" to "true", "option" to "z", "quiet" to "2"))
        val now = SettingsDoc(
            listOf(enum("a", "x", "y"), enum("same", "x", "y"), of(SettingType.INT, "level"), of(SettingType.BOOL, "on"), enum("option", "x"), of(SettingType.INT, "quiet")),
            mapOf("a" to "x", "same" to "x", "level" to "3", "on" to "false", "option" to "x"),
        )
        // gone: not on this camera; level, option: values it does not take; quiet: it has no value now.
        assertEquals(mapOf("a" to "y", "on" to "true"), b.missingFrom(now))
    }
}
