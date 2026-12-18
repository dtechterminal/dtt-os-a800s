package dtt.a800s.media

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.RecordingState
import dtt.a800s.car.CarModel
import dtt.a800s.car.LinkView
import dtt.a800s.connection.ConnectionState
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

/**
 * UI-11 variant A as plain rules (no Android types): Android Auto's media card shows the newest
 * camera still as album art, rear camera first. The "track" is a camera; the subtitle says the
 * recording state and when the picture was taken, so a stale picture reads as stale.
 */
object RearMedia {
    const val ROOT_ID = "dtt.root"
    const val REAR_ID = "dtt.camera.rear"
    const val FRONT_ID = "dtt.camera.front"

    /** Rear first: the card is a rear-view display. Next/previous on the card switch cameras. */
    val ORDER = listOf(CameraSide.REAR, CameraSide.FRONT)

    fun id(side: CameraSide): String = if (side == CameraSide.REAR) REAR_ID else FRONT_ID

    fun side(id: String?): CameraSide? = when (id) {
        REAR_ID -> CameraSide.REAR
        FRONT_ID -> CameraSide.FRONT
        else -> null
    }

    /**
     * Voice "play … on A800S rear" arrives as a search query: "front" picks the front camera,
     * anything else (including an empty query) the rear one.
     */
    fun sideForQuery(query: String?): CameraSide =
        if (query?.contains("front", ignoreCase = true) == true) CameraSide.FRONT else CameraSide.REAR

    fun title(side: CameraSide): String = if (side == CameraSide.REAR) "Rear camera" else "Front camera"

    /**
     * Artwork is resent every [refreshMs]: Android Auto redraws the card's art on each metadata
     * change (measured in the DHU, README "Android Auto"). Never faster than the camera's still
     * rule (API §6: 2–5 s, `PictureRules.refreshIntervalS`).
     */
    fun refreshMs(serverHintS: Int?): Long = dtt.a800s.camera.logic.PictureRules.refreshIntervalS(serverHintS) * 1_000L

    /** "Recording · 14:32:05" (picture time), or why there is no picture. */
    fun subtitle(c: ConnectionState, s: CameraState?, takenAt: Instant?, zone: ZoneId, failure: String? = null): String {
        when (CarModel.linkView(c)) {
            LinkView.CONNECTED -> Unit
            LinkView.CONNECTING -> return "Connecting to the camera…"
            LinkView.NOT_REACHABLE -> return CarModel.NOT_CONNECTED
            LinkView.NOT_PAIRED -> return "No camera paired · pair on your phone"
            LinkView.PAIR_AGAIN -> return "Pair again on your phone"
        }
        if (failure != null) return failure
        val rec = when (s?.recording?.state) {
            RecordingState.RECORDING -> if (s.recording?.eventActive == true) "Recording · saving clip" else "Recording"
            RecordingState.STOPPED -> "Not recording"
            RecordingState.STARTING -> "Starting"
            RecordingState.ERROR -> "Recording error"
            RecordingState.UNKNOWN, null -> "Connected"
        }
        return if (takenAt == null) "$rec · loading…" else "$rec · ${clock(takenAt, zone)}"
    }

    fun clock(t: Instant, zone: ZoneId): String =
        LocalDateTime.ofInstant(t, zone).toLocalTime().format(DateTimeFormatter.ofPattern("HH:mm:ss", Locale.ROOT))
}
