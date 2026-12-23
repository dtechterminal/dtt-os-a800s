package dtt.a800s.car

import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.camera.logic.KnownSettings
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CancellationException

/**
 * Runs the car screen's one-tap actions on the shared [CameraRepository] through the app's
 * connection ([CameraSession]). Returns the short text for a `CarToast`.
 */
class CarActions(private val repo: CameraRepository, private val session: CameraSession) {

    /** Mark this moment, Photo, Mic and Retry. Camera view and Not an event open screens instead. */
    suspend fun run(cmd: CarCommand): String = when (cmd) {
        CarCommand.RECONNECT -> {
            if (session.paired.value == null) {
                CarModel.PAIR_ON_PHONE
            } else {
                session.reconnect()
                "Connecting…"
            }
        }
        CarCommand.NONE, CarCommand.CAMERA_VIEW, CarCommand.NOT_EVENT -> ""
        CarCommand.MARK -> guarded(cmd) {
            repo.markMoment()
            "Marking: 30 s before and after are kept"
        }
        CarCommand.PHOTO -> guarded(cmd) {
            repo.action(CameraAction.PHOTO)
            "Photo taken"
        }
        CarCommand.MIC -> guarded(cmd) {
            val on = session.state.value?.recording?.audio ?: true
            KnownSettings.setAudio(repo, !on)
            if (on) "Mic muted" else "Mic on"
        }
    }

    /** Not an event for [last]: the camera moves the impact clip back to Normal (API §9.2). */
    suspend fun notAnEvent(last: LastImpact): String = guarded(CarCommand.NOT_EVENT) {
        val r = repo.notAnEvent(last.clipIds)
        when {
            r.moved.isNotEmpty() -> "Clip unlocked: back in the loop"
            r.failed.isNotEmpty() -> "Couldn't unlock: ${r.failed.values.first().code}"
            else -> "Nothing to unlock"
        }
    }

    /** Null when [cmd] may run now; otherwise why not. */
    fun blocker(cmd: CarCommand): String? {
        if (session.connection.value !is ConnectionState.Connected) {
            return if (session.paired.value == null) CarModel.PAIR_ON_PHONE else CarModel.NOT_CONNECTED
        }
        val f = CarModel.requiredFeature(cmd) ?: return null
        return if (f in session.features.value) null else CarModel.NOT_AVAILABLE
    }

    private suspend fun guarded(cmd: CarCommand, block: suspend () -> String): String {
        blocker(cmd)?.let { return it }
        return try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            when (e.code) {
                ErrorCodes.NOT_SUPPORTED -> CarModel.NOT_AVAILABLE
                ErrorCodes.NOT_CONNECTED -> CarModel.NOT_CONNECTED
                ErrorCodes.EVENT_SPACE_FULL -> tr("Not kept: no space left for event clips")
                ErrorCodes.BUSY, ErrorCodes.RATE_LIMITED -> "Camera busy, try again"
                else -> "Didn't work: ${e.code}"
            }
        } catch (_: Exception) {
            CarModel.NOT_CONNECTED
        }
    }
}
