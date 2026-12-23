package dtt.a800s.nav

import dtt.a800s.camera.logic.NavPlace
import dtt.a800s.camera.logic.NavPlaces
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.File

/**
 * Saved places and the last destinations, in the app's private files that are never backed up.
 * They stay on this phone: not in a log, not in a report, not on the camera (it gets the route
 * only) and with no service.
 */
class PlacesStore(private val file: File) {
    private val _places = MutableStateFlow(NavPlaces.decode(runCatching { file.takeIf { it.isFile && it.length() < MAX_BYTES }?.readText() }.getOrNull()))
    val places: StateFlow<NavPlaces> = _places.asStateFlow()

    @Synchronized private fun change(f: (NavPlaces) -> NavPlaces) {
        val next = f(_places.value)
        _places.value = next
        runCatching {
            file.parentFile?.mkdirs()
            val tmp = File(file.path + ".tmp")
            tmp.writeText(next.encode())
            if (!tmp.renameTo(file)) {
                tmp.copyTo(file, overwrite = true)
                tmp.delete()
            }
        }
    }

    fun used(p: NavPlace, nowS: Long = System.currentTimeMillis() / 1000) = change { it.used(p, nowS) }
    fun save(p: NavPlace, name: String) = change { it.save(p, name) }
    fun remove(p: NavPlace) = change { it.remove(p) }
    fun clearRecent() = change { it.clearRecent() }

    private companion object {
        const val MAX_BYTES = 256L * 1024
    }
}
