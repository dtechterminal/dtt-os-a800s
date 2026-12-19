package dtt.a800s.ui.library

import dtt.a800s.camera.Clip
import java.time.Instant

/**
 * The camera's last clip listing, kept for the process (A35): Library shows it while the camera is
 * out of reach instead of a spinner. Per camera, so another pairing never shows this one's clips.
 */
class ClipListCache {
    data class Entry(val cameraId: String, val clips: List<Clip>, val at: Instant)

    @Volatile private var entry: Entry? = null

    fun get(cameraId: String?): Entry? = entry?.takeIf { cameraId != null && it.cameraId == cameraId }

    fun put(cameraId: String?, clips: List<Clip>, at: Instant) {
        entry = cameraId?.let { Entry(it, clips, at) }
    }
}
