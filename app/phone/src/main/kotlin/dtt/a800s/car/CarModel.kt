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

enum class CarIconId { LOCK, PHOTO, MIC_ON, MIC_OFF, VIDEOCAM, STORAGE, HEAT, GPS, POWER, EVENT, CAMERA }

/**
 * The Home grid tiles in priority order. The host shows as many as its grid limit allows (at least
 * 6, `ConstraintManager.CONTENT_LIMIT_TYPE_GRID`), so the first six are the AutoHome board: state,
 * storage, heat, Photo, Mic and Camera view (the live rear view, UI-11). Lock clip is the
 * template's floating action button.
 *
 * Titles never change: a `GridTemplate` update counts as a refresh (not a new step of the
 * five-template limit) only while the number of items and every item title stay the same.
 */
enum class TileKey(val title: String) {
    STATUS("Camera"),
    STORAGE("Storage"),
    HEAT("Heat"),
    PHOTO("Photo"),
    MIC("Mic"),
    CAMERA_VIEW("Camera view"),
    NOT_EVENT("Not an event"),
    GPS("GPS"),
    POWER("Power"),
}

data class CarTile(
    val key: TileKey,
    val text: String,
    val icon: CarIconId,
    val command: CarCommand = CarCommand.NONE,
) {
    val title: String get() = key.title
}

data class CarHome(val title: String, val tiles: List<CarTile>, val fab: CarFab) {
    /** The first [limit] tiles, the host's grid content limit. */
    fun visibleTiles(limit: Int): List<CarTile> = tiles.take(limit.coerceAtLeast(1))
}

/** Mark this moment: one tap, the template's floating action button (icon only; FABs take no title). */
data class CarFab(val icon: CarIconId = CarIconId.LOCK, val command: CarCommand = CarCommand.MARK)

/** The newest impact this session knows about, for Not an event. */
data class LastImpact(val time: Instant, val gPeak: Double, val clipIds: List<String>, val historyId: Long?)

