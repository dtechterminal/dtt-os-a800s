package dtt.a800s.nav

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.nav.NavSent
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.Want
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A map on its way to the camera. [bytes] of [total] are there; after the last the camera reads it back. */
data class MapSending(val id: String, val name: String, val bytes: Long, val total: Long) {
    val checking: Boolean get() = total > 0 && bytes >= total
}

data class MapSenderState(
    val sending: MapSending? = null,
    /** How the last one ended, until it is shown. */
    val message: String? = null,
    /** Counts the maps that arrived, so a screen reads the camera's list again. */
    val arrived: Int = 0,
)

/**
 * Sends one map pack at a time to the camera. It runs in the app's scope, so it goes on when the
 * screen is left, and holds the link for as long. An attempt that stops goes on from where it
 * stopped the next time (the camera keeps the part it has).
 */
class MapSender(private val repo: CameraRepository, private val session: CameraSession, private val scope: CoroutineScope) {
    private val _state = MutableStateFlow(MapSenderState())
    val state: StateFlow<MapSenderState> = _state.asStateFlow()
    private var job: Job? = null

    @Synchronized fun send(map: PhoneMap) {
        if (job?.isActive == true) return
        _state.update { it.copy(sending = MapSending(map.info.id, map.info.name, 0, map.info.bytes), message = null) }
        job = scope.launch {
            session.want(Want.DOWNLOAD)
            var sent: NavSent? = null
            val message = try {
                repo.navSendPack(map.file) { sent = it }.collect { p ->
                    _state.update { it.copy(sending = it.sending?.copy(bytes = p.bytes, total = p.totalBytes ?: map.info.bytes)) }
                }
                when {
                    sent?.installed == true -> null
                    else -> refused(sent?.error)
                }
            } catch (e: CancellationException) {
                _state.update { it.copy(sending = null) }
                throw e
            } catch (e: CameraApiException) {
                NavText.error(e)
            } finally {
                session.release(Want.DOWNLOAD)
            }
            _state.update { it.copy(sending = null, message = message ?: tr("{0} is on the camera.", map.info.name), arrived = it.arrived + if (message == null) 1 else 0) }
        }
    }

    @Synchronized fun cancel() {
        job?.cancel()
    }

    fun messageShown() = _state.update { it.copy(message = null) }

    private fun refused(error: String?): String = when (error) {
        null -> tr("The camera is still checking the map. Look again in a minute.")
        "bad_pack" -> tr("The camera found the map damaged after the transfer and did not keep it. Send it again.")
        else -> tr("The camera did not keep the map ({0}).", error)
    }
}

/** The camera's answers about maps and routes, in the owner's words. */
object NavText {
    fun error(e: CameraApiException): String = when (e.code) {
        ErrorCodes.MOVING -> tr("The car is moving. Maps are sent and removed only while it stands still, so recording is not disturbed.")
        ErrorCodes.MAPS_FULL -> tr("The camera has no room left for this map. Remove another map from the camera first.")
        ErrorCodes.NO_SPACE -> tr("The memory card has no room for this map.")
        ErrorCodes.SD_MISSING -> tr("The camera has no memory card.")
        ErrorCodes.PACK_MISSING -> tr("The camera does not have the map of this route. Send the map to the camera first.")
        ErrorCodes.BAD_ROUTE -> tr("The camera did not accept the route. Its map may be another version: send the map again.")
        ErrorCodes.GUIDANCE_OFF -> tr("Route guidance is off.")
        ErrorCodes.ADDON_MISSING -> tr("Navigation is not installed on the camera.")
        "cancelled" -> tr("Sending was stopped. It goes on from there the next time.")
        ErrorCodes.CAMERA_UNAVAILABLE -> tr("The connection to the camera was lost.")
        else -> tr("The camera answered: {0}", e.message ?: e.code)
    }

    /** The next manoeuvre as the camera names it. */
    fun turn(turn: String?, exit: Int): String? = when (turn) {
        "depart" -> tr("Start driving")
        "slight_left" -> tr("Keep slightly left")
        "left" -> tr("Turn left")
        "sharp_left" -> tr("Turn sharply left")
        "slight_right" -> tr("Keep slightly right")
        "right" -> tr("Turn right")
        "sharp_right" -> tr("Turn sharply right")
        "uturn" -> tr("Turn around")
        "keep_left" -> tr("Keep left")
        "keep_right" -> tr("Keep right")
        "roundabout" -> if (exit in 1..20) tr("At the roundabout, take exit {0}", exit) else tr("Enter the roundabout")
        "arrive" -> tr("Arrive")
        else -> null
    }

    /** "350 m", "12.4 km". */
    fun distance(m: Double): String = when {
        m < 0 || m.isNaN() -> "–"
        m < 1000 -> "${if (m < 100) Math.round(m / 10) * 10 else Math.round(m / 50) * 50} m"
        else -> String.format(java.util.Locale.getDefault(), "%.1f km", m / 1000)
    }
}
