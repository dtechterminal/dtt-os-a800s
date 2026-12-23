package dtt.a800s.camera

import dtt.a800s.camera.logic.KnownSettings
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class KnownSettingsTest {
    private fun doc(vararg specs: SettingSpec) = SettingsDoc(specs.toList(), emptyMap())

    private fun spec(id: String, type: SettingType, vararg options: String) =
        SettingSpec(id, "Recording", id, null, type, options.map { SettingOption(it, it) }, apply = ApplyMode.LIVE)

    @Test
    fun stockRecorderMicIsAnOnOffEnum() {
        val d = doc(
            spec("Flicker", SettingType.ENUM, "50HZ", "60HZ"),
            spec("ApkSetMic", SettingType.ENUM, "ON", "OFF"),
        )
        assertEquals(mapOf("ApkSetMic" to "ON"), KnownSettings.audioPatch(d, true))
        assertEquals(mapOf("ApkSetMic" to "OFF"), KnownSettings.audioPatch(d, false))
    }

    @Test
    fun boolSettingTakesTrueAndFalse() {
        val d = doc(spec("RecordAudio", SettingType.BOOL))
        assertEquals(mapOf("RecordAudio" to "true"), KnownSettings.audioPatch(d, true))
        assertEquals(mapOf("RecordAudio" to "false"), KnownSettings.audioPatch(d, false))
    }

    /** recorderd's schema (recorderd/src/settings.rs): the mic on Home, Live and in the car mutes it. */
    @Test
    fun recorderdsMicIsTheAudioBool() {
        val d = doc(
            spec("clip_length_s", SettingType.ENUM, "60", "120", "180"),
            spec("audio", SettingType.BOOL),
            spec("speaker_volume", SettingType.ENUM, "0", "40", "70", "100"),
        )
        assertEquals(mapOf("audio" to "false"), KnownSettings.audioPatch(d, false))
        assertEquals(mapOf("audio" to "true"), KnownSettings.audioPatch(d, true))
    }

    @Test
    fun noKnownIdOrNoMatchingOptionMeansNoPatch() {
        assertNull(KnownSettings.audioPatch(doc(spec("Mic", SettingType.BOOL)), true))
        assertNull(KnownSettings.audioPatch(doc(spec("ApkSetMic", SettingType.ENUM, "LOUD")), true))
    }
}
