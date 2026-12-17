package dtt.a800s.car

import dtt.a800s.camera.CameraState
import dtt.a800s.camera.GpsFix
import kotlin.math.abs

/** One reading of the car's speed from the host (`CarInfo.addSpeedListener`). */
sealed interface SpeedReading {
    /** `CarValue.STATUS_SUCCESS` with a raw speed in m/s. */
    data class Known(val mps: Float) : SpeedReading

    /** `STATUS_UNKNOWN`: the car has not said yet. */
    data object Unknown : SpeedReading

    /** `STATUS_UNAVAILABLE` / `STATUS_UNIMPLEMENTED`, or the host is below Car API 3. */
    data object Unavailable : SpeedReading

    /** The user has not granted `com.google.android.gms.permission.CAR_SPEED`. */
    data object NoPermission : SpeedReading
}

/** Whether the camera view may show a picture (UI-7). Only [OPEN] shows one. */
enum class GateState {
    OPEN,
    /** No reading from the car yet. */
    WAITING,
    MOVING,
    NO_SIGNAL,
    NO_PERMISSION,
}

/**
 * UI-7: no camera imagery unless the car is parked. Fails closed: anything not known to be
 * stationary counts as driving.
 *
 * Two layers, because Android Auto gives a projected app no gear, parking-brake or driving-state
 * signal (only speed, `CarInfo`):
 * 1. **Entry** is host-enforced: the Camera view tile uses `ParkedOnlyOnClickListener`, so the
 *    host runs it only when it knows the car is parked; while driving it shows its own
 *    "only while parked" message instead.
 * 2. **While open**, this gate watches the car's speed and closes the view on any motion or as
 *    soon as speed is unknown, unavailable or not permitted. The camera's own GPS speed can
 *    close it too (never open it).
 */
class ParkedGate(
    /** Raw speed at or below this counts as stationary (m/s; DHU `speed 0` gives exactly 0). */
    private val stationaryMps: Float = 0.3f,
    /** Camera GPS speed above this closes the view (GPS jitters near 0 when parked). */
    private val cameraMovingMps: Double = 1.5,
) {
    fun evaluate(car: SpeedReading?, camera: CameraState? = null): GateState {
        val gate = when (car) {
            null -> GateState.WAITING
            SpeedReading.NoPermission -> GateState.NO_PERMISSION
            SpeedReading.Unknown, SpeedReading.Unavailable -> GateState.NO_SIGNAL
            is SpeedReading.Known ->
                if (car.mps.isNaN() || abs(car.mps) > stationaryMps) GateState.MOVING else GateState.OPEN
        }
        if (gate == GateState.OPEN && cameraSaysMoving(camera)) return GateState.MOVING
        return gate
    }

    private fun cameraSaysMoving(s: CameraState?): Boolean {
        val g = s?.gps ?: return false
        if (g.fix != GpsFix.FIX_2D && g.fix != GpsFix.FIX_3D) return false
        val v = g.speedMps ?: return false
        return v > cameraMovingMps
    }

    companion object {
        /** What the camera view says instead of the picture. */
        fun message(g: GateState): String = when (g) {
            GateState.OPEN -> "Parked · closes when the car moves"
            GateState.WAITING -> "Checking that the car is stopped…"
            GateState.MOVING -> "The car is moving, so the camera view is off."
            GateState.NO_SIGNAL -> "This car doesn't tell apps its speed, so the camera view stays off."
            GateState.NO_PERMISSION -> "Allow \"car speed\" for DTT on your phone when it's safe to do so. Until then the camera view stays off."
        }
    }
}
