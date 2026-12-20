package dtt.a800s.speedcam

import android.content.res.AssetManager
import android.util.Log
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SpeedcamStatus
import dtt.a800s.camera.SpeedcamVoiceStatus
import dtt.a800s.camera.logic.VoicePacks
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.onStart
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The speed-camera alert voice the app carries; tests pass bytes. */
fun interface SpeedcamVoiceSource {
    suspend fun pack(): ByteArray?
}

/** `assets/speedcam/speedcam-en.dttvoice`, if the build carries it (outside `assets/voice/`, which holds the camera's language voices). */
class AssetSpeedcamVoice(private val assets: AssetManager) : SpeedcamVoiceSource {
    override suspend fun pack(): ByteArray? = withContext(Dispatchers.IO) {
        runCatching { assets.open(PATH).use { it.readBytes() } }.getOrNull()
    }

    companion object {
        const val PATH = "speedcam/speedcam-en.dttvoice"
    }
}

/** What the camera holds, for the settings section. */
data class CameraSpeedcams(
    val connected: Boolean = false,
    /** The camera has the `speedcams` feature. */
    val supported: Boolean = false,
    /** The camera's list was read on this connection ([status] null then means it has none). */
    val read: Boolean = false,
    val status: SpeedcamStatus? = null,
    val voice: SpeedcamVoiceStatus? = null,
    val sending: Boolean = false,
    val error: String? = null,
    /** When this phone sent the camera the version it holds, if it did. */
    val sentAtMs: Long? = null,
)

/**
 * Keeps the camera's speed-camera list equal to the phone's: on every connect, and whenever a
 * new list arrives while connected, it reads `GET /speedcams` and sends the phone's document only
 * when the versions differ; then the alert voice when the camera has none or another one, also
 * before the phone has a list. On connect it also asks [LocalSpeedcams.refreshIfDue] for a list
 * the phone lacks or holds too long. A passing problem (busy, pairing, link hiccup) is tried
 * again after 30 s, 2 min and 10 min.
 */
class SpeedcamPush(
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val local: LocalSpeedcams,
    private val voice: SpeedcamVoiceSource,
    private val store: SpeedcamStore?,
    private val scope: CoroutineScope,
    private val clock: () -> Long = System::currentTimeMillis,
    private val retryDelaysMs: List<Long> = listOf(30_000, 120_000, 600_000),
) {
    private val mutex = Mutex()
    private val nudge = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
    private val _camera = MutableStateFlow(CameraSpeedcams())
    val camera: StateFlow<CameraSpeedcams> = _camera.asStateFlow()

    enum class Result { NO_LOCAL_LIST, UP_TO_DATE, SENT }

    fun start() {
        // A46: the first netbus fetch used to wait for WorkManager's first daily run (about 18 h
        // after install). Each connect to a camera that takes a list fetches at once when the
        // phone has none or it is older than a scheduled check would allow (NetbusPolicy).
        scope.launch {
            combine(
                session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged(),
                session.features.map { Feature.SPEEDCAMS in it }.distinctUntilChanged(),
            ) { connected, supported -> connected && supported }.distinctUntilChanged().collect { if (it) local.refreshIfDue() }
        }
        scope.launch {
            combine(
                session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged(),
                session.features.map { Feature.SPEEDCAMS in it }.distinctUntilChanged(),
                local.current.map { it?.version }.distinctUntilChanged(),
                nudge.onStart { emit(Unit) },
            ) { connected, supported, _, _ -> connected to supported }.collectLatest { (connected, supported) ->
                _camera.update { if (connected) it.copy(connected = true, supported = supported) else CameraSpeedcams() }
                if (connected && supported) syncWithRetries()
            }
        }
    }

    /** Read the camera again (after "Check now"). */
    fun poke() {
        nudge.tryEmit(Unit)
    }

    private suspend fun syncWithRetries() {
        for (attempt in 0..retryDelaysMs.size) {
            try {
                sync()
                return
            } catch (e: CancellationException) {
                throw e
            } catch (e: CameraApiException) {
                if (!transient(e) || attempt == retryDelaysMs.size) return
                delay(retryDelaysMs[attempt])
            }
        }
    }

    /** One pass. Throws the camera's error (also shown in [camera]). */
    suspend fun sync(): Result = mutex.withLock {
        _camera.update { it.copy(sending = false, error = null) }
        try {
            val onCamera = repo.speedcams()
            _camera.update { it.copy(read = true, status = onCamera, sentAtMs = sentAt(onCamera)) }
            val mine = local.current.value
            val doc = if (mine == null || onCamera?.version == mine.version) null else local.document()
            val result = when {
                mine == null -> Result.NO_LOCAL_LIST
                onCamera?.version == mine.version -> Result.UP_TO_DATE
                doc == null -> Result.NO_LOCAL_LIST
                else -> {
                    _camera.update { it.copy(sending = true) }
                    val now = repo.putSpeedcams(doc)
                    store?.writeSent(SentRecord(now.version, clock()))
                    _camera.update { it.copy(status = now, sentAtMs = sentAt(now)) }
                    Log.i(TAG, "sent ${now.count} speed cameras (${now.version})")
                    Result.SENT
                }
            }
            // A46: the voice does not wait for the list. A camera without a pack, or with another
            // (older) one, gets the app's, so it speaks as soon as a list arrives.
            syncVoice()
            result
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            Log.w(TAG, "speed cameras not sent: ${e.message}")
            _camera.update { it.copy(error = message(e)) }
            throw e
        } finally {
            _camera.update { it.copy(sending = false) }
        }
    }

    /** The alert voice after the list: sent when the camera has none or a different pack. */
    private suspend fun syncVoice() {
        val pack = voice.pack() ?: return
        val id = VoicePacks.sha256(pack)
        var v = repo.speedcamVoice()
        if (v.active?.id != id) v = repo.installSpeedcamVoice(pack)
        _camera.update { it.copy(voice = v) }
    }

    private fun sentAt(s: SpeedcamStatus?): Long? {
        val r = store?.readSent() ?: return null
        return r.atMs.takeIf { s != null && r.version == s.version }
    }

    companion object {
        private const val TAG = "SpeedcamPush"

        /** Errors worth another try on the same connection. */
        fun transient(e: CameraApiException): Boolean = when (e.code) {
            ErrorCodes.BUSY, ErrorCodes.RATE_LIMITED, ErrorCodes.PAIRING_MODE, ErrorCodes.CAMERA_UNAVAILABLE, ErrorCodes.NOT_CONNECTED, ErrorCodes.HEAT -> true
            ErrorCodes.NOT_SUPPORTED, ErrorCodes.TOO_LARGE, ErrorCodes.BAD_SPEEDCAMS, ErrorCodes.BAD_VOICE_PACK, ErrorCodes.INVALID_VALUE -> false
            else -> e.httpStatus >= 500 || e.httpStatus == 0
        }

        fun message(e: CameraApiException): String = when (e.code) {
            ErrorCodes.BAD_SPEEDCAMS -> "The camera refused the list (${e.details["reason"] ?: "invalid"})"
            ErrorCodes.TOO_LARGE -> "The list is too large for the camera"
            ErrorCodes.BAD_VOICE_PACK -> "The camera refused the alert voice (${e.details["reason"] ?: "invalid"})"
            ErrorCodes.NOT_CONNECTED -> "Lost the camera while sending"
            ErrorCodes.BUSY, ErrorCodes.PAIRING_MODE -> "The camera is busy; trying again shortly"
            else -> "Couldn't send to the camera (${e.code})"
        }
    }
}
