package dtt.a800s.car

import android.annotation.SuppressLint
import android.content.Context
import android.os.ParcelFileDescriptor
import androidx.core.net.toUri
import dtt.a800s.camera.CameraSide
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.Languages
import dtt.a800s.i18n.tr
import dtt.a800s.live.LiveFrameSink
import java.io.DataInputStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * "A800S live": the live view and car alerts read from the full app over [LiveWire]. The full app
 * holds the camera link and runs the feed; this side only draws and shows the words.
 */
class RemoteLiveView(private val context: Context) {
    val side = MutableStateFlow(CameraSide.REAR)
    private val _status = MutableStateFlow(RearViewStatus())
    val status: StateFlow<RearViewStatus> = _status.asStateFlow()
    private val _line = MutableStateFlow("")
    /** The camera's status line ([CarModel.rearLine]), as the full app words it. */
    val line: StateFlow<String> = _line.asStateFlow()
    private val _overlay = MutableStateFlow<LiveWire.Rec.Overlay?>(null)
    /**
     * The car overlay's camera state ([CarOverlay]) from the session pipe; null while that pipe
     * is down or the full app is older (no speed or recording state is shown then, never a stale one).
     * Independent of the live stream: reconnects and camera switches leave it as it is.
     */
    val overlay: StateFlow<LiveWire.Rec.Overlay?> = _overlay.asStateFlow()

    private val _language = MutableStateFlow(I18n.lang)
    /** The full app's language: this package shows its words in the same one ([LiveWire.LANGUAGE]). */
    val language: StateFlow<String> = _language.asStateFlow()

