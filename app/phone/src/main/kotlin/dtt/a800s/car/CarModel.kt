package dtt.a800s.car

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdState
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.heatWord
import dtt.a800s.i18n.tr
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.roundToInt

// The Android Auto screens as plain data (no Android types), so the rules can be unit-tested on
// the JVM. CarTemplates turns this into Car App Library templates.

/** What a tap on the car screen asks for. [CarActions] runs them. */
enum class CarCommand { MARK, PHOTO, MIC, CAMERA_VIEW, NOT_EVENT, RECONNECT, NONE }

enum class CarIconId { LOCK, PHOTO, MIC_ON, MIC_OFF, VIDEOCAM, STORAGE, HEAT, GPS, POWER, EVENT, CAMERA, SWITCH_CAMERA, FULLSCREEN, FULLSCREEN_EXIT }

/** The newest impact this session knows about, for Not an event. */
data class LastImpact(val time: Instant, val gPeak: Double, val clipIds: List<String>, val historyId: Long?)

/** Everything the car's words are made from (the live view's status line, the media tabs). */
data class CarInputs(
    val connection: ConnectionState,
    val state: CameraState?,
    val features: Set<Feature>,
    val lastImpact: LastImpact?,
    val zone: ZoneId = ZoneId.systemDefault(),
)

/** Where the camera link stands, as the car screen words it. */
enum class LinkView { CONNECTED, CONNECTING, NOT_REACHABLE, NOT_PAIRED, PAIR_AGAIN }

object CarModel {
    val NOT_CONNECTED: String get() = tr("Camera not connected")
    val NOT_AVAILABLE: String get() = tr("Not available on this camera yet")
    val PAIR_ON_PHONE: String get() = tr("Pair the camera in the DTT Dashcam app on your phone when it's safe to do so.")

    fun linkView(c: ConnectionState): LinkView = when (c) {
        is ConnectionState.Connected -> LinkView.CONNECTED
        is ConnectionState.Connecting -> LinkView.CONNECTING
        ConnectionState.NotPaired -> LinkView.NOT_PAIRED
        is ConnectionState.Disconnected -> if (needsPairing(c.problem)) LinkView.PAIR_AGAIN else LinkView.NOT_REACHABLE
    }

    /** The connection manager keeps `CameraApiException.message` ("code: message") as the problem. */
    fun needsPairing(problem: String?): Boolean = dtt.a800s.connection.isPairingProblem(problem)

    /** Which feature (API §1 `hello`) a command needs. The core build hides what core lacks. */
    fun requiredFeature(cmd: CarCommand): Feature? = when (cmd) {
        CarCommand.MARK -> Feature.MOMENTS
        CarCommand.PHOTO -> Feature.ACTIONS
        CarCommand.MIC -> Feature.SETTINGS
        CarCommand.CAMERA_VIEW -> Feature.LIVE
        CarCommand.NOT_EVENT -> Feature.NOT_EVENT
        CarCommand.RECONNECT, CarCommand.NONE -> null
    }

    fun statusText(i: CarInputs): String = when (linkView(i.connection)) {
        LinkView.NOT_PAIRED -> tr("Not paired · pair on your phone")
        LinkView.PAIR_AGAIN -> tr("Pair again on your phone")
        LinkView.CONNECTING -> tr("Connecting…")
        LinkView.NOT_REACHABLE -> tr("Not reachable · tap to retry")
        LinkView.CONNECTED -> {
            val s = i.state
            val r = s?.recording
            val rec = when (r?.state) {
                RecordingState.RECORDING -> if (r.eventActive) tr("Recording · saving clip") else tr("Recording")
                RecordingState.STOPPED -> tr("Not recording")
                RecordingState.STARTING -> tr("Starting")
                RecordingState.ERROR -> tr("Recording error")
                RecordingState.UNKNOWN, null -> tr("Connected")
            }
            val cams = s?.let(::camerasText)
            if (cams == null) rec else "$rec · $cams"
        }
    }

    /** "4K + 1080p" when both cameras are fine; otherwise which one is missing. */
    fun camerasText(s: CameraState): String? {
        val f = s.cameras[CameraSide.FRONT]
        val r = s.cameras[CameraSide.REAR]
        if (f == null && r == null) return null
        val fOk = f?.state == FeedState.OK
        val rOk = r?.state == FeedState.OK
        return when {
            fOk && rOk -> "${res(f.resolution)} + ${res(r.resolution)}"
            fOk -> tr("rear camera off")
            rOk -> tr("front camera off")
            else -> tr("no camera signal")
        }
    }

    private fun res(r: String?): String {
        val h = r?.substringAfter('x', "")?.toIntOrNull() ?: return "?"
        return when {
            h >= 2160 -> "4K"
            h >= 1440 -> "2K"
            else -> "${h}p"
        }
    }

    fun storageText(s: CameraState): String {
        val sd = s.sd ?: return "–"
        return when (sd.state) {
            SdState.MISSING -> tr("No card")
            SdState.FULL -> tr("Card full")
            SdState.ERROR -> tr("Card error")
            SdState.NEEDS_FORMAT -> tr("Card needs formatting")
            SdState.FORMATTING -> tr("Formatting")
            SdState.OK, SdState.SLOW, SdState.UNKNOWN -> {
                val used = if (sd.totalBytes > 0) 100 - (sd.freeBytes * 100 / sd.totalBytes).toInt() else 0
                val tail = when {
                    sd.state == SdState.SLOW -> tr("slow card")
                    sd.loopOk == false -> tr("loop can't free space")
                    sd.loopOk == true -> tr("loop recording")
                    else -> null
                }
                "$used%" + (tail?.let { " · $it" } ?: "")
            }
        }
    }

