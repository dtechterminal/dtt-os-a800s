package dtt.a800s.media

import dtt.a800s.T0
import dtt.a800s.ZONE
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.connection.ConnectionState
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** UI-11 variant A: the media card's words and cadence. */
class RearMediaTest {
    private val connected = ConnectionState.Connected(1, T0)
    private val recording = CameraState(recording = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, audio = true, since = T0, eventActive = false))

    @Test
    fun rearFirstAndIdsRoundTrip() {
        assertEquals(CameraSide.REAR, RearMedia.ORDER.first(), "the card is a rear-view display")
        for (s in CameraSide.entries) assertEquals(s, RearMedia.side(RearMedia.id(s)))
        assertNull(RearMedia.side(RearMedia.ROOT_ID))
        assertEquals("Rear camera", RearMedia.title(CameraSide.REAR))
    }

    @Test
    fun voiceSearchPicksACameraRearByDefault() {
        assertEquals(CameraSide.FRONT, RearMedia.sideForQuery("front camera"))
        assertEquals(CameraSide.REAR, RearMedia.sideForQuery("rear camera"))
        assertEquals(CameraSide.REAR, RearMedia.sideForQuery(""))
        assertEquals(CameraSide.REAR, RearMedia.sideForQuery(null))
    }

    @Test
    fun subtitleSaysRecordingAndWhenThePictureWasTaken() {
        assertEquals("Recording · 19:00:05", RearMedia.subtitle(connected, recording, T0.plusSeconds(5), ZONE))
        assertEquals("Recording · loading…", RearMedia.subtitle(connected, recording, null, ZONE))
        val saving = recording.copy(recording = recording.recording!!.copy(eventActive = true))
        assertEquals("Recording · saving clip · 19:00:05", RearMedia.subtitle(connected, saving, T0.plusSeconds(5), ZONE))
        assertEquals("No signal from this camera", RearMedia.subtitle(connected, recording, T0, ZONE, failure = "No signal from this camera"))
    }

    @Test
    fun subtitleSaysWhyThereIsNoPicture() {
        assertEquals("Connecting to the camera…", RearMedia.subtitle(ConnectionState.Connecting(1), null, T0, ZONE))
        assertEquals("Pair again on your phone", RearMedia.subtitle(ConnectionState.Disconnected(T0, "revoked: key revoked"), null, T0, ZONE))
        assertEquals("No camera paired · pair on your phone", RearMedia.subtitle(ConnectionState.NotPaired, null, null, ZONE))
    }

    @Test
    fun artworkFollowsTheCamerasStillRule() {
        assertEquals(3_000, RearMedia.refreshMs(null))
        assertEquals(2_000, RearMedia.refreshMs(1), "never faster than 2 s (API §6)")
        assertEquals(5_000, RearMedia.refreshMs(30))
    }
}