    fun switchSide() {
        side.value = if (side.value == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT
    }

    /**
     * Runs until cancelled. [visible]: the car surface exists and the screen is started. The full
     * app only knows that frames are sent; when this app's decoder can't show them
     * ([LiveFrameSink.problem]) the status says so instead of "live".
     */
    suspend fun run(visible: Flow<Boolean>, sink: LiveFrameSink): Unit = coroutineScope {
        val feed = MutableStateFlow(RearViewStatus(side.value))
        launch { combine(feed, sink.problem) { f, problem -> f.shownBy(problem) }.collect { _status.value = it } }
        combine(visible, side) { v, s -> v to s }.distinctUntilChanged().collectLatest { (v, s) ->
            feed.value = RearViewStatus(s)
            if (!v) awaitCancellation()
            var failures = 0
            while (true) {
                var got = false
                val why = untilReopen(sink.reopen) {
                    read(LiveWire.feedPath(s)) { r ->
                        got = true
                        when (r) {
                            is LiveWire.Rec.Frame -> sink.onFrame(r.frame)
                            LiveWire.Rec.SinkStop -> sink.stop()
                            is LiveWire.Rec.Status -> feed.value = RearViewStatus(s, r.live, r.note, r.still)
                            is LiveWire.Rec.Line -> _line.value = r.text
                            else -> Unit
                        }
                    }
                }
                sink.stop()
                if (got) failures = 0
                feed.value = RearViewStatus(s, live = false, note = BridgeRetry.words(why, failures))
                delay(BridgeRetry.delayMs(failures))
                failures++
            }
        }
    }

    /** Car alerts and toasts for as long as the car session lives; also holds the camera link. */
    suspend fun session(on: (LiveWire.Rec) -> Unit) {
        var failures = 0
        while (true) {
            var got = false
            useLanguage()
            read(LiveWire.SESSION_PATH) { r ->
                when (r) {
                    LiveWire.Rec.Ping -> Unit
                    is LiveWire.Rec.Overlay -> _overlay.value = r
                    else -> withContext(Dispatchers.Main) { on(r) }
                }
                got = true
            }
            _overlay.value = null
            if (got) failures = 0
            delay(BridgeRetry.delayMs(failures))
            failures++
        }
    }

    /** Takes over the full app's language. An older full app doesn't say: the words stay as they are. */
    private suspend fun useLanguage() = withContext(Dispatchers.IO) {
        try {
            val lang = context.contentResolver.call("content://${LiveWire.AUTHORITY}".toUri(), LiveWire.LANGUAGE, null, null)?.getString(LiveWire.TEXT)
            if (lang != null) {
                Languages.use(context.assets, I18n.match(lang))
                _language.value = I18n.lang
            }
        } catch (e: Exception) {
            AppLog.w(TAG, "language: $e")
        }
    }

    /** Lock clip, by the full app. The text to show (its result or why not). */
    suspend fun mark(): String = withContext(Dispatchers.IO) {
        try {
            context.contentResolver.call("content://${LiveWire.AUTHORITY}".toUri(), LiveWire.MARK, null, null)?.getString(LiveWire.TEXT)
        } catch (e: Exception) {
            AppLog.w(TAG, "mark: $e")
            null
        } ?: UNREACHABLE
    }

    /**
     * Reads [path] until it ends. Returns why it ended, as words for the car screen. Blocking
     * reads can't be cancelled, so a cancelled reader closes the pipe; the full app's
     * [LiveWire.Rec.Ping] wakes the read within [LiveWire.PING_MS] to notice.
     *
     * The pipe is opened through an **unstable** provider client, held while the pipe is read.
     * `ContentResolver.openFileDescriptor` would hold a *stable* reference until the descriptor
     * is closed, and Android kills every process holding a stable reference when the
     * provider's process dies: a crash or kill of the full app took "A800S live" down with it,
     * so Android Auto restarted the car app (the drive of 20 Dec 2026: two full-app crashes,
     * each a car-app restart). With an unstable client the read just ends and is retried; the
     * full app still runs at this app's priority while the client is held.
     */
    @SuppressLint("Recycle") // closed by the stream's use {} below, or by the closer on cancel
    private suspend fun read(path: String, on: suspend (LiveWire.Rec) -> Unit): String = coroutineScope {
        val uri = "content://${LiveWire.AUTHORITY}/$path".toUri()
        val client = try {
            context.contentResolver.acquireUnstableContentProviderClient(LiveWire.AUTHORITY)
        } catch (e: SecurityException) {
            AppLog.w(TAG, "open $path: $e")
            return@coroutineScope MISMATCH
        } ?: return@coroutineScope UNREACHABLE
        val pfd = try {
            withContext(Dispatchers.IO) { client.openFile(uri, "r") }
        } catch (e: SecurityException) {
            AppLog.w(TAG, "open $path: $e")
            client.close()
            return@coroutineScope MISMATCH
        } catch (e: Exception) {
            // DeadObjectException (the full app died while opening), FileNotFoundException.
            AppLog.w(TAG, "open $path: $e")
            client.close()
            return@coroutineScope UNREACHABLE
        } ?: run {
            client.close()
            return@coroutineScope UNREACHABLE
        }
        val closer = launch {
            try { awaitCancellation() } finally { runCatching { pfd.close() } }
        }
        try {
            withContext(Dispatchers.IO) {
                DataInputStream(ParcelFileDescriptor.AutoCloseInputStream(pfd).buffered(256 shl 10)).use { inp ->
                    while (true) on(LiveWire.read(inp) ?: break)
                }
            }
            UNREACHABLE
        } catch (e: java.io.IOException) {
            AppLog.w(TAG, "read $path: $e")
            UNREACHABLE
        } finally {
            closer.cancel()
            client.close()
        }
    }

    companion object {
        /**
         * Runs [read] until it ends, or cancels it when [reopen] changes (the decoder wants the
         * stream again from its start, [LiveFrameSink.reopen]).
         */
        internal suspend fun untilReopen(reopen: StateFlow<Int>, read: suspend () -> String): String = coroutineScope {
            val before = reopen.value
            val reading = async { read() }
            val watch = launch {
                reopen.first { it != before }
                reading.cancel()
            }
            try {
                reading.await()
            } catch (e: CancellationException) {
                ensureActive() // the caller was cancelled, not just the read
                RearViewPolicy.RECONNECTING
            } finally {
                watch.cancel()
            }
        }

        private const val TAG = "DttLiveRemote"
        /** The full app isn't installed, was force-stopped, or is restarting. */
        val UNREACHABLE: String get() = tr("Open the A800S app on your phone")
        /** Installed from different builds (another signing key). */
        val MISMATCH: String get() = tr("Install both A800S apps from the same release")
    }
}