    /**
     * The rear view's second line (UI-11): recording, card and, when it isn't normal, the heat
     * step, e.g. "Recording · card 63%" or "Recording · card 63% · heat hot". No temperatures: they change every few seconds, and the
     * host delays a template that refreshes too often ("too many refreshes"), which would hold
     * back the live/reconnecting line too. Not connected: the link's words instead.
     */
    fun rearLine(i: CarInputs): String {
        val s = (if (i.connection is ConnectionState.Connected) i.state else null)
            ?: return if (linkView(i.connection) == LinkView.NOT_REACHABLE) tr("Not reachable") else statusText(i)
        val rec = when (s.recording?.state) {
            RecordingState.RECORDING -> if (s.recording?.eventActive == true) tr("Saving clip") else tr("Recording")
            RecordingState.STOPPED -> tr("Not recording")
            RecordingState.STARTING -> tr("Starting")
            RecordingState.ERROR -> tr("Recording error")
            RecordingState.UNKNOWN, null -> tr("Connected")
        }
        val sd = s.sd
        val card = when (sd?.state) {
            null -> null
            SdState.OK, SdState.SLOW, SdState.UNKNOWN -> if (sd.totalBytes > 0) tr("card {0}%", 100 - (sd.freeBytes * 100 / sd.totalBytes).toInt()) else null
            SdState.MISSING -> tr("no card")
            SdState.FULL -> tr("card full")
            SdState.ERROR -> tr("card error")
            SdState.NEEDS_FORMAT -> tr("card needs formatting")
            SdState.FORMATTING -> tr("formatting")
        }
        val heat = s.thermal?.takeIf { (it.step ?: 0) > 0 }?.let {
            when (val step = (it.stepName ?: "high").lowercase(Locale.ROOT)) {
                "warm" -> tr("heat warm")
                "hot" -> tr("heat hot")
                "critical" -> tr("heat critical")
                "high" -> tr("heat high")
                else -> tr("heat {0}", step)
            }
        }
        return listOfNotNull(rec, card, heat).joinToString(" · ")
    }

    fun heatText(s: CameraState): String {
        val t = s.thermal ?: return "–"
        val c = t.shownC ?: return "–"
        val name = t.stepName?.let(::heatWord)
        return "${c.roundToInt()}°" + (name?.let { " · $it" } ?: "")
    }

    fun gpsText(s: CameraState): String {
        val g = s.gps ?: return "–"
        return when (g.fix) {
            GpsFix.FIX_3D -> tr("3D fix · {0} sat", g.satellites)
            GpsFix.FIX_2D -> tr("2D fix · {0} sat", g.satellites)
            GpsFix.NONE, GpsFix.UNKNOWN -> tr("No fix")
        }
    }

    fun powerText(s: CameraState): String {
        val p = s.power ?: return "–"
        val base = when (p.source) {
            PowerSource.ACC -> tr("Car power")
            PowerSource.USB -> "USB"
            PowerSource.BATTERY -> p.battery.pct?.let { tr("Battery {0}%", it) } ?: tr("Battery")
            PowerSource.UNKNOWN -> tr("Unknown")
        }
        return if (p.parking) tr("{0} · parking mode", base) else base
    }

    fun g(v: Double): String = String.format(Locale.getDefault(), "%.1f g", v)

    fun time(t: Instant, zone: ZoneId): String =
        LocalDateTime.ofInstant(t, zone).toLocalTime().format(DateTimeFormatter.ofPattern("HH:mm", Locale.getDefault()))
}

/**
 * The car live view's own overlay: speed (only with a GPS fix), the phone's clock and the
 * recording state, drawn by "A800S live" over the video of **either** camera, as the phone's
 * Live screen draws its readout.
 *
 * The camera's live streams can't carry it consistently: recorderd burns its stamp into the main
 * streams only (recorderd `hal/sigmastar/rgn.rs`), the front's live view is the clean low-res
 * stream while the rear's is the rear main stream (API.md Q7), and the rear's regions are taken
 * down and put back whenever its channel restarts. So the burned-in stamp showed on one camera
 * and not the other, and came and went with reconnects. This overlay's state lives in the full
 * app's camera session and reaches the car over the session pipe ([LiveWire.Rec.Overlay]), so a
 * stream reconnect or a camera switch never touches it.
 */
object CarOverlay {
    /** What the full app sends: [speedKmh] null without a GPS fix or a link; [rec] may be empty. */
    fun of(connection: ConnectionState, state: CameraState?): LiveWire.Rec.Overlay {
        val s = (if (connection is ConnectionState.Connected) state else null) ?: return LiveWire.Rec.Overlay(null, "")
        val g = s.gps?.takeIf { it.fix == GpsFix.FIX_2D || it.fix == GpsFix.FIX_3D }
        val rec = when (s.recording?.state) {
            RecordingState.RECORDING -> if (s.recording?.eventActive == true) tr("Saving clip") else tr("REC")
            RecordingState.STOPPED -> tr("Not recording")
            RecordingState.ERROR -> tr("Recording error")
            RecordingState.STARTING, RecordingState.UNKNOWN, null -> ""
        }
        return LiveWire.Rec.Overlay(g?.speedMps?.let { (it * 3.6).roundToInt() }, rec)
    }

    private val CLOCK = DateTimeFormatter.ofPattern("HH:mm", Locale.ROOT)

    /** The line drawn over the video. [o] null: nothing from the full app (yet): the clock alone. */
    fun text(o: LiveWire.Rec.Overlay?, now: LocalDateTime): String =
        listOfNotNull(o?.speedKmh?.let { "$it km/h" }, now.format(CLOCK), o?.rec?.takeIf { it.isNotEmpty() }).joinToString("  ·  ")
}
