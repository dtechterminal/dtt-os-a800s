package dtt.a800s.car

import android.content.ContentProvider
import android.content.ContentValues
import android.content.pm.PackageManager
import android.database.Cursor
import android.net.Uri
import android.os.Bundle
import android.os.ParcelFileDescriptor
import dtt.a800s.DttApp
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.Want
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.live.holdingWifiForLive
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull
import java.io.DataOutputStream
import java.io.IOException
import java.time.ZoneId

/**
 * The full app's end of [LiveWire]: "A800S live" (dtt.a800s.live) reads its live view and car
 * alerts from here, over the one camera link this app holds. The live view counts against the
 * camera's two live viewers like any other (the media card is the other). Only apps holding the
 * signature permission [LiveWire.PERMISSION], i.e. signed with this app's key, get in.
 */
class LiveBridgeProvider : ContentProvider() {
    private val container get() = (context!!.applicationContext as DttApp).container
    private val zone: ZoneId get() = ZoneId.systemDefault()
    private var open = 0
    private val latestFeed = LatestFeed()

    override fun onCreate(): Boolean = true

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        guard()
        if (mode != "r") throw SecurityException("read only")
        val path = uri.path.orEmpty().removePrefix("/")
        val side = LiveWire.sideOf(path)
        if (side == null && path != LiveWire.SESSION) throw java.io.FileNotFoundException(path)
        val (read, write) = ParcelFileDescriptor.createReliablePipe()
        val pipe = Pipe(DataOutputStream(ParcelFileDescriptor.AutoCloseOutputStream(write).buffered(256 shl 10)))
        hold(true)
        pipe.scope.launch {
            launch { while (true) { delay(LiveWire.PING_MS); pipe.send(LiveWire.Rec.Ping) } }
            if (side != null) feed(side, pipe, coroutineContext.job) else session(pipe, LiveWire.versionOf(uri.query))
        }.invokeOnCompletion {
            pipe.close()
            hold(false)
        }
        AppLog.i(TAG, "open $path by ${callingPackage}")
        return read
    }

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        guard()
        if (method == LiveWire.LANGUAGE) return Bundle().apply { putString(LiveWire.TEXT, I18n.lang) }
        if (method != LiveWire.MARK) return null
        val text = runBlocking { withTimeoutOrNull(MARK_TIMEOUT_MS) { CarActions(container.repository, container.connection).run(CarCommand.MARK) } }
        return Bundle().apply { putString(LiveWire.TEXT, text ?: tr("The camera didn't answer")) }
    }

    /**
     * One live view: the same feed (reconnect and heat rules) the car app ran in-process before.
     * It counts as open before the one it replaces has ended, so [openFeeds] never touches 0 on a
     * camera switch and nothing on the phone takes the free slot meanwhile.
     */
    private suspend fun feed(side: CameraSide, pipe: Pipe, job: Job): Unit = kotlinx.coroutines.coroutineScope {
        openFeeds.update { it + 1 }
        coroutineContext.job.invokeOnCompletion { openFeeds.update { it - 1 } }
        latestFeed.takeOver(job)
        val session = container.connection
        val feed = RearViewFeed(session, container.repository.holdingWifiForLive(container.liveWifi, "car live"), object : LiveFrameSink {
            override fun onFrame(frame: LiveFrame) = pipe.send(LiveWire.Rec.Frame(frame))
            override fun stop() = pipe.send(LiveWire.Rec.SinkStop)
        })
        feed.side.value = side
        launch { feed.status.collect { s -> pipe.send(LiveWire.Rec.Status(s.live, s.note, s.still)) } }
        launch {
            combine(session.connection, session.state, session.features, dtt.a800s.i18n.AppLanguage.shown) { c, s, f, _ -> CarModel.rearLine(CarInputs(c, s, f, null, zone)) }
                .distinctUntilChanged()
                .collect { pipe.send(LiveWire.Rec.Line(it)) }
        }
        feed.run(flowOf(true))
    }

    /**
     * The car session: alerts and toasts, as the in-process car app posted them before, and for
     * readers of [LiveWire.VERSION] 2 the overlay's camera state ([CarOverlay]).
     */
    private suspend fun session(pipe: Pipe, version: Int): Unit = kotlinx.coroutines.coroutineScope {
        val session = container.connection
        if (container.connectionManager.pairedNow() != null) CameraConnectionService.start(context!!, "android_auto_session")
        if (version >= 2) {
            launch {
                combine(session.connection, session.state) { c, s -> CarOverlay.of(c, s) }
                    .distinctUntilChanged()
                    .collect { pipe.send(it) }
            }
        }
        val disconnect = DisconnectAlerter(this, DISCONNECT_GRACE_MS, { pipe.send(LiveWire.Rec.Alert(it)) }, { pipe.send(LiveWire.Rec.Cancel(it)) })
        launch { session.connection.collect(disconnect::onConnection) }
        launch {
            var prev = session.state.value?.sd
            session.state.collect { s ->
                val now = s?.sd
                CarAlertPolicy.forStorageState(prev, now)?.let { pipe.send(LiveWire.Rec.Alert(it)) }
                if (now != null) prev = now
            }
        }
        session.events.collect { e: CameraEvent ->
            CarAlertPolicy.forEvent(e, zone)?.let { pipe.send(LiveWire.Rec.Alert(it)) }
            CarAlertPolicy.toastFor(e)?.let { pipe.send(LiveWire.Rec.Toast(it)) }
        }
    }

    /** While any pipe is open the camera link is wanted, as while the car app's session lived. */
    @Synchronized
    private fun hold(on: Boolean) {
        open += if (on) 1 else -1
        if (on && open == 1) container.connection.want(Want.CAR)
        if (!on && open == 0) container.connection.release(Want.CAR)
    }

    private fun guard() {
        val ctx = context ?: throw SecurityException("not ready")
        if (ctx.checkCallingPermission(LiveWire.PERMISSION) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("needs ${LiveWire.PERMISSION}")
        }
    }

    /**
     * One reader. Records are written from one thread at a time; a failed write (the live app
     * closed its end or died) ends everything sent on this pipe.
     */
    @OptIn(ExperimentalCoroutinesApi::class)
    private class Pipe(private val out: DataOutputStream) {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO.limitedParallelism(1))
        @Volatile private var dead = false

        fun send(r: LiveWire.Rec) {
            if (dead) return
            try {
                synchronized(this) { LiveWire.write(out, r) }
            } catch (_: IOException) {
                dead = true
                scope.cancel()
            }
        }

        fun close() {
            dead = true
            runCatching { out.close() }
        }
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    companion object {
        /**
         * Live views open in "A800S live". The media card isn't on screen meanwhile, so it shows
         * stills instead of a second live stream ([dtt.a800s.media.RearMediaService]): the
         * camera allows two live viewers, and the phone app may want the other one.
         */
        val openFeeds = kotlinx.coroutines.flow.MutableStateFlow(0)

        private const val TAG = "DttLiveBridge"
        private const val MARK_TIMEOUT_MS = 15_000L
        /** Past the connection manager's first backoff steps (1 + 2 + 4 + 8 s). */
        private const val DISCONNECT_GRACE_MS = 20_000L
    }
}
