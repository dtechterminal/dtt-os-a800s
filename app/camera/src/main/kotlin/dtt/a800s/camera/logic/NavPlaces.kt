package dtt.a800s.camera.logic

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull

/** A place the owner drove to or saved. Kept on the phone only. */
data class NavPlace(val name: String, val lat: Double, val lon: Double, val saved: Boolean = false, val usedS: Long = 0) {
    /** The same spot, to about ten metres. */
    fun sameSpot(o: NavPlace) = Math.abs(lat - o.lat) < 1e-4 && Math.abs(lon - o.lon) < 1e-4
}

/** The owner's saved places and the last destinations: newest first, saved ones never pushed out. */
data class NavPlaces(val places: List<NavPlace> = emptyList()) {
    val saved: List<NavPlace> get() = places.filter { it.saved }
    val recent: List<NavPlace> get() = places.filter { !it.saved }

    /** [p] was chosen as a destination at [nowS]. */
    fun used(p: NavPlace, nowS: Long): NavPlaces {
        val old = places.firstOrNull { it.sameSpot(p) }
        val next = (old ?: p.copy(saved = false)).copy(usedS = nowS, name = old?.takeIf { it.saved }?.name ?: p.name)
        return trimmed(listOf(next) + places.filter { !it.sameSpot(p) })
    }

    fun save(p: NavPlace, name: String): NavPlaces =
        trimmed(listOf(p.copy(name = name.trim().take(MAX_NAME).ifEmpty { p.name }, saved = true)) + places.filter { !it.sameSpot(p) })

    fun remove(p: NavPlace): NavPlaces = copy(places = places.filter { !it.sameSpot(p) })

    fun clearRecent(): NavPlaces = copy(places = saved)

    private fun trimmed(all: List<NavPlace>): NavPlaces {
        val recent = all.filter { !it.saved }.sortedByDescending { it.usedS }.take(MAX_RECENT)
        val saved = all.filter { it.saved }.take(MAX_SAVED)
        return NavPlaces(saved + recent)
    }

    fun encode(): String = JsonObject(
        mapOf(
            "v" to JsonPrimitive(1),
            "places" to JsonArray(
                places.map {
                    JsonObject(
                        mapOf(
                            "name" to JsonPrimitive(it.name),
                            "lat" to JsonPrimitive(it.lat),
                            "lon" to JsonPrimitive(it.lon),
                            "saved" to JsonPrimitive(it.saved),
                            "usedS" to JsonPrimitive(it.usedS),
                        ),
                    )
                },
            ),
        ),
    ).toString()

    companion object {
        const val MAX_RECENT = 10
        const val MAX_SAVED = 50
        const val MAX_NAME = 60

        /** A file that is missing, damaged or from elsewhere is an empty list. */
        fun decode(text: String?): NavPlaces = runCatching {
            val all = Json.parseToJsonElement(text.orEmpty()).jsonObject.getValue("places").jsonArray.take(4 * (MAX_SAVED + MAX_RECENT))
                .mapNotNull { e ->
                    val o = e.jsonObject
                    val lat = o["lat"]?.jsonPrimitive?.doubleOrNull ?: return@mapNotNull null
                    val lon = o["lon"]?.jsonPrimitive?.doubleOrNull ?: return@mapNotNull null
                    if (lat !in -90.0..90.0 || lon !in -180.0..180.0) return@mapNotNull null
                    NavPlace(
                        name = o["name"]?.jsonPrimitive?.content.orEmpty().filter { c -> !c.isISOControl() }.take(MAX_NAME),
                        lat = lat,
                        lon = lon,
                        saved = o["saved"]?.jsonPrimitive?.booleanOrNull ?: false,
                        usedS = o["usedS"]?.jsonPrimitive?.longOrNull ?: 0,
                    )
                }
            NavPlaces().trimmed(all)
        }.getOrDefault(NavPlaces())
    }
}
