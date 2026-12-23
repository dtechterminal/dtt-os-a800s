package dtt.a800s.car

import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.SdCard
import dtt.a800s.camera.SdState
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.time.ZoneId

/** One heads-up alert on the car screen (AutoAlert board): a title, one line, OK. */
data class CarAlert(
    val kind: Kind,
    val title: String,
    val text: String,
    /** False: an update of the same kind replaces the alert quietly (`setOnlyAlertOnce`). */
    val realert: Boolean = true,
) {
    /** One notification per kind, so a newer alert of a kind replaces the older one. */
    enum class Kind(val id: Int) { IMPACT(7101), HEAT(7102), STORAGE(7103), DISCONNECTED(7104), RECORDING(7105) }
}

/**
 * Which camera events reach the car screen and how (IT-1: "notify users about an event"; IN-1:
 * only when relevant to the driver). Impacts, heat steps up, storage trouble, recording errors and
 * a lost camera are alerts; a marked moment or an undone event is a short toast.
 */
object CarAlertPolicy {
    fun forEvent(e: CameraEvent, zone: ZoneId = ZoneId.systemDefault()): CarAlert? = when (e) {
        is CameraEvent.GSensor -> if (e.clipIds.isEmpty()) notSaved(e, zone) else CarAlert(
            CarAlert.Kind.IMPACT,
            tr("Impact saved · {0}", CarModel.g(e.gPeak)),
            tr("The {0} clip is locked, front and rear. Review it on your phone once parked.", CarModel.time(e.time, zone)),
        )
        is CameraEvent.Heat -> if (e.step > e.previousStep && e.step >= 1) heat(e.step, e.actions) else null
        is CameraEvent.Storage -> storageEvent(e)
        is CameraEvent.RecordingError -> CarAlert(CarAlert.Kind.RECORDING, tr("Camera stopped recording"), e.message.ifBlank { tr("Check the camera when parked.") })
        else -> null
    }

    /** Short confirmations, shown as a `CarToast` while the app is on screen. */
    fun toastFor(e: CameraEvent): String? = when (e) {
        is CameraEvent.MomentMarked -> tr("Clip locked")
        is CameraEvent.NotEvent -> tr("Clip unlocked: back in the loop")
        else -> null
    }

    /** The owner keeps old event clips and their space on the card is full (API §10.1 "Card space"). */
    private fun notSaved(e: CameraEvent.GSensor, zone: ZoneId) = CarAlert(
        CarAlert.Kind.IMPACT,
        tr("Impact not saved · {0}", CarModel.g(e.gPeak)),
        tr("No space left for event clips. The {0} clip is a normal one and will be overwritten: save it on your phone once parked.", CarModel.time(e.time, zone)),
    )

    fun heat(step: Int, actions: Set<String>): CarAlert {
        val name = when (step) {
            1 -> tr("Camera is warm")
            2 -> tr("Camera is hot")
            else -> tr("Camera is very hot")
        }
        val did = actions.mapNotNull(::actionWords)
        val text = if (did.isEmpty()) tr("Step {0}: recording continues.", step) else tr("Step {0}: {1}.", step, did.joinToString(", "))
        return CarAlert(CarAlert.Kind.HEAT, name, text)
    }

    private fun actionWords(a: String): String? = when (a) {
        "screen_dim" -> tr("screen dimmed")
        "live_off" -> tr("live view off")
        "downloads_paused" -> tr("downloads paused")
        "fps_reduced" -> tr("frame rate lowered")
        "shutdown_pending" -> tr("shutting down soon")
        else -> null
    }

    private fun storageEvent(e: CameraEvent.Storage): CarAlert? {
        val (title, text) = when (e.reason) {
            "card_removed" -> tr("Card removed") to tr("The camera is not recording to a card.")
            "needs_format" -> tr("Card needs formatting") to tr("Format it from the phone when parked.")
            "write_error" -> tr("Card write error") to tr("Clips may be lost. Check the card when parked.")
            "events_overwritten" -> tr("Event clips overwritten") to tr("The card was full of locked clips.")
            "slow_writes" -> if (e.level == "critical") tr("Card too slow") to tr("Clips may be lost. Replace the card.") else return null
            "low_space" -> if (e.level == "critical") tr("Storage full") to tr("Locked clips fill the card. Free space on the phone when parked.") else return null
            else -> if (e.level == "critical") tr("Storage problem") to tr("Check the card when parked.") else return null
        }
        return CarAlert(CarAlert.Kind.STORAGE, title, text, realert = true)
    }

    /** From the state, in case the event was missed (snapshot with `lost`). Fires on a change into trouble only. */
    fun forStorageState(prev: SdCard?, now: SdCard?): CarAlert? {
        if (now == null || prev == null || prev.state == now.state) return null
        val (title, text) = when (now.state) {
            SdState.FULL -> tr("Storage full") to tr("Locked clips fill the card. Free space on the phone when parked.")
            SdState.MISSING -> tr("Card removed") to tr("The camera is not recording to a card.")
            SdState.ERROR -> tr("Card error") to tr("Clips may be lost. Check the card when parked.")
            SdState.NEEDS_FORMAT -> tr("Card needs formatting") to tr("Format it from the phone when parked.")
            else -> return null
        }
        return CarAlert(CarAlert.Kind.STORAGE, title, text, realert = false)
    }

    val DISCONNECTED: CarAlert get() = CarAlert(
        CarAlert.Kind.DISCONNECTED,
        tr("Camera disconnected"),
        tr("The phone lost the camera's Wi-Fi. It keeps trying; the camera keeps recording."),
    )
}

/**
 * Alerts "Camera disconnected" only when a connected camera stays away for [graceMs] (the
 * connection manager retries 1, 2, 4, 8 s first), and withdraws it when the camera is back.
 */
class DisconnectAlerter(
    private val scope: CoroutineScope,
    private val graceMs: Long,
    private val post: (CarAlert) -> Unit,
    private val cancel: (CarAlert.Kind) -> Unit,
) {
    private var wasConnected = false
    private var pending: Job? = null
    private var shown = false

    fun onConnection(c: ConnectionState) {
        when (c) {
            is ConnectionState.Connected -> {
                wasConnected = true
                pending?.cancel()
                pending = null
                if (shown) {
                    shown = false
                    cancel(CarAlert.Kind.DISCONNECTED)
                }
            }
            ConnectionState.NotPaired -> {
                wasConnected = false
                pending?.cancel()
                pending = null
            }
            is ConnectionState.Connecting, is ConnectionState.Disconnected -> {
                if (wasConnected && pending == null && !shown) {
                    pending = scope.launch {
                        delay(graceMs)
                        shown = true
                        pending = null
                        post(CarAlertPolicy.DISCONNECTED)
                    }
                }
            }
        }
    }
}