/** Everything the Home screen is drawn from. */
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
    const val TITLE = "A800S"
    const val NOT_CONNECTED = "Camera not connected"
    const val NOT_AVAILABLE = "Not available on this camera yet"
    const val PAIR_ON_PHONE = "Pair the camera in the DTT app on your phone when it's safe to do so."

    /** API §2.3 codes that mean the camera no longer knows this phone's key. */
    private val PAIRING_CODES = setOf("unknown_key", "auth_required", "session_expired")

    fun linkView(c: ConnectionState): LinkView = when (c) {
        is ConnectionState.Connected -> LinkView.CONNECTED
        is ConnectionState.Connecting -> LinkView.CONNECTING
        ConnectionState.NotPaired -> LinkView.NOT_PAIRED
        is ConnectionState.Disconnected -> if (needsPairing(c.problem)) LinkView.PAIR_AGAIN else LinkView.NOT_REACHABLE
    }

    /** The connection manager keeps `CameraApiException.message` ("code: message") as the problem. */
    fun needsPairing(problem: String?): Boolean {
        if (problem == null) return false
        val code = problem.substringBefore(':').trim()
        return code in PAIRING_CODES || problem.contains("revoked", ignoreCase = true)
    }

    /** Which feature (API §1 `hello`) a command needs. The core build hides what core lacks. */
    fun requiredFeature(cmd: CarCommand): Feature? = when (cmd) {
        CarCommand.MARK -> Feature.MOMENTS
        CarCommand.PHOTO -> Feature.ACTIONS
        CarCommand.MIC -> Feature.SETTINGS
        CarCommand.CAMERA_VIEW -> Feature.LIVE
        CarCommand.NOT_EVENT -> Feature.NOT_EVENT
        CarCommand.RECONNECT, CarCommand.NONE -> null
    }

    fun home(i: CarInputs): CarHome {
        val connected = i.connection is ConnectionState.Connected
        val s = if (connected) i.state else null
        val dash = "–"
        fun gated(cmd: CarCommand, text: String): String =
            if (connected && requiredFeature(cmd)?.let { it !in i.features } == true) NOT_AVAILABLE else text

        val mic = s?.recording?.audio
        val tiles = listOf(
            CarTile(TileKey.STATUS, statusText(i), CarIconId.CAMERA, if (connected) CarCommand.NONE else CarCommand.RECONNECT),
            CarTile(TileKey.STORAGE, s?.let(::storageText) ?: dash, CarIconId.STORAGE),
            CarTile(TileKey.HEAT, s?.let(::heatText) ?: dash, CarIconId.HEAT),
            CarTile(TileKey.PHOTO, gated(CarCommand.PHOTO, "Front and rear"), CarIconId.PHOTO, CarCommand.PHOTO),
            CarTile(
                TileKey.MIC, gated(CarCommand.MIC, if (mic == null) dash else if (mic) "On" else "Muted"),
                if (mic == false) CarIconId.MIC_OFF else CarIconId.MIC_ON, CarCommand.MIC,
            ),
            CarTile(TileKey.CAMERA_VIEW, gated(CarCommand.CAMERA_VIEW, "Live · rear"), CarIconId.VIDEOCAM, CarCommand.CAMERA_VIEW),
            CarTile(TileKey.NOT_EVENT, gated(CarCommand.NOT_EVENT, notEventText(i.lastImpact, i.zone)), CarIconId.EVENT, CarCommand.NOT_EVENT),
            CarTile(TileKey.GPS, s?.let(::gpsText) ?: dash, CarIconId.GPS),
            CarTile(TileKey.POWER, s?.let(::powerText) ?: dash, CarIconId.POWER),
        )
        return CarHome(TITLE, tiles, CarFab())
    }

    fun statusText(i: CarInputs): String = when (linkView(i.connection)) {
        LinkView.NOT_PAIRED -> "Not paired · pair on your phone"
        LinkView.PAIR_AGAIN -> "Pair again on your phone"
        LinkView.CONNECTING -> "Connecting…"
        LinkView.NOT_REACHABLE -> "Not reachable · tap to retry"
        LinkView.CONNECTED -> {
            val s = i.state
            val r = s?.recording
            val rec = when (r?.state) {
                RecordingState.RECORDING -> if (r.eventActive) "Recording · saving clip" else "Recording"
                RecordingState.STOPPED -> "Not recording"
                RecordingState.STARTING -> "Starting"
                RecordingState.ERROR -> "Recording error"
                RecordingState.UNKNOWN, null -> "Connected"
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
            fOk -> "rear camera off"
            rOk -> "front camera off"
            else -> "no camera signal"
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
            SdState.MISSING -> "No card"
            SdState.FULL -> "Card full"
            SdState.ERROR -> "Card error"
            SdState.NEEDS_FORMAT -> "Card needs formatting"
            SdState.FORMATTING -> "Formatting"
            SdState.OK, SdState.SLOW, SdState.UNKNOWN -> {
                val used = if (sd.totalBytes > 0) 100 - (sd.freeBytes * 100 / sd.totalBytes).toInt() else 0
                val tail = when {
                    sd.state == SdState.SLOW -> "slow card"
                    !sd.loopOk -> "loop can't free space"
                    else -> "loop recording"
                }
                "$used% · $tail"
            }
        }
    }

    /**
     * The rear view's card (UI-11): the Camera tile's status and "storage · heat step". No
     * temperatures: they change every few seconds, and the host delays a template that refreshes
     * too often ("too many refreshes"), which would hold back the live/reconnecting line too.
     */
    fun rearCard(i: CarInputs): Pair<String, String> {
        val s = if (i.connection is ConnectionState.Connected) i.state else null
        val storage = s?.let(::storageText) ?: "–"
        val heat = s?.thermal?.let { "heat " + it.stepName.lowercase(Locale.getDefault()) } ?: "–"
        return statusText(i) to "$storage · $heat"
    }

    fun heatText(s: CameraState): String {
        val t = s.thermal ?: return "–"
        val name = t.stepName.replaceFirstChar { it.titlecase(Locale.getDefault()) }
        return "${t.batteryC.roundToInt()}° · $name"
    }

    fun gpsText(s: CameraState): String {
        val g = s.gps ?: return "–"
        return when (g.fix) {
            GpsFix.FIX_3D -> "3D fix · ${g.satellites} sat"
            GpsFix.FIX_2D -> "2D fix · ${g.satellites} sat"
            GpsFix.NONE, GpsFix.UNKNOWN -> "No fix"
        }
    }

    fun powerText(s: CameraState): String {
        val p = s.power ?: return "–"
        val base = when (p.source) {
            PowerSource.ACC -> "Car power"
            PowerSource.USB -> "USB"
            PowerSource.BATTERY -> "Battery" + (p.battery.pct?.let { " $it%" } ?: "")
            PowerSource.UNKNOWN -> "Unknown"
        }
        return if (p.parking) "$base · parking mode" else base
    }

    fun notEventText(last: LastImpact?, zone: ZoneId): String =
        if (last == null) "No recent impact" else "Impact ${g(last.gPeak)} · ${time(last.time, zone)}"

    fun g(v: Double): String = String.format(Locale.getDefault(), "%.1f g", v)

    fun time(t: Instant, zone: ZoneId): String =
        LocalDateTime.ofInstant(t, zone).toLocalTime().format(DateTimeFormatter.ofPattern("HH:mm", Locale.getDefault()))
}
