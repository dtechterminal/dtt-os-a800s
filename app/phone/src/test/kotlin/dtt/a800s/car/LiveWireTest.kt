package dtt.a800s.car

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import org.testng.annotations.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

/** The pipe between "A800S live" and the full app. */
class LiveWireTest {
    private fun roundTrip(recs: List<LiveWire.Rec>): List<LiveWire.Rec> {
        val bytes = ByteArrayOutputStream()
        DataOutputStream(bytes).use { out -> recs.forEach { LiveWire.write(out, it) } }
        val inp = DataInputStream(ByteArrayInputStream(bytes.toByteArray()))
        return generateSequence { LiveWire.read(inp) }.toList()
    }

    @Test
    fun everyRecordSurvivesThePipe() {
        val recs = listOf(
            LiveWire.Rec.Frame(LiveFrame.Meta("avc1", 1920, 1080, "h264")),
            LiveWire.Rec.SinkStop,
            LiveWire.Rec.Status(live = false, note = "Reconnecting…", still = byteArrayOf(1, 2, 3)),
            LiveWire.Rec.Status(live = true, note = null, still = null),
            LiveWire.Rec.Line("Recording · card 62%"),
            LiveWire.Rec.Alert(CarAlert(CarAlert.Kind.IMPACT, "Impact saved · 0.9 g", "Locked.", realert = true)),
            LiveWire.Rec.Cancel(CarAlert.Kind.DISCONNECTED),
            LiveWire.Rec.Toast("Marking"),
            LiveWire.Rec.Ping,
            LiveWire.Rec.Frame(LiveFrame.End("session_limit", "10 minutes")),
        )
        assertEquals(recs, roundTrip(recs))
    }

    @Test
    fun frameBytesSurvive() {
        val media = LiveFrame.Media(ByteArray(200_000) { it.toByte() }, keyFrame = true)
        val (init, got) = roundTrip(listOf(LiveWire.Rec.Frame(LiveFrame.Init(byteArrayOf(9))), LiveWire.Rec.Frame(media)))
        assertContentEquals(byteArrayOf(9), ((init as LiveWire.Rec.Frame).frame as LiveFrame.Init).bytes)
        val m = (got as LiveWire.Rec.Frame).frame as LiveFrame.Media
        assertEquals(true, m.keyFrame)
        assertContentEquals(media.bytes, m.bytes)
    }

    @Test
    fun endOfPipeIsNullAndGarbageIsAnError() {
        assertNull(LiveWire.read(DataInputStream(ByteArrayInputStream(ByteArray(0)))))
        assertFailsWith<IOException> { LiveWire.read(DataInputStream(ByteArrayInputStream(byteArrayOf(99)))) }
        val huge = ByteArrayOutputStream().also { DataOutputStream(it).apply { writeByte(2); writeInt(Int.MAX_VALUE) } }
        assertFailsWith<IOException> { LiveWire.read(DataInputStream(ByteArrayInputStream(huge.toByteArray()))) }
    }

    @Test
    fun feedPathsNameTheCamera() {
        for (s in CameraSide.entries) assertEquals(s, LiveWire.sideOf(LiveWire.feedPath(s)))
        assertEquals(CameraSide.REAR, LiveWire.sideOf("/" + LiveWire.feedPath(CameraSide.REAR)))
        assertNull(LiveWire.sideOf(LiveWire.SESSION))
        assertNull(LiveWire.sideOf("feed/side"))
    }
}
