package dtt.a800s.library

import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.ImageBitmapConfig
import androidx.compose.ui.graphics.colorspace.ColorSpace
import androidx.compose.ui.graphics.colorspace.ColorSpaces
import dtt.a800s.TestRig
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.DeleteResult
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FilePage
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.GpsLog
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.time.Instant
import java.time.LocalDateTime
import java.util.concurrent.CountDownLatch

/** A decoded picture without Android: [jpeg] tells which one. */
class FakePicture(val jpeg: ByteArray, override val width: Int = 640, override val height: Int = 360) : ImageBitmap {
    override val colorSpace: ColorSpace = ColorSpaces.Srgb
    override val config: ImageBitmapConfig = ImageBitmapConfig.Argb8888
    override val hasAlpha = false
    override fun prepareToDraw() = Unit
    override fun readPixels(buffer: IntArray, startX: Int, startY: Int, width: Int, height: Int, bufferOffset: Int, stride: Int) = Unit
}

private val DAY = LocalDateTime.of(2026, 12, 17, 12, 0)

/** The clip recorded [minute] minutes before noon: a higher number is older. */
fun clip(minute: Int, durationS: Double? = 60.0, growing: Boolean = false, thumb: Boolean = true): Clip {
    val base = "NO20261217-%06d".format(9_999 - minute)
    val file = ClipFile(
        CameraSide.FRONT, "${base}F.mp4", "Normal/Front/${base}F.mp4", 1_000L + minute, Instant.ofEpochSecond(1_797_000_000L - minute * 60),
        FileKind.VIDEO, growing, thumb,
    )
    return Clip("Normal/$base", ClipCategory.NORMAL, "NO", DAY.minusMinutes(minute.toLong()), 9_999 - minute, durationS, false, null, false, listOf(file))
}

/** A camera with the test's own clips, pages the test can hold back, and its calls counted. */
class ListCamera(rig: TestRig, var clips: List<Clip>) : CameraRepository by rig.fake {
    val asked = mutableListOf<FileQuery>()
    val pictures = mutableListOf<String>()

    /** Set: a page (by its number from 0, of all asked for) is answered when this completes. What it holds is what was there when asked. */
    val hold = HashMap<Int, CompletableDeferred<Unit>>()
    var fails: CameraApiException? = null
    var gps: CompletableDeferred<Unit>? = null
    val gpsAsked = CountDownLatch(1)

    /** Set: the Library's own pages wait for it ([hold] goes by number, whoever asked). */
    var holdList: CompletableDeferred<Unit>? = null
    var holdDelete: CompletableDeferred<Unit>? = null

    override suspend fun files(query: FileQuery): FilePage {
        val n = asked.size
        asked += query
        val from = query.cursor?.toInt() ?: 0
        val page = FilePage(clips.drop(from).take(query.limit), (from + query.limit).takeIf { it < clips.size }?.toString())
        hold[n]?.await()
        if (query.category == null) holdList?.await()
        fails?.let { throw it }
        return page
    }

    override suspend fun delete(paths: List<String>, ids: List<String>, includeProtected: Boolean): DeleteResult {
        // As the real one: a caller that leaves waits for the camera's answer and does not get it.
        withContext(NonCancellable) {
            holdDelete?.await()
            clips = clips.filter { it.id !in ids }
        }
        currentCoroutineContext().ensureActive()
        return DeleteResult(ids, emptyMap())
    }

    override suspend fun thumbnail(path: String): ByteArray? {
        pictures += path
        return path.toByteArray()
    }

    override suspend fun gpsLogs(): List<GpsLog> {
        gpsAsked.countDown()
        gps?.await()
        return emptyList()
    }
}
