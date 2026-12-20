package dtt.a800s.media

import android.graphics.Bitmap
import android.graphics.PixelFormat
import android.media.ImageReader
import androidx.core.graphics.createBitmap
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.live.LivePlayer
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Pictures for the media card from the camera's live stream (UI-11 variant A), not its still
 * endpoint: the live stream sends many frames a second, while stills are limited to one every
 * 2–5 s (API §6). Only the newest frame is kept; [run] hands one to [onFrame] every `everyMs`
 * (Android Auto's redraw rate, measured), so slow composing never queues up old pictures.
 *
 * - The simulated camera streams JPEGs: they are decoded directly.
 * - A real camera streams H.264/H.265: [LivePlayer] decodes into an [ImageReader] and the newest
 *   image is copied out. (Not yet run against a real camera.)
 *
 * Uses one of the camera's two live viewer slots while it runs.
 */
class LiveArt(private val repo: CameraRepository) {

    /**
     * Streams [side] until the stream ends or no frame arrives for [stallMs]. [repeat]: also hand
     * over an unchanged frame on every tick (debug measurement of Android Auto's redraw rate). Returns the stop
     * code (`session_limit`, `heat`, …, [RearViewPolicy.STALLED], or null for a dropped link).
     */
    suspend fun run(side: CameraSide, everyMs: () -> Long, repeat: () -> Boolean = { false }, stallMs: Long = RearViewPolicy.STALL_MS, onFrame: suspend (Bitmap) -> Unit): String? {
        val jpeg = AtomicReference<ByteArray?>(null)
        var lastArrival = System.nanoTime()
        var end: String? = null
        // The reader is replaced (a new Meta: new parameter sets after a recorder restart) on the
        // stream's thread while the ticker copies its newest image on another. Closing an
        // ImageReader unmaps its images, so a copy running at that moment read freed memory:
        // SIGSEGV in Bitmap.copyPixelsFromBuffer (LiveArt.toBitmap), which killed the full app
        // twice on the drive of 20 Dec 2026 and with it the Android Auto live view. Every use and
        // every close of the reader holds this lock.
        val lock = Any()
        var reader: ImageReader? = null
        var player: LivePlayer? = null
        try {
            coroutineScope {
                val collector = launch {
                    try {
                        repo.live(side).takeWhile { it !is LiveFrame.End || run { end = it.code; false } }.collect { f ->
                            lastArrival = System.nanoTime()
                            when (f) {
                                is LiveFrame.Meta -> if (f.format != "jpeg" && f.width > 0 && f.height > 0) {
                                    // The old decoder lets go of its Surface before the reader closes.
                                    player?.release()
                                    player = null
                                    synchronized(lock) {
                                        reader?.close()
                                        reader = null
                                    }
                                    val r = ImageReader.newInstance(f.width, f.height, PixelFormat.RGBA_8888, 2)
                                    val p = LivePlayer(object : LivePlayer.Listener {
                                        override fun onVideoSize(width: Int, height: Int) = Unit
                                        override fun onError(message: String) = Unit
                                    })
                                    p.setSurface(r.surface, f.width, f.height)
                                    p.onFrame(f)
                                    synchronized(lock) { reader = r }
                                    player = p
                                }
                                is LiveFrame.Init -> player?.onFrame(f)
                                is LiveFrame.Media -> if (player == null) jpeg.set(f.bytes) else player?.onFrame(f)
                                is LiveFrame.End -> Unit
                            }
                        }
                    } catch (e: CameraApiException) {
                        end = e.code
                    }
                }
                var lastJpeg: ByteArray? = null
                while (collector.isActive) {
                    delay(everyMs())
                    if ((System.nanoTime() - lastArrival) / 1_000_000 > stallMs) {
                        end = RearViewPolicy.STALLED
                        collector.cancel()
                        break
                    }
                    val bmp = withContext(Dispatchers.Default) {
                        val copied = synchronized(lock) {
                            reader?.let { r -> Copied(r.acquireLatestImage()?.use { img -> toBitmap(img) }) }
                        }
                        if (copied != null) {
                            copied.bitmap
                        } else {
                            val b = jpeg.get()
                            // An unchanged frame is not sent again (except to measure the host's rate).
                            if (b == null || (b === lastJpeg && !repeat())) null else {
                                lastJpeg = b
                                MediaArt.decode(b, MediaArt.PLAYING_SIDE * 2)
                            }
                        }
                    } ?: continue
                    onFrame(bmp)
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            end = e.code
        } catch (_: Exception) {
            // A dropped link ends the stream with an exception: retry with backoff (null code).
        } finally {
            player?.release()
            synchronized(lock) {
                reader?.close()
                reader = null
            }
        }
        return end
    }

    /** A copy attempt on a reader: [bitmap] null when it had no new image or the copy failed. */
    private class Copied(val bitmap: Bitmap?)

    /** Null when the image's buffer is shorter than its stride says (skips the frame). */
    private fun toBitmap(img: android.media.Image): Bitmap? {
        val plane = img.planes[0]
        val rowPx = plane.rowStride / plane.pixelStride
        // copyPixelsFromBuffer needs rowStride × height bytes; a buffer whose last row is not
        // padded is shorter by the padding.
        if (plane.buffer.remaining() < plane.rowStride.toLong() * img.height) return null
        val full = createBitmap(rowPx, img.height)
        full.copyPixelsFromBuffer(plane.buffer)
        if (rowPx == img.width) return full
        val cut = Bitmap.createBitmap(full, 0, 0, img.width, img.height)
        full.recycle()
        return cut
    }
}
