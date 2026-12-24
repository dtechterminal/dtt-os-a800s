package dtt.a800s.camera.nav

import java.io.File

/** A map pack on the camera's card (`GET /api/v1/nav`, API §20). */
data class NavPack(
    /** Names this build of the pack; a route names the pack it was made on. */
    val id: String,
    val name: String,
    val credit: String,
    val bytes: Long,
    /** Seconds since 1970. */
    val builtS: Long,
    /** The date of the map data, when the pack says. */
    val dataS: Long?,
)

/** A pack being sent to the camera or checked by it. */
data class NavUpload(val id: String, val size: Long, val received: Long, val state: State, val error: String?) {
    enum class State { RECEIVING, VERIFYING, FAILED }
}

/** The route the camera holds. */
data class NavRouteHeld(val pack: String, val edges: Int, val seconds: Int)

/** Where the drive stands on the camera (its `nav` section). */
data class NavGuidance(
    val state: State,
    /** The next manoeuvre as the camera names it (`left`, `roundabout`, `arrive`, ...), if any. */
    val turn: String?,
    val exit: Int,
    val distM: Double,
    val road: String,
    val leftM: Double,
    val leftS: Double,
) {
    /** [LOST]: the camera cannot use the map or the route any more and has stopped guiding. */
    enum class State { ON, OFF, ARRIVED, LOST }
}

/** Where the camera is, from its GPS. */
data class NavPosition(val lat: Double, val lon: Double, val speedMps: Double, val courseDeg: Double?)

/** `GET /api/v1/nav`. */
data class NavStatus(
    val packs: List<NavPack> = emptyList(),
    /** All files in the camera's maps folder together at most. */
    val maxBytes: Long = 0,
    val usedBytes: Long = 0,
    /** Free on the card; null without a card. */
    val freeBytes: Long? = null,
    val card: Boolean = false,
    /** The car moves: maps are not written then. Null: the camera has no GPS fix. */
    val moving: Boolean? = null,
    val position: NavPosition? = null,
    val upload: NavUpload? = null,
    /**
     * The navigation add-on is on the camera. It is not part of the camera's software: without it
     * the camera takes no map and no route (`addon_missing`).
     */
    val addon: Boolean = true,
    /** Route guidance is switched on (the camera's setting [SETTING]); off, it takes no route. */
    val guidanceOn: Boolean = false,
    val route: NavRouteHeld? = null,
    val guidance: NavGuidance? = null,
) {
    companion object {
        /** The camera's switch for route guidance, `ON` or `OFF`. */
        const val SETTING = "route_guidance"
    }

    /** Room for a pack of [bytes] that would replace the pack [id] if the camera has it. */
    fun roomFor(id: String, bytes: Long): Boolean {
        val same = packs.firstOrNull { it.id == id }?.bytes ?: 0
        return usedBytes - same + bytes <= maxBytes
    }
}

/** How sending a pack ended ([dtt.a800s.camera.CameraRepository.navSendPack]). */
data class NavSent(val id: String, val installed: Boolean, val error: String?)

/** What a pack file on the phone says about itself. */
data class MapPackInfo(
    val id: String,
    val name: String,
    val credit: String,
    val bytes: Long,
    val builtS: Long,
    val dataS: Long?,
    val south: Double,
    val west: Double,
    val north: Double,
    val east: Double,
) {
    fun contains(lat: Double, lon: Double) = lat in south..north && lon in west..east
}

/** A place found by name in a pack. */
data class MapPlace(val kind: String, val lat: Double, val lon: Double, val name: String, val place: String)

/** One manoeuvre of a planned route. */
data class MapStep(val atM: Double, val turn: String, val exit: Int, val road: String)

/** A route worked out on the phone, ready to send. */
class MapRoute(
    /** What the camera takes (`PUT /api/v1/nav/route`). */
    val bytes: ByteArray,
    val pack: String,
    val meters: Double,
    val seconds: Int,
    /** Latitude and longitude of the line's points. */
    val line: List<Pair<Double, Double>>,
    val steps: List<MapStep>,
    /** How far the nearest road is from where the route was asked to end, metres. */
    val endOffM: Double,
)

/** How planning ended. */
sealed interface MapPlan {
    class Found(val route: MapRoute) : MapPlan
    data object NoRoadAtStart : MapPlan
    data object NoRoadAtEnd : MapPlan
    data object NoWay : MapPlan
    data object TooFar : MapPlan
}

/**
 * Map pack files on the phone: what they are, places by name, and routes. All on the phone, from
 * the file alone (dtt-core's `navplan`). The calls block.
 */
interface MapPacks {
    /** What [file] is, or null when it is no map pack. */
    fun info(file: File): MapPackInfo?

    /** Places, streets and points in [file] whose names answer [query], best first. */
    fun search(file: File, query: String, near: Pair<Double, Double>?, max: Int = 30): List<MapPlace>

    /** The fastest route on [file]; [courseDeg] when the car moves. Throws [IllegalArgumentException] for an unreadable pack. */
    fun plan(file: File, from: Pair<Double, Double>, courseDeg: Double?, to: Pair<Double, Double>, avoidTolls: Boolean): MapPlan
}
