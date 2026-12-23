package dtt.a800s.camera.logic

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.FileKind

/**
 * Which file the Viewer plays for a clip, and from where.
 *
 * The front camera records 4K H.265 at up to 45 Mbit/s (a 60 s clip is 150–330 MB); recorderd
 * also writes a front low-res copy of every clip set (`.s_Front`, about 1 Mbit/s, 640×360), so
 * the Viewer plays that one: about 8 MB a minute, on the phone in a few seconds. Save still
 * fetches the full-quality files. The rear has no low-res copy on the A800S (API.md Q7), so it
 * plays its 1080p file. Without a low-res copy (stock cardv's card) the front plays its own file.
 */
object ClipPlayback {

    data class Source(
        val side: CameraSide,
        /** API path (`GET /api/v1/media/{path}`). */
        val path: String,
        /** File name for the phone's cache, unique per clip, camera and quality. */
        val cacheName: String,
        /** The low-res copy (preview quality) rather than the camera's own file. */
        val lowRes: Boolean,
    )

    /** The sides that can play: front first. */
    fun sides(clip: Clip): List<CameraSide> =
        CameraSide.entries.filter { s -> clip.files.any { it.camera == s && it.kind == FileKind.VIDEO } }

    /** The file to play for [side], or null when that camera has no video in [clip]. */
    fun source(clip: Clip, side: CameraSide, fullQuality: Boolean = false): Source? {
        val f = clip.files.firstOrNull { it.camera == side && it.kind == FileKind.VIDEO } ?: return null
        val low = f.lowResPath?.takeIf { !fullQuality }
        val path = low ?: f.path
        val base = f.name.substringBeforeLast('.')
        return Source(side, path, if (low != null) "$base-low.mp4" else "$base.mp4", low != null)
    }

    /**
     * Where to start, in seconds into the clip: a Performance result opens its clip at the run
     * (`clip_from_s`, API.md §17.6, which already starts 2 s before the launch); null, anything
     * past the clip or in its last second starts at 0.
     */
    fun startS(atS: Double?, durationS: Double?): Double {
        val t = atS ?: return 0.0
        if (t.isNaN() || t <= 0) return 0.0
        val d = durationS ?: return t
        return if (t >= d - 1) 0.0 else t
    }
}
