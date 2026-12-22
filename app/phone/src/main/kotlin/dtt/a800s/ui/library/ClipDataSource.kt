package dtt.a800s.ui.library

import android.net.Uri
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.BaseDataSource
import androidx.media3.datasource.DataSourceException
import androidx.media3.datasource.DataSpec
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.extractor.mp4.FragmentedMp4Extractor
import androidx.media3.extractor.text.SubtitleParser
import java.io.IOException

/**
 * Gives the player a [ClipStream]. A read waits for bytes that are still on the camera and never
 * fails for a lost link, so the player just buffers until the camera is back; ExoPlayer interrupts
 * the waiting thread for a seek and on release.
 */
@OptIn(UnstableApi::class)
internal class ClipDataSource(private val stream: ClipStream) : BaseDataSource(/* isNetwork = */ false) {
    private var uri: Uri? = null
    private var reader: ClipStream.Reader? = null
    private var left = 0L

    override fun open(dataSpec: DataSpec): Long {
        transferInitializing(dataSpec)
        val rest = stream.layout.size - dataSpec.position
        if (rest < 0) throw DataSourceException(PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE)
        left = if (dataSpec.length == C.LENGTH_UNSET.toLong()) rest else minOf(rest, dataSpec.length)
        uri = dataSpec.uri
        reader = stream.open(dataSpec.position)
        transferStarted(dataSpec)
        return left
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        if (left == 0L) return C.RESULT_END_OF_INPUT
        val n = (reader ?: throw IOException("not open")).read(buffer, offset, minOf(length.toLong(), left).toInt())
        if (n < 0) return C.RESULT_END_OF_INPUT
        left -= n
        bytesTransferred(n)
        return n
    }

    override fun getUri(): Uri? = uri

    override fun close() {
        uri = null
        reader?.let {
            reader = null
            it.close()
            transferEnded()
        }
    }

    companion object {
        /** Not one of the schemes [DefaultLoadControl] takes for files on the phone: [loadControl] sets the other times. */
        private const val SCHEME = "dtt-clip"

        fun source(stream: ClipStream): MediaSource =
            // One extractor, so the player looks for no other format first.
            ProgressiveMediaSource.Factory({ ClipDataSource(stream) }, ExtractorsFactory { arrayOf<Extractor>(FragmentedMp4Extractor(SubtitleParser.Factory.UNSUPPORTED)) })
                .createMediaSource(MediaItem.fromUri(Uri.fromParts(SCHEME, "clip", null)))

        /**
         * For a [ClipStream]: starts with 0.7 s of video, and again with 1.5 s after a stall. A 4K
         * clip has about 4.4 MB a second, so ExoPlayer's own target (125 MB) is too much of the
         * app's memory; 32 MB is about 7 s. What comes further ahead waits in the file, not in memory.
         */
        fun loadControl(): LoadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMsForStreaming(15_000, 30_000, 700, 1_500)
            .setTargetBufferBytes(32 shl 20)
            .build()
    }
}
