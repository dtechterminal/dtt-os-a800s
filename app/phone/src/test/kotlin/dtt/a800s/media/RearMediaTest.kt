package dtt.a800s.media

import androidx.media3.common.SimpleBasePlayer
import dtt.a800s.T0
import dtt.a800s.ZONE
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.Thermal
import dtt.a800s.camera.logic.Trips
import dtt.a800s.car.Box
import dtt.a800s.connection.ConnectionState
import org.testng.annotations.Test
import java.io.File
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** UI-11 "A800S rear": the media app's tree, words, artwork shapes and music safety. */
class RearMediaTest {
    private val connected = ConnectionState.Connected(1, T0)
    private val recording = CameraState(recording = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, audio = true, since = T0, eventActive = false))
    private val today = LocalDateTime.ofInstant(T0, ZONE).toLocalDate()

    @Test
    fun rearFirstAndIdsRoundTrip() {
        assertEquals(CameraSide.REAR, RearMedia.ORDER.first(), "the card is a rear-view display")
        for (s in CameraSide.entries) assertEquals(s, RearMedia.side(RearMedia.id(s)))
        assertNull(RearMedia.side(RearMedia.ROOT_ID))
        assertEquals("c1", RearMedia.clipId(RearMedia.eventId("c1")))
        for (l in RearMedia.StatusLine.entries) assertEquals(l, RearMedia.status(RearMedia.statusId(l)))
        assertEquals("Rear camera", RearMedia.title(CameraSide.REAR))
    }

    @Test
    fun rootIsAtMostTheHostsTabLimit() {
        assertEquals(listOf("Cameras", "Events", "Camera"), RearMedia.tabs().map { it.title })
        assertTrue(RearMedia.tabs().first().grid, "cameras as a grid of tiles")
        assertEquals(2, RearMedia.tabs(limit = 2).size)
        assertEquals(1, RearMedia.tabs(limit = 0).size)
    }

    @Test
    fun voiceSearchPicksACameraRearByDefault() {
        assertEquals(CameraSide.FRONT, RearMedia.sideForQuery("front camera"))
        assertEquals(CameraSide.REAR, RearMedia.sideForQuery(""))
        assertEquals(CameraSide.REAR, RearMedia.sideForQuery(null))
    }

    @Test
    fun cameraWordsSayRecordingOrWhyNot() {
        assertEquals("Live · Recording", RearMedia.tileSubtitle(connected, recording))
        assertEquals("Connecting…", RearMedia.tileSubtitle(ConnectionState.Connecting(1), null))
        assertEquals("Not connected", RearMedia.tileSubtitle(ConnectionState.Disconnected(T0), null))
        assertTrue(RearMedia.cameraSubtitle(connected, recording).startsWith("Recording"))
        assertEquals("No signal from this camera", RearMedia.cameraSubtitle(connected, recording, failure = "No signal from this camera"))
        assertEquals("Pair again on your phone", RearMedia.cameraSubtitle(ConnectionState.Disconnected(T0, "revoked: key revoked"), null))
    }

    private fun clip(id: String, at: LocalDateTime, category: ClipCategory = ClipCategory.EVENT, reason: String? = "gsensor", g: Double? = 0.9, protected: Boolean = true) =
        Clip(
            id, category, if (category == ClipCategory.PARKING) "PA" else "EV", at, 1, 60.0, protected, reason, false,
            listOf(
                ClipFile(CameraSide.REAR, "$id-r.jpg", "/thumbs/$id-r.jpg", 1, T0, FileKind.PHOTO, false, thumb = true),
                ClipFile(CameraSide.FRONT, "$id-f.jpg", "/thumbs/$id-f.jpg", 1, T0, FileKind.PHOTO, false, thumb = true),
            ),
            gPeak = g,
        )

    @Test
    fun eventsAreNewestFirstGroupedTodayThenEarlier() {
        val now = LocalDateTime.ofInstant(T0, ZONE)
        val items = RearMedia.events(
            listOf(
                clip("old", now.minusDays(2)),
                clip("new", now.minusMinutes(5)),
                clip("mk", now.minusMinutes(30), reason = "marked", g = null),
                clip("park", now.minusDays(1), category = ClipCategory.PARKING, g = 1.4),
            ),
            emptyList(), ZONE, today,
        )
        assertEquals(listOf("new", "mk", "park", "old"), items.map { it.clipId })
        assertEquals(listOf(RearMedia.TODAY, RearMedia.TODAY, RearMedia.EARLIER, RearMedia.EARLIER), items.map { it.group })
        assertEquals("Impact · 0.9 g", items[0].title)
        assertEquals("18:55", items[0].subtitle)
        assertEquals("Locked by you", items[1].title)
        assertEquals("Parking impact · 1.4 g", items[2].title)
        assertTrue(items[0].canNotEvent)
        assertFalse(items[1].canNotEvent, "a marked moment is the driver's choice: nothing to undo")
        assertFalse(items[2].canNotEvent, "parking clips are not impact events")
        assertEquals("/thumbs/new-f.jpg", items[0].thumbPath, "front camera thumbnail first")
    }

    @Test
    fun placeSaysNearDuringADriveAndParkedAfter() {
        val trip = Trips.Trip(T0.minusSeconds(3600), T0.minusSeconds(600), 20_000.0, "Home", "Airport", 0, emptyList())
        assertEquals("near Airport", RearMedia.place(T0.minusSeconds(1200), listOf(trip)))
        assertEquals("parked at Airport", RearMedia.place(T0, listOf(trip)))
        assertNull(RearMedia.place(T0.plusSeconds(2 * 86_400), listOf(trip)))
        assertNull(RearMedia.place(T0, emptyList()))
    }

    @Test
    fun statusLinesUseOurColours() {
        val hot = recording.copy(thermal = Thermal(2, "hot", 80.0, 70.0, emptySet()))
        val items = RearMedia.statusItems(connected, hot)
        assertEquals(RearMedia.StatusLine.entries, items.map { it.line })
        assertEquals(RearMedia.Tone.HEAT, items.single { it.line == RearMedia.StatusLine.HEAT }.tone)
        assertEquals(RearMedia.Tone.RECORDING, items.single { it.line == RearMedia.StatusLine.MIC }.tone, "mic on: recording red")
        assertTrue(RearMedia.statusItems(ConnectionState.Disconnected(T0), hot).all { it.subtitle == "–" }, "no stale state")
    }

    @Test
    fun stillsFollowTheCamerasRule() {
        assertEquals(3_000, RearMedia.refreshMs(null))
        assertEquals(2_000, RearMedia.refreshMs(1), "never faster than 2 s (API §6)")
        assertEquals(5_000, RearMedia.refreshMs(30))
    }

    @Test
    fun debugTuningIsOffByDefault() {
        assertEquals(RearMedia.Tuning(RearMedia.DEFAULT_ART_MS, counter = false, picture = null), RearMedia.Tuning.parse(null))
        assertEquals(200L, RearMedia.DEFAULT_ART_MS)
        val t = RearMedia.Tuning.parse("art_ms=10\ncounter=true\npicture=SQUARE")
        assertEquals(RearMedia.Tuning.MIN_ART_MS, t.artMs)
        assertTrue(t.counter)
        assertEquals(RearMedia.Picture.SQUARE, t.picture)
    }

    @Test
    fun pictureSettingDefaultsTo4By3Crop() {
        assertEquals(RearMedia.Picture.CROP_4_3, RearMedia.Picture.DEFAULT)
        assertEquals(RearMedia.Picture.CROP_4_3, RearMedia.Picture.parse(null))
        assertEquals(RearMedia.Picture.FIT, RearMedia.Picture.parse("FIT"))
        assertEquals(RearMedia.Picture.CROP_4_3, RearMedia.Picture.parse("bogus"))
    }

    @Test
    fun artworkShapesFor16By9Frames() {
        val fit = RearMedia.artLayout(RearMedia.Picture.FIT, 640, 360, 384)
        assertEquals(Box(0, 0, 640, 360), fit.src, "fit: the whole frame")
        assertEquals(Box(16, 93, 352, 198), fit.dst)
        assertTrue(fit.backdrop)
        val crop = RearMedia.artLayout(RearMedia.Picture.CROP_4_3, 640, 360, 384)
        assertEquals(Box(80, 0, 480, 360), crop.src, "4:3 from the middle")
        assertEquals(Box(0, 48, 384, 288), crop.dst, "as wide as the square")
        val square = RearMedia.artLayout(RearMedia.Picture.SQUARE, 640, 360, 384)
        assertEquals(Box(140, 0, 360, 360), square.src)
        assertEquals(Box(0, 0, 384, 384), square.dst)
        assertFalse(square.backdrop)
    }

    @Test
    fun centreCropOfATallFrame() {
        assertEquals(Box(0, 60, 300, 225), RearMedia.centreCrop(300, 345, 4, 3))
    }

    /** Hard requirement: the camera "player" never takes audio focus, so music never pauses. */
    @Test
    fun theMediaAppNeverTouchesAudioFocus() {
        assertEquals<Class<*>>(SimpleBasePlayer::class.java, RearStillPlayer::class.java.superclass, "no ExoPlayer, which manages audio focus")
        val sources = File("src/main/kotlin/dtt/a800s/media").listFiles { f -> f.extension == "kt" }!!.toList()
        assertTrue(sources.size >= 5, "found the media sources from ${File(".").absolutePath}")
        val banned = listOf("AudioManager", "requestAudioFocus", "AudioFocusRequest", "ExoPlayer", "AudioAttributes", "abandonAudioFocus", "dispatchMediaKeyEvent")
        for (f in sources) {
            // Code only: the KDoc may explain why ExoPlayer is not used.
            val text = f.readText().replace(Regex("/\\*.*?\\*/", RegexOption.DOT_MATCHES_ALL), "").replace(Regex("//[^\n]*"), "")
            for (b in banned) assertFalse(text.contains(b), "${f.name} mentions $b")
        }
    }
}
