package dtt.a800s.camera.fake

import dtt.a800s.camera.ActionResult
import dtt.a800s.camera.Activity
import dtt.a800s.camera.ApiError
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.Battery
import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ClientCredentials
import dtt.a800s.camera.ClientInfo
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ClipVerification
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.DeleteResult
import dtt.a800s.camera.DeviceInfo
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Feed
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FilePage
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.FilesSummary
import dtt.a800s.camera.FragmentCheck
import dtt.a800s.camera.Gps
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.Hello
import dtt.a800s.camera.HomeWifi
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.IncidentPack
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.MomentAck
import dtt.a800s.camera.NotEventResult
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingPassword
import dtt.a800s.camera.PairingSession
import dtt.a800s.camera.PairingWindow
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.Power
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.ScreenLanguage
import dtt.a800s.camera.SdCard
import dtt.a800s.camera.SdState
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamStatus
import dtt.a800s.camera.SpeedcamVoiceStatus
import dtt.a800s.camera.StartPicture
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.Thermal
import dtt.a800s.camera.TimeResult
import dtt.a800s.camera.TimeSource
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.UpdateBrief
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.camera.VoicePackInfo
import dtt.a800s.camera.VoiceStatus
import dtt.a800s.camera.WifiMode
import dtt.a800s.camera.WifiStatus
import dtt.a800s.camera.logic.CardSpace
import dtt.a800s.camera.logic.ClipNames
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.IncidentZip
import dtt.a800s.camera.logic.LanguagePack
import dtt.a800s.camera.logic.LanguagePackRef
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.camera.logic.Trips
import dtt.a800s.camera.logic.VoicePacks
import dtt.a800s.camera.logic.fmt
import dtt.a800s.camera.perf.ClipRange
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfPreset
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.PerfResultsPage
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.TestSetup
import java.security.MessageDigest
import java.time.Duration
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import kotlin.math.max
import kotlin.random.Random
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/**
 * A simulated A800S running DTT Dashcam, so every screen works in the emulator and view models can be
 * tested on the JVM. It follows API v1 behaviour where it matters to the app: the pairing window
 * with its QR code and code, a new code and QR secret after a wrong one, 5 attempts, the button
 * approval ([pressApprove], [pressDeny]), `pairing_mode`, the client list, still ETags and
 * refresh hints, live stop rules, protected clips, Not an event, and settings validation.
 *
 * It is not a protocol implementation: no HTTP, no HMAC, no SPAKE2, no fMP4. Live video is a
 * sequence of JPEG frames with `format = "jpeg"`, and Incident packs are marked `"simulated": true`
 * (same ZIP layout as real ones, [IncidentZip]).
 *
 * @param scope runs delayed camera-side work (mark windows, update install). Tests pass their own.
 * @param clock wall clock for the camera's notion of now; delays use coroutine time.
 */
class FakeCameraRepository(
    private val frames: FrameSource,
    private val scope: CoroutineScope,
    private val clock: () -> Instant = Instant::now,
    private val zone: ZoneId = ZoneId.systemDefault(),
    private val config: Config = Config(),
) : CameraRepository {

    data class Config(
        /** Added to every call, so loading states are visible in the emulator. Tests use 0. */
        val latencyMs: Long = 120,
        /** Move the car, drift temperatures and fill the card while the events stream is collected. */
        val simulateDriving: Boolean = true,
        /** How long Mark this moment takes to report its clips (the real post window is 10–60 s). */
        val markWindowMs: Long = 3_000,
        val seed: Int = 7,
        /** The live frame interval. */
        val liveFrameMs: Long = 125,
        /** API §7: the server ends a stream after 10 minutes (`session_limit`). */
        val liveSessionLimitMs: Long = 10 * 60_000,
        /** Start with the pairing window open (a camera nobody has paired yet). */
        val startInPairingMode: Boolean = true,
        /** Bytes actually written by a simulated download (the listed sizes are realistic, the data is not). */
        val downloadBytesCap: Long = 2L * 1024 * 1024,
        /**
         * A real (small, synthetic) fragmented MP4 sent for every video file instead of filler bytes,
         * so the Viewer can play the simulated camera's clips; null: filler bytes up to [downloadBytesCap].
         */
        val sampleClip: (() -> ByteArray?)? = null,
        /** Other clients the camera already knows (name to kind), for the *Paired phones* screen. */
        val otherClients: List<Pair<String, String>> = emptyList(),
        /** The speed-camera list the camera starts with (null: none); by default an older one, so the app sends its own. */
        val speedcams: SpeedcamStatus? = FakeSpeedcams.OLDER,
        /** Update upload (API §11): bytes per simulated chunk and the pause after each. */
        val updateChunkBytes: Long = 512L * 1024,
        val updateChunkDelayMs: Long = 150,
        /** Update install: how long `installing` and `restarting` last. */
        val updateInstallMs: Long = 1_500,
        val updateRestartMs: Long = 2_000,
    )

    val data = FakeData(clock(), zone)
    private val random = Random(config.seed)
    private val lock = Any()

    // ---- identity ----
    /** A new one after a factory reset, as the real camera's. */
    @Volatile var cameraId = "7f2c1c0e5b7d2468"
        private set
    val ssid = "DTT-A800S-7F2C"
    val bssid = "02:3c:7a:91:7f:2c"
    /** The hotspot passphrase (rotated by *Forget all* and a factory reset). */
    @Volatile var passphrase = "k7m2p-xq4rt-9hnwe-c3vja"
        private set
    private var epoch = hex(8)
    private val deviceKey = ByteArray(32) { (it * 7 + 3).toByte() }
    private val deviceKeyId = sha256(deviceKey).copyOf(8).toHex()

    // ---- what the camera display shows during pairing ----

    /**
     * The simulated camera display: the QR code and code while the window is open, then the
     * approval question ([approval]) after a phone finished SPAKE2. Shown by the app's fake-mode
     * hints, which also offer the camera's *Approve* and *Deny* buttons.
     */
    data class Display(
        val pairingOpen: Boolean,
        val code: String?,
        val expiresAt: Instant?,
        val attemptsLeft: Int,
        /** The QR payload (`DTT1:…`) while the window accepts new phones. */
        val qr: String? = null,
        val approval: Approval? = null,
    )

    /** The button question (API §3.2): [state] is `pending`, `approved`, `denied` or `timeout`. */
    data class Approval(val state: String, val clientName: String, val checkCode: String, val deadline: Instant)

    private val _display = MutableStateFlow(Display(false, null, null, 0))
    val display: StateFlow<Display> = _display.asStateFlow()

    /** [ok]: the phone used the current code or QR secret (the real camera finds out at finish). */
    private data class PendingSession(val sid: String, val ok: Boolean, val clientName: String)

    private data class ClientMeta(val name: String, val kind: String, val createdAt: Instant, val lastSeenAt: Instant)

    private var session: PendingSession? = null
    private var secret = ByteArray(16)
    private val pendingKeys = mutableMapOf<String, ByteArray>()
    private var pendingName: String = "phone"
    private val clients = mutableMapOf<String, ByteArray>()
    private val clientMeta = mutableMapOf<String, ClientMeta>()
    private var lastStartAt: Instant? = null

    // ---- link ----
    private var binding: LinkBinding? = null

    // ---- camera state ----
    private val _state = MutableStateFlow(initialState())
    val state: StateFlow<CameraState> = _state.asStateFlow()
    private val updates = MutableSharedFlow<CameraUpdate>(extraBufferCapacity = 64)
    /** Key ids revoked while their events socket may be open (the camera closes it with 4002). */
    private val revoked = MutableSharedFlow<String>(extraBufferCapacity = 8)
    private var historyId = 200L
    private val history = mutableListOf<CameraEvent>()

    private val clips: MutableList<Clip> = data.initialClips()

    /** API §17: the simulated Performance service (perfd's stand-in). */
    val perf = FakePerformance(scope, clock, zone, clipsAt = ::clipsAt)
    private val settingsValues = data.initialValues.toMutableMap()
    private var momentId = 6L
    private var updateStatus = UpdateStatus(UpdateState.IDLE, "0.2.4", 2)
    /** API §11 resume: bytes the camera holds per package (`GET /update/package/{sha256}`). */
    private val updateReceived = HashMap<String, Long>()
    private var stagedCounter = 0
    /** The next install's outcome: null installs, `rolled_back` falls back after the restart, any other code fails. */
    @Volatile var nextInstallOutcome: String? = null
    private var liveViewers = 0
    private var stillCounter = 0L

    init {
        // The `performance` section follows the service; each saved result is a stored event.
        scope.launch { perf.state.collect { p -> setSection { it.copy(performance = p) } } }
        scope.launch {
            perf.saved.collect { r ->
                emitEvent(CameraEvent.PerformanceResult(clock(), ++historyId, r.id, r.kind, r.timeS, r.quality))
            }
        }
        for ((name, kind) in config.otherClients) {
            val kid = hex(8)
            clients[kid] = random.nextBytes(32)
            clientMeta[kid] = ClientMeta(name, kind, clock() - Duration.ofDays(20), clock() - Duration.ofDays(1))
        }
        if (config.startInPairingMode) openPairingWindow()
        for (c in clips.filter { it.category == ClipCategory.EVENT || it.type == "PA" }.sortedBy { it.localTime }) {
            val t = c.localTime.atZone(zone).toInstant()
            history += CameraEvent.GSensor(t, ++historyId, c.gPeak ?: 0.6, c.type == "PA", listOf(c.id))
        }
    }

    // ================= controls for the emulator and tests =================

    /** The user pressed *Pair phone* on the camera (API §3.2 step 1): a new QR secret and code. */
    fun openPairingWindow() = synchronized(lock) {
        _display.value = freshWindow(5)
        session = null
        pendingKeys.clear()
        setWifiMode(WifiMode.PAIRING)
    }

    /** The camera's *Approve* button. False when no phone is waiting. */
    fun pressApprove(): Boolean = synchronized(lock) {
        val a = currentApproval() ?: return false
        if (a.state != "pending") return false
        _display.value = _display.value.copy(approval = a.copy(state = "approved", deadline = clock() + Duration.ofSeconds(30)))
        true
    }

    /** The camera's *Deny* button. False when no phone is waiting. */
    fun pressDeny(): Boolean = synchronized(lock) {
        val a = currentApproval() ?: return false
        if (a.state != "pending" && a.state != "approved") return false
        _display.value = _display.value.copy(approval = a.copy(state = "denied"))
        true
    }

    /** The approval, after its deadline: `timeout`. */
    private fun currentApproval(): Approval? {
        val a = _display.value.approval ?: return null
        if ((a.state == "pending" || a.state == "approved") && clock() > a.deadline) {
            val t = a.copy(state = "timeout")
            _display.value = _display.value.copy(approval = t)
            return t
        }
        return a
    }

    private fun freshWindow(attemptsLeft: Int): Display {
        secret = random.nextBytes(16)
        val qr = dtt.a800s.camera.logic.PairingQr(cameraId, secret, bssid, HotspotSecurity.WPA2_PSK, ssid, passphrase).encode()
        return Display(true, newCode(), clock() + Duration.ofSeconds(120), attemptsLeft, qr = qr)
    }

    /** An impact while driving or parked (API §5.3 `gsensor`). Adds a protected event clip. */
    fun simulateImpact(gPeak: Double = 0.9, parking: Boolean = false): Clip {
        val now = LocalDateTime.ofInstant(clock(), zone).withNano(0)
        val clip = synchronized(lock) {
            val c = data.clip(if (parking) "PA" else "EV", now, nextIndex(), 60.0,
                if (parking) Scene.NIGHT_FRONT to Scene.NIGHT_REAR else Scene.DUSK_FRONT to Scene.DUSK_REAR,
                reason = if (parking) "parking" else "gsensor", gPeak = gPeak)
            clips.add(0, c)
            c
        }
        emitEvent(CameraEvent.GSensor(clock(), ++historyId, gPeak, parking, listOf(clip.id)))
        return clip
    }

    /** Heat steps 0–3 (API §5.2 `thermal`). Step 2+ ends live video. */
    fun setHeatStep(step: Int) {
        val prev = _state.value.thermal?.step ?: 0
        val actions = buildSet {
            if (step >= 1) add("screen_dim")
            if (step >= 2) { add("live_off"); add("downloads_paused") }
            if (step >= 3) { add("fps_reduced"); add("shutdown_pending") } // never rear_off (D18)
        }
        val names = listOf("normal", "warm", "hot", "critical")
        setSection { it.copy(thermal = it.thermal!!.copy(step = step, stepName = names[step.coerceIn(0, 3)], actions = actions, socC = 52.0 + step * 12)) }
        if (step != prev) emitEvent(CameraEvent.Heat(clock(), ++historyId, step, prev, actions))
    }

    /** An event clip being written (`recording.event_active`): the camera refuses to install (API §11 `busy`). */
    fun setEventActive(on: Boolean) = setSection { st -> st.copy(recording = st.recording?.copy(eventActive = on)) }

    /** The bytes of [sha256] the camera holds (the resume point of an interrupted upload). */
    fun updateReceivedBytes(sha256: String): Long = synchronized(lock) { updateReceived[sha256.lowercase()] ?: 0 }

    /** Whether slot packages can be installed (API §11 `armed`; false: needs the one-time SD setup). */
    @Volatile var armed: Boolean = true
    /** False: `GET /update` has no `armed` (a camera older than the field). */
    @Volatile var reportsArmed: Boolean = true

    /** Sets the installed version and counter (tests; a camera updated another way). */
    fun setInstalled(version: String, counter: Int) {
        setUpdate(UpdateStatus(UpdateState.IDLE, version, counter))
        setSection { it.copy(device = it.device?.copy(osVersion = version)) }
    }

    fun setRearCamera(state: FeedState) = setSection { it.copy(cameras = it.cameras + (CameraSide.REAR to it.cameras.getValue(CameraSide.REAR).copy(state = state))) }

    /** Phase 1 cameras (stock `cardv`) have no stills, marks or hashing (API §1, feature flags). */
    // Navigation is not simulated: the app shows no tile for it here.
    var features: Set<Feature> = Feature.entries.toSet() - Feature.NAV

    // ================= CameraRepository =================

    override fun bind(link: LinkBinding?) {
        binding = link
    }

    override suspend fun hello(): Hello {
        call(needsAuth = false)
        val d = _display.value
        val now = clock()
        if (d.pairingOpen && d.expiresAt != null && now > d.expiresAt) closePairingWindow()
        val dd = _display.value
        val approval = synchronized(lock) { currentApproval() }
        return Hello(
            api = 1, apiRevision = "1.1", product = "dtt-os-a800s", model = "A800S",
            cameraId = cameraId, ssid = ssid, epoch = epoch, time = now,
            timeValid = _state.value.device?.timeValid ?: false,
            paired = clients.isNotEmpty(),
            pairing = if (dd.pairingOpen) {
                PairingWindow(
                    PairingWindowState.OPEN, max(0, Duration.between(now, dd.expiresAt).seconds.toInt()), dd.attemptsLeft,
                    approval = approval?.state,
                )
            } else {
                PairingWindow(PairingWindowState.CLOSED)
            },
            features = features,
        )
    }

    override suspend fun pairStart(clientName: String, password: PairingPassword): PairingSession {
        call(needsAuth = false)
        val d = _display.value
        val now = clock()
        if (!d.pairingOpen) throw CameraApiException(ErrorCodes.PAIRING_CLOSED, "No pairing window is open.", 409)
        if (d.approval != null) throw CameraApiException(ErrorCodes.APPROVAL_PENDING, "Another phone is waiting for the camera's button.", 409)
        if (d.expiresAt != null && now > d.expiresAt) {
            closePairingWindow()
            throw CameraApiException(ErrorCodes.PAIRING_CLOSED, "The code expired.", 409)
        }
        val last = lastStartAt
        if (last != null && Duration.between(last, now).toMillis() < 1000) {
            throw CameraApiException(ErrorCodes.RATE_LIMITED, "At most one start per second.", 429, retryAfterS = 1)
        }
        require(clientName.toByteArray().size in 1..64) { "client_name must be 1–64 bytes" }
        val ok = when (password) {
            is PairingPassword.Code -> password.code == d.code
            is PairingPassword.Qr -> {
                val qr = try {
                    dtt.a800s.camera.logic.PairingQr.parse(password.payload)
                } catch (e: dtt.a800s.camera.logic.PairingQrException) {
                    throw CameraApiException(ErrorCodes.INVALID_VALUE, e.message ?: "Not a pairing code.")
                }
                if (qr.cameraId != cameraId) throw CameraApiException("protocol", "This camera is not the one in the QR code.")
                qr.secret.contentEquals(secret)
            }
        }
        lastStartAt = now
        val s = PendingSession(hex(16), ok, clientName)
        session = s
        return PairingSession(s.sid, 30)
    }

    override suspend fun pairFinish(session: PairingSession): PairingBundle {
        call(needsAuth = false)
        val s = this.session
        if (s == null || s.sid != session.sessionId) throw CameraApiException(ErrorCodes.SESSION_REPLACED, "Session replaced or expired.", 409)
        this.session = null
        val d = _display.value
        if (!s.ok) {
            val left = d.attemptsLeft - 1
            if (left <= 0) {
                closePairingWindow()
                throw CameraApiException(ErrorCodes.TOO_MANY_ATTEMPTS, "Too many wrong codes. Start pairing again on the camera.", 429)
            }
            // A wrong code counts as one attempt; the camera shows a new QR code and code with a new 2:00.
            _display.value = freshWindow(left)
            throw CameraApiException(ErrorCodes.BAD_SIGNATURE, "Wrong code.", 401, details = mapOf("attempts_left" to left.toString()))
        }
        val kid = hex(8)
        val key = Random(s.sid.hashCode()).nextBytes(32)
        val check = "%04d".fmt(Random(kid.hashCode()).nextInt(0, 10_000))
        pendingKeys[kid] = key
        pendingName = s.clientName
        // The camera now asks its user to approve this phone (API §3.2 step 6).
        _display.value = d.copy(qr = null, code = null, approval = Approval("pending", s.clientName, check, clock() + Duration.ofSeconds(60)))
        return PairingBundle(
            credentials = ClientCredentials(kid, key),
            cameraId = cameraId, cameraName = ssid, ssid = ssid, passphrase = passphrase,
            security = HotspotSecurity.WPA2_PSK, bssid = bssid, address = "192.168.1.1", port = 8080,
            deviceKey = deviceKey, deviceKeyId = deviceKeyId, checkCode = check,
        )
    }

    override suspend fun pairConfirm(bundle: PairingBundle): Confirmation {
        call(needsAuth = false)
        val kid = bundle.credentials.kid
        val key = pendingKeys[kid] ?: throw CameraApiException("unknown_key", "Key not pending.", 401)
        if (!key.contentEquals(bundle.credentials.apiKey)) throw CameraApiException(ErrorCodes.BAD_SIGNATURE, "Signature mismatch.", 401)
        val a = synchronized(lock) { currentApproval() } ?: throw CameraApiException("unknown_key", "Key not pending.", 401)
        return when (a.state) {
            "pending" -> Confirmation.Pending(max(0, Duration.between(clock(), a.deadline).seconds.toInt()))
            "approved" -> {
                pendingKeys.remove(kid)
                val now = clock()
                clients[kid] = key
                clientMeta[kid] = ClientMeta(pendingName, "phone", now, now)
                emitEvent(CameraEvent.Client(now, ++historyId, "paired", kid, pendingName, "phone"))
                closePairingWindow()
                Confirmation.Approved
            }
            "denied" -> {
                closePairingWindow()
                throw CameraApiException(ErrorCodes.PAIRING_DENIED, "Denied on the camera.", 403)
            }
            else -> {
                closePairingWindow()
                throw CameraApiException(ErrorCodes.APPROVAL_TIMEOUT, "Nobody pressed the camera's button in time.", 409)
            }
        }
    }

    override suspend fun unpair() {
        if (config.latencyMs > 0) delay(config.latencyMs)
        val b = binding ?: throw CameraApiException(ErrorCodes.NOT_CONNECTED, "No link to the camera.", 0)
        if (_display.value.pairingOpen) throw CameraApiException(ErrorCodes.PAIRING_MODE, "The camera is pairing a phone.", 503, retryAfterS = 10)
        val c = b.credentials ?: throw CameraApiException(ErrorCodes.AUTH_REQUIRED, "Not paired.", 401)
        val known = synchronized(lock) { clients[c.kid] } ?: return // the camera no longer knows it: already unpaired
        if (!known.contentEquals(c.apiKey)) throw CameraApiException(ErrorCodes.BAD_SIGNATURE, "Signature mismatch.", 401)
        synchronized(lock) { clients.remove(c.kid); clientMeta.remove(c.kid) }
        emitEvent(CameraEvent.Client(clock(), ++historyId, "revoked", c.kid, "phone", "phone"))
        revoked.tryEmit(c.kid)
    }

    // ---- Voice (API §10.6) ----

    /** The firmware's English voice; the simulated camera has no clips, as real cameras today. */
    private val builtinVoice = VoicePackInfo(id = null, language = "en", label = "English", builtin = true)
    private var activeVoice: VoicePackInfo? = null

    /** How many packs were installed: tests check the app does not re-send one already active. */
    @Volatile var voiceInstalls = 0
        private set

    private fun voiceStatus() = VoiceStatus(synchronized(lock) { activeVoice } ?: builtinVoice, builtinVoice)

    override suspend fun voice(): VoiceStatus {
        call(needsAuth = true)
        requireFeature(Feature.VOICE)
        return voiceStatus()
    }

    override suspend fun installVoice(pack: ByteArray): VoiceStatus {
        call(needsAuth = true)
        requireFeature(Feature.VOICE)
        if (pack.size > (1536 shl 10)) throw CameraApiException(ErrorCodes.TOO_LARGE, "Larger than 1.5 MiB.", 413)
        val ref = VoicePacks.read(pack)
            ?: throw CameraApiException(ErrorCodes.BAD_VOICE_PACK, "Not a voice pack.", 400, details = mapOf("reason" to "not a DTTVOX01 voice pack"))
        synchronized(lock) {
            if (activeVoice?.id != ref.id) voiceInstalls++
            activeVoice = VoicePackInfo(ref.id, ref.language, ref.label, source = "app", builtin = false, clips = 43)
        }
        return voiceStatus()
    }

    override suspend fun resetVoice(): VoiceStatus {
        call(needsAuth = true)
        requireFeature(Feature.VOICE)
        synchronized(lock) { activeVoice = null }
        return voiceStatus()
    }

    // ---- Start picture (feature start_picture) ----

    private var startPictureId: String? = null

    override suspend fun startPicture(): StartPicture {
        call(needsAuth = true)
        requireFeature(Feature.START_PICTURE)
        return StartPicture(synchronized(lock) { startPictureId })
    }

    override suspend fun setStartPicture(file: ByteArray): StartPicture {
        call(needsAuth = true)
        requireFeature(Feature.START_PICTURE)
        val id = StartPictureFile.id(file) ?: throw CameraApiException("bad_picture", "start picture refused: checksum", 400)
        synchronized(lock) { startPictureId = id }
        return StartPicture(id)
    }

    override suspend fun resetStartPicture(): StartPicture {
        call(needsAuth = true)
        requireFeature(Feature.START_PICTURE)
        synchronized(lock) { startPictureId = null }
        return StartPicture(null)
    }

    // ---- The camera screen's language (feature screen_language) ----

    private var screenPack: LanguagePackRef? = null

    /** What the simulated firmware's packs must be made for; null: any. */
    @Volatile var screenStyles: String? = null

    /** How many of its texts any pack lacks. */
    @Volatile var screenMissing = 0

    /** How many packs were sent. */
    @Volatile var screenPacksSent = 0
        private set

    override suspend fun screenLanguage(): ScreenLanguage {
        call(needsAuth = true)
        requireFeature(Feature.SCREEN_LANGUAGE)
        val p = synchronized(lock) { screenPack }
        return ScreenLanguage(screenStyles, p?.language, p?.id, if (p == null) 0 else screenMissing)
    }

    override suspend fun setScreenLanguage(pack: ByteArray): ScreenLanguage {
        call(needsAuth = true)
        requireFeature(Feature.SCREEN_LANGUAGE)
        val ref = LanguagePack.read(pack)
            ?: throw CameraApiException(ErrorCodes.BAD_LANGUAGE_PACK, "language pack refused: checksum", 400, details = mapOf("reason" to "checksum"))
        if (screenStyles != null && screenStyles != ref.styles) {
            throw CameraApiException(ErrorCodes.LANGUAGE_PACK_VERSION, "the pack is for another version of the camera's software", 409)
        }
        synchronized(lock) { screenPack = ref; screenPacksSent++ }
        return screenLanguage()
    }

    // ---- Speed cameras (feature speedcams) ----

    private var speedcamList: SpeedcamStatus? = config.speedcams

    /** How many lists the app sent: tests check it sends one only when the versions differ. */
    @Volatile var speedcamPushes = 0
        private set

    override suspend fun speedcams(): SpeedcamStatus? {
        call(needsAuth = true)
        requireFeature(Feature.SPEEDCAMS)
        return synchronized(lock) { speedcamList }
    }

    override suspend fun putSpeedcams(gzippedDoc: ByteArray): SpeedcamStatus {
        call(needsAuth = true)
        requireFeature(Feature.SPEEDCAMS)
        if (gzippedDoc.size > SpeedcamLimits.MAX_GZIP_BYTES) throw CameraApiException(ErrorCodes.TOO_LARGE, "Larger than 2 MB.", 413)
        val status = FakeSpeedcams.read(gzippedDoc).getOrElse {
            throw CameraApiException(ErrorCodes.BAD_SPEEDCAMS, "Not a dtt-speedcams v1 document: ${it.message}", 400, details = mapOf("reason" to (it.message ?: "invalid")))
        }
        synchronized(lock) {
            if (speedcamList?.version != status.version) speedcamPushes++
            speedcamList = status
        }
        return status
    }

    private var speedcamVoicePack: VoicePackInfo? = null

    /** How many alert voice packs were installed: tests check a pack already active is not sent again. */
    @Volatile var speedcamVoiceInstalls = 0
        private set

    private fun speedcamVoiceStatus() = SpeedcamVoiceStatus(synchronized(lock) { speedcamVoicePack })

    override suspend fun speedcamVoice(): SpeedcamVoiceStatus {
        call(needsAuth = true)
        requireFeature(Feature.SPEEDCAMS)
        return speedcamVoiceStatus()
    }

    override suspend fun installSpeedcamVoice(pack: ByteArray): SpeedcamVoiceStatus {
        call(needsAuth = true)
        requireFeature(Feature.SPEEDCAMS)
        if (pack.size > (1536 shl 10)) throw CameraApiException(ErrorCodes.TOO_LARGE, "Larger than 1.5 MiB.", 413)
        val ref = VoicePacks.read(pack)
            ?: throw CameraApiException(ErrorCodes.BAD_VOICE_PACK, "Not a voice pack.", 400, details = mapOf("reason" to "not a DTTVOX01 voice pack"))
        synchronized(lock) {
            if (speedcamVoicePack?.id != ref.id) speedcamVoiceInstalls++
            speedcamVoicePack = VoicePackInfo(ref.id, ref.language, ref.label, source = "app", builtin = false, clips = 12)
        }
        return speedcamVoiceStatus()
    }

    override suspend fun clients(): List<ClientInfo> {
        call(needsAuth = true)
        requireFeature(Feature.CLIENTS)
        val me = binding?.credentials?.kid
        return synchronized(lock) {
            clients.keys.map { kid ->
                val m = clientMeta[kid]
                ClientInfo(kid, m?.kind ?: "phone", m?.name ?: "Phone", m?.createdAt, if (kid == me) clock() else m?.lastSeenAt, kid == me)
            }.sortedByDescending { it.createdAt }
        }
    }

    override suspend fun revokeClient(kid: String) {
        call(needsAuth = true)
        requireFeature(Feature.CLIENTS)
        val m = synchronized(lock) {
            if (clients.remove(kid) == null) throw CameraApiException(ErrorCodes.NOT_FOUND, "No such client.", 404)
            clientMeta.remove(kid)
        }
        emitEvent(CameraEvent.Client(clock(), ++historyId, "revoked", kid, m?.name ?: "phone", m?.kind ?: "phone"))
        revoked.tryEmit(kid)
    }

    override suspend fun rotateHotspotPassphrase(): String {
        call(needsAuth = true)
        requireFeature(Feature.NETWORK)
        return newPassphrase().also { passphrase = it }
    }

    private fun newPassphrase(): String {
        val alphabet = "23456789abcdefghjkmnpqrstuvwxyz"
        return (0 until 4).joinToString("-") { (0 until 5).map { alphabet[random.nextInt(alphabet.length)] }.joinToString("") }
    }

    /** The camera's own screen removes a phone (Paired phones › Remove): no API call, no auth. */
    fun revokeFromCamera(kid: String): Boolean {
        val m = synchronized(lock) {
            if (clients.remove(kid) == null) return false
            clientMeta.remove(kid)
        }
        emitEvent(CameraEvent.Client(clock(), ++historyId, "revoked", kid, m?.name ?: "phone", m?.kind ?: "phone"))
        revoked.tryEmit(kid)
        return true
    }

    /** Names of the clients the camera knows (tests). */
    fun clientNames(): List<String> = synchronized(lock) { clients.keys.map { clientMeta[it]?.name ?: "Phone" } }

    /** Whether the camera still accepts this key (tests check unpairing with it). */
    fun knowsClient(kid: String): Boolean = synchronized(lock) { kid in clients }

    /** Registers a key as already paired (a phone that paired in an earlier run of the app). */
    fun trustClient(credentials: ClientCredentials, name: String = "This phone") {
        clients[credentials.kid] = credentials.apiKey
        clientMeta[credentials.kid] = ClientMeta(name, "phone", clock() - Duration.ofDays(3), clock())
        if (_display.value.pairingOpen) closePairingWindow()
    }

    override fun events(performance: Boolean): Flow<CameraUpdate> = channelFlow {
        call(needsAuth = true)
        if (performance && Feature.PERFORMANCE in features) {
            perf.listen(true)
            launch(start = CoroutineStart.UNDISPATCHED) { perf.samples.collect { send(CameraUpdate.Performance(it, _state.value)) } }
        }
        setSection { it.copy(activity = it.activity!!.copy(eventClients = it.activity.eventClients + 1)) }
        // Subscribe before the snapshot goes out, so changes made in reaction to it are not lost.
        val relay = launch(start = CoroutineStart.UNDISPATCHED) { updates.collect { send(it) } }
        val kid = binding?.credentials?.kid
        launch(start = CoroutineStart.UNDISPATCHED) {
            revoked.first { it == kid }
            close(CameraApiException(ErrorCodes.REVOKED, "This phone's key was revoked.", 401))
        }
        send(CameraUpdate.State(_state.value))
        val ticker = if (config.simulateDriving) launch { drive() } else null
        awaitClose {
            relay.cancel()
            ticker?.cancel()
            setSection { it.copy(activity = it.activity!!.copy(eventClients = max(0, it.activity.eventClients - 1))) }
            if (performance && Feature.PERFORMANCE in features) perf.listen(false)
        }
    }

    // ---- §19 Diagnostics ----

    /** A small SIMULATED bundle in the camera's format, with lines the redaction must catch. */
    override suspend fun diagnostics(boots: Int?): ByteArray {
        call(needsAuth = true)
        requireFeature(Feature.DIAGNOSTICS)
        if (boots != null && boots !in 0..8) throw CameraApiException(ErrorCodes.INVALID_VALUE, "boots is 0 to 8.", 400)
        val files = linkedMapOf(
            "manifest.json" to """{"format":"dtt-diag-camera-v1","simulated":true,"files":["versions.json","logs/current.log"]}""",
            "versions.json" to """{"release":{"product":"dtt-os-a800s","version":"0.0.0-simulated","counter":0},""" +
                """"git_rev":"simulated","recorder":"recorderd","recorder_firmware":"SIMULATED"}""",
            "logs/current.log" to listOf(
                "     1.204 kernel: <4>SIMULATED camera bundle",
                "     5.310 recorderd: recording started, front 2560x1440, rear 1920x1080",
                "     9.022 netd: client aa:bb:cc:dd:ee:ff joined",
                "    12.400 recorderd: gps \$GPRMC,123519.00,A,4807.0380,N,01131.0000,E,22.4,84.4,230394,,,A*00",
                "    30.002 recorderd: warning: card write slow (812 ms)",
            ).joinToString("\n", postfix = "\n"),
        )
        val out = java.io.ByteArrayOutputStream()
        java.util.zip.ZipOutputStream(out).use { z ->
            for ((name, text) in files) {
                z.putNextEntry(java.util.zip.ZipEntry(name))
                z.write(text.toByteArray())
                z.closeEntry()
            }
        }
        return out.toByteArray()
    }

    // ---- §17 Performance ----

    private suspend fun perfCall() {
        call(needsAuth = true)
        requireFeature(Feature.PERFORMANCE)
    }

    override suspend fun performance(): PerfState { perfCall(); return perf.state.value }
    override suspend fun performancePresets(): List<PerfPreset> { perfCall(); return perf.presets() }
    override suspend fun setPerformanceTest(setup: TestSetup): TestSetup { perfCall(); return perf.setTest(setup) }
    override suspend fun performanceArm(setup: TestSetup?) { perfCall(); perf.arm(setup) }
    override suspend fun performanceCancel() { perfCall(); perf.cancel() }
    override suspend fun performanceSpeedReset() { perfCall(); perf.speedReset() }
    override suspend fun setPerformanceGpsMode(mode: String) { perfCall(); perf.setGpsMode(mode) }
    override suspend fun lapLineSet(line: LapLine?, widthM: Double?): LapLine { perfCall(); return perf.lineSet(line, widthM) }
    override suspend fun lapLineClear() { perfCall(); perf.lineClear() }
    override suspend fun lapStart() { perfCall(); perf.lapStart() }
    override suspend fun lapStop(): String? { perfCall(); return perf.lapStop() }
    override suspend fun lapReferenceSet(resultId: String, lap: Int?) { perfCall(); perf.referenceSet(resultId, lap) }
    override suspend fun lapReferenceClear() { perfCall(); perf.referenceClear() }
    override suspend fun performanceResults(limit: Int, cursor: String?): PerfResultsPage { perfCall(); return perf.list(limit, cursor) }
    override suspend fun performanceResult(id: String, maxPoints: Int): PerfResultDetail { perfCall(); return perf.detail(id, maxPoints) }
    override suspend fun deletePerformanceResult(id: String) { perfCall(); perf.delete(id) }
    override suspend fun exportPerformanceResult(id: String, format: PerfExport): String { perfCall(); return perf.export(id, format) }

    /** The newest front clip covering [start] (or the newest Normal clip): where a result is on video. */
    private fun clipsAt(start: Instant, durationS: Double): List<ClipRange> {
        val local = LocalDateTime.ofInstant(start, zone)
        val all = synchronized(lock) { clips.toList() }
        val clip = all.filter { it.category == ClipCategory.NORMAL }
            .firstOrNull { c -> !local.isBefore(c.localTime) && local.isBefore(c.localTime.plusSeconds((c.durationS ?: 60.0).toLong())) }
            ?: all.filter { it.category == ClipCategory.NORMAL }.maxByOrNull { it.localTime }
            ?: return emptyList()
        val from = Duration.between(clip.localTime, local).toMillis() / 1000.0
        val inClip = if (from in 0.0..(clip.durationS ?: 60.0)) from else 10.0
        return listOf(ClipRange(clip.id, maxOf(0.0, inClip - 2.0), minOf(clip.durationS ?: 60.0, inClip + durationS), -minOf(2.0, inClip)))
    }

    override suspend fun status(): CameraState {
        call(needsAuth = true)
        return _state.value
    }

    override suspend fun eventHistory(afterId: Long?, limit: Int): List<CameraEvent> {
        call(needsAuth = true)
        return synchronized(lock) { history.filter { afterId == null || (it.historyId ?: 0) > afterId }.takeLast(limit) }
    }

    override suspend fun still(camera: CameraSide, size: StillSize, ifNoneMatch: String?): Still {
        call(needsAuth = true)
        requireFeature(Feature.STILL)
        val st = _state.value
        if ((st.thermal?.step ?: 0) >= 3) throw CameraApiException(ErrorCodes.HEAT, "Too hot.", 503)
        if (st.cameras[camera]?.state != FeedState.OK) throw CameraApiException(ErrorCodes.CAMERA_UNAVAILABLE, "No signal.", 503)
        val refresh = if ((st.thermal?.step ?: 0) >= 1 || st.power?.source == PowerSource.BATTERY || st.sd?.state == SdState.SLOW) 5 else 3
        // The camera encodes at most one frame per second; the counter advances with the wall clock.
        val counter = clock().epochSecond
        val scene = liveScene(camera)
        val jpeg = frames.frame(scene, (counter % frames.count(scene)).toInt())
        val etag = "\"$counter-${jpeg.size}\""
        stillCounter++
        if (ifNoneMatch == etag) return Still.NotModified(refresh)
        return Still.Frame(jpeg, etag, Instant.ofEpochSecond(counter), refresh)
    }

    /** How many still requests the camera has served (tests check the UI-10 cadence with it). */
    val stillRequests: Long get() = stillCounter

    /** Live viewers right now (tests check that live stops when it should). */
    val liveViewerCount: Int get() = liveViewers

    override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
        call(needsAuth = true)
        requireFeature(Feature.LIVE)
        val admitted = synchronized(lock) {
            if (liveViewers >= 2) false else { liveViewers++; true }
        }
        if (!admitted) {
            emit(LiveFrame.End(ErrorCodes.TOO_MANY_VIEWERS, "At most 2 live viewers."))
            return@flow
        }
        setSection { it.copy(activity = it.activity!!.copy(liveViewers = liveViewers)) }
        try {
            emit(LiveFrame.Meta(codec = "jpeg", width = 640, height = 360, format = "jpeg"))
            var elapsed = 0L
            var i = 0
            while (true) {
                val st = _state.value
                if (PictureRulesBridge.heatEndsLive(st)) {
                    emit(LiveFrame.End(ErrorCodes.HEAT, "Live view is off while the camera is hot."))
                    return@flow
                }
                if (elapsed >= config.liveSessionLimitMs) {
                    emit(LiveFrame.End(ErrorCodes.SESSION_LIMIT, "Live sessions last at most 10 minutes."))
                    return@flow
                }
                val scene = liveScene(camera)
                emit(LiveFrame.Media(frames.frame(scene, i % frames.count(scene)), keyFrame = true))
                i++
                delay(config.liveFrameMs)
                elapsed += config.liveFrameMs
            }
        } finally {
            synchronized(lock) { liveViewers = max(0, liveViewers - 1) }
            setSection { it.copy(activity = it.activity!!.copy(liveViewers = liveViewers)) }
        }
    }

    override suspend fun files(query: FileQuery): FilePage {
        call(needsAuth = true)
        requireFeature(Feature.FILES)
        val all = synchronized(lock) {
            clips.filter { c -> query.category == null || c.category == query.category }
                .map { c -> if (query.camera == null) c else c.copy(files = c.files.filter { it.camera == query.camera }) }
                .filter { it.files.isNotEmpty() }
                .sortedWith(FakeData.NEWEST_FIRST)
        }
        val start = query.cursor?.let { cur -> all.indexOfFirst { it.id == cur }.takeIf { it >= 0 } } ?: 0
        val limit = query.limit.coerceIn(1, 200)
        val page = all.drop(start).take(limit)
        val next = all.getOrNull(start + limit)?.id
        return FilePage(page, next)
    }

    override suspend fun filesSummary(): List<FilesSummary> {
        call(needsAuth = true)
        return synchronized(lock) {
            clips.flatMap { c -> c.files.map { c.category to it } }
                .groupBy { (cat, f) -> cat to f.camera }
                .map { (k, v) -> FilesSummary(k.first, k.second, v.size, v.sumOf { it.second.sizeBytes }) }
        }
    }

    override suspend fun thumbnail(path: String): ByteArray? {
        call(needsAuth = true)
        if (Feature.THUMBS !in features) return null
        val clip = synchronized(lock) { clips.firstOrNull { c -> c.files.any { it.path == path } } } ?: return null
        val side = clip.files.first { it.path == path }.camera
        val scene = data.sceneFor(clip.id, side)
        return frames.frame(scene, (clip.index % frames.count(scene)))
    }

    override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> = flow {
        call(needsAuth = true)
        val (file, sample) = media(path)
        if (file.growing) throw CameraApiException(ErrorCodes.FILE_IN_USE, "Still being recorded.", 409)
        val total = sample?.size?.toLong() ?: minOf(file.sizeBytes, config.downloadBytesCap)
        var sent = resumeFrom.coerceIn(0, total)
        val etag = etag(file)
        val chunk = 256 * 1024
        sink.open(append = sent > 0).use { out ->
            val buf = ByteArray(chunk) { (it % 251).toByte() }
            while (sent < total) {
                val n = minOf(chunk.toLong(), total - sent).toInt()
                if (sample != null) out.write(sample, sent.toInt(), n) else out.write(buf, 0, n)
                sent += n
                val throttled = (_state.value.thermal?.actions ?: emptySet()).contains("downloads_paused")
                emit(TransferProgress(sent, total, throttled = throttled, etag = etag))
                delay(if (throttled) 1_000 else 60)
            }
        }
        emit(TransferProgress(sent, total, done = true, etag = etag))
    }

    override suspend fun clipIndex(path: String): ClipIndex? {
        call(needsAuth = true)
        if (Feature.CLIP_INDEX !in features) return null
        val (file, sample) = media(path)
        if (sample == null) return null
        val ix = sampleIndex ?: try {
            val tmp = java.io.File.createTempFile("fake-clip", ".mp4")
            try { Fmp4Index.index(tmp.apply { writeBytes(sample) }) } finally { tmp.delete() }
        } catch (e: Fmp4Index.Fmp4IndexException) {
            return null
        }.also { sampleIndex = it }
        if (ix.fragments.isEmpty()) return null
        return ClipIndex(sample.size.toLong(), if (file.growing) null else etag(file), ix.initSize, ix.trackId, ix.timescale, ix.fragments)
    }

    private var sampleIndex: Fmp4Index.Index? = null

    override fun downloadRange(path: String, file: java.io.File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = flow {
        call(needsAuth = true)
        requireFeature(Feature.CLIP_INDEX)
        val (clip, sample) = media(path)
        if (etag != null && etag != etag(clip)) throw CameraApiException("file_changed", "The file is another one now.", 412)
        val total = sample?.size?.toLong() ?: minOf(clip.sizeBytes, config.downloadBytesCap)
        val until = minOf(total, end?.let { it + 1 } ?: total)
        var at = start
        java.io.RandomAccessFile(file, "rw").use { out ->
            out.seek(start)
            while (at < until) {
                val n = minOf(rangeChunk, until - at).toInt()
                out.write(sample?.copyOfRange(at.toInt(), at.toInt() + n) ?: ByteArray(n) { ((at + it) % 251).toByte() })
                at += n
                emit(TransferProgress(at, total, etag = etag(clip)))
                delay(15)
            }
        }
        emit(TransferProgress(at, total, done = true, etag = etag(clip)))
    }

    private val rangeChunk = 64L * 1024

    private fun etag(f: ClipFile) = "\"${f.sizeBytes}-${f.modifiedAt.epochSecond}\""

    /** The listed file at [path] and the MP4 sent for it, if there is one. */
    private fun media(path: String): Pair<ClipFile, ByteArray?> {
        val f = synchronized(lock) { clips.flatMap { it.files }.firstOrNull { it.path == path || it.lowResPath == path } }
            ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such file.", 404)
        return f to (if (f.kind == FileKind.VIDEO) config.sampleClip?.invoke() else null)
    }

    override suspend fun delete(paths: List<String>, ids: List<String>, includeProtected: Boolean): DeleteResult {
        call(needsAuth = true)
        require(paths.size + ids.size <= 500) { "at most 500 entries" }
        val deleted = mutableListOf<String>()
        val failed = mutableMapOf<String, ApiError>()
        synchronized(lock) {
            for (id in ids) {
                val c = clips.firstOrNull { it.id == id }
                when {
                    c == null -> failed[id] = ApiError("not_found", "No such clip.")
                    (c.protected || c.hashed) && !includeProtected -> failed[id] = ApiError(ErrorCodes.PROTECTED, "Protected clip.")
                    c.files.any { it.growing } -> failed[id] = ApiError(ErrorCodes.FILE_IN_USE, "Still being recorded.")
                    else -> { clips.remove(c); deleted += id }
                }
            }
            for (p in paths) {
                val c = clips.firstOrNull { cl -> cl.files.any { it.path == p } }
                if (c == null) { failed[p] = ApiError("not_found", "No such file."); continue }
                if ((c.protected || c.hashed) && !includeProtected) { failed[p] = ApiError(ErrorCodes.PROTECTED, "Protected clip."); continue }
                val rest = c.files.filterNot { it.path == p }
                clips.remove(c)
                if (rest.isNotEmpty()) clips += c.copy(files = rest)
                deleted += p
            }
            clips.sortWith(FakeData.NEWEST_FIRST)
        }
        return DeleteResult(deleted, failed)
    }

    override suspend fun gpsLogs(): List<GpsLog> {
        call(needsAuth = true)
        requireFeature(Feature.GPS)
        return data.gpsLogs.reversed().map { (name, text) ->
            GpsLog(name, text.length.toLong(), Instant.ofEpochSecond(text.lineSequence().last { it.isNotBlank() }.substringBefore(',').toLong()))
        }
    }

    override suspend fun gpsTrack(name: String): List<GpsLines.Line.Point> {
        call(needsAuth = true)
        val text = data.gpsLogs.firstOrNull { it.first == name }?.second ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such log.", 404)
        return GpsLines.points(text)
    }

    override suspend fun markMoment(at: Instant?, preS: Int, postS: Int): MomentAck {
        call(needsAuth = true)
        requireFeature(Feature.MOMENTS)
        if (preS !in 0..60 || postS !in 10..60) throw CameraApiException(ErrorCodes.INVALID_VALUE, "pre_s 0–60, post_s 10–60.", 400)
        val id = ++momentId
        val atLocal = LocalDateTime.ofInstant(at ?: clock(), zone).withNano(0)
        setSection { it.copy(recording = it.recording!!.copy(eventActive = true)) }
        scope.launch {
            delay(config.markWindowMs)
            val clip = synchronized(lock) {
                // As recorderd since R16: a marked moment is an EV set (cardv's locked-clip form,
                // so cardv counts it); "marked" is the reason, not the type code.
                val c = data.clip("EV", atLocal, nextIndex(), (preS + postS).toDouble(), liveScene(CameraSide.FRONT) to liveScene(CameraSide.REAR), reason = "marked")
                clips.add(0, c)
                clips.sortWith(FakeData.NEWEST_FIRST)
                c
            }
            setSection { it.copy(recording = it.recording!!.copy(eventActive = false)) }
            emitEvent(CameraEvent.MomentMarked(clock(), ++historyId, id, listOf(clip.id)))
        }
        return MomentAck(id, clipIdsPending = true)
    }

    override suspend fun notAnEvent(clipIds: List<String>): NotEventResult {
        call(needsAuth = true)
        requireFeature(Feature.NOT_EVENT)
        val moved = mutableMapOf<String, String>()
        val failed = mutableMapOf<String, ApiError>()
        synchronized(lock) {
            for (id in clipIds) {
                val i = clips.indexOfFirst { it.id == id }
                val c = clips.getOrNull(i)
                if (c == null || (c.type != "EV" && c.type != "MK")) {
                    failed[id] = ApiError(ErrorCodes.INVALID_VALUE, "Only EV and MK clips can be moved back.")
                    continue
                }
                val n = data.clip("NO", c.localTime, c.index, c.durationS, data.sceneFor(c.id, CameraSide.FRONT) to data.sceneFor(c.id, CameraSide.REAR))
                clips[i] = n
                moved[id] = n.id
            }
            clips.sortWith(FakeData.NEWEST_FIRST)
        }
        if (moved.isNotEmpty()) emitEvent(CameraEvent.NotEvent(clock(), ++historyId, moved))
        return NotEventResult(moved, failed)
    }

    override suspend fun buildIncidentPack(clipIds: List<String>, sink: ByteSink): IncidentPack {
        call(needsAuth = true)
        requireFeature(Feature.INCIDENT)
        val chosen = synchronized(lock) { clipIds.map { id -> clips.firstOrNull { it.id == id } ?: throw CameraApiException("not_found", "No clip $id.", 404) } }
        if (chosen.any { !it.hashed }) throw CameraApiException(ErrorCodes.NOT_HASHED, "Only event and marked clips carry proof.", 404)
        val entries = mutableListOf<IncidentZip.Entry>()
        val verifications = mutableListOf<ClipVerification>()
        for (c in chosen) for (f in c.files) {
            // Stand-in content: the clip's thumbnail. A real pack holds the recording itself.
            val body = frames.frame(data.sceneFor(c.id, f.camera), c.index % frames.count(data.sceneFor(c.id, f.camera)))
            val manifest = """{"format":"dtt-incident-manifest-v1","camera_id":"$cameraId","device_key_id":"$deviceKeyId","clip_id":"${c.id}","reason":"${c.reason}","file":{"path":"${f.path}","size_bytes":${body.size},"sha256":"${sha256(body).toHex()}"},"hash_alg":"sha256","simulated":true}"""
            entries += IncidentZip.Entry.bytes(f.name, body)
            entries += IncidentZip.Entry.bytes("${f.name}.manifest.json", manifest.toByteArray())
            entries += IncidentZip.Entry.bytes("${f.name}.manifest.sig", ByteArray(64))
            verifications += ClipVerification(f.path, signatureValid = true, fragments = listOf(FragmentCheck.OK), wholeFileMatches = true)
        }
        val written = IncidentZip.write(sink.open(append = false), IncidentZip.Info(cameraId, deviceKeyId, clock(), simulated = true), entries)
        return IncidentPack(IncidentZip.FORMAT, written.names, verifications, written.sizeBytes)
    }

    override suspend fun settings(): SettingsDoc {
        call(needsAuth = true)
        return SettingsDoc(data.schema, synchronized(lock) { settingsValues.toMap() })
    }

    override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
        call(needsAuth = true)
        val errors = mutableMapOf<String, String>()
        for ((id, v) in values) {
            val spec = data.schema.firstOrNull { it.id == id }
            if (spec == null) { errors[id] = "unknown_setting"; continue }
            val ok = when (spec.type) {
                SettingType.BOOL -> v == "true" || v == "false"
                SettingType.ENUM -> spec.options.any { it.value == v }
                SettingType.INT -> v.toIntOrNull()?.let { n -> (spec.min == null || n >= spec.min) && (spec.max == null || n <= spec.max) } == true
                else -> true
            }
            if (!ok) errors[id] = ErrorCodes.INVALID_VALUE
        }
        val all = synchronized(lock) { settingsValues.toMap() } + values
        for (id in values.keys) if (CardSpace.owns(id) && !CardSpace.allowed(id, all.getValue(id), all)) errors[id] = ErrorCodes.INVALID_VALUE
        if (errors.isNotEmpty()) {
            val code = if (errors.values.all { it == "unknown_setting" }) "unknown_setting" else ErrorCodes.INVALID_VALUE
            throw CameraApiException(code, "Nothing applied.", 400, details = errors)
        }
        val language = values[FakeSettingIds.LANGUAGE] ?: "en"
        if (language != "en" && Feature.SCREEN_LANGUAGE in features && synchronized(lock) { screenPack?.language } != language) {
            throw CameraApiException(ErrorCodes.LANGUAGE_PACK_MISSING, "send the pack for this language first", 409)
        }
        synchronized(lock) { settingsValues.putAll(values) }
        values[FakeSettingIds.AUDIO]?.let { a -> setSection { it.copy(recording = it.recording!!.copy(audio = a == "true")) } }
        return values.keys.associateWith { id -> data.schema.first { it.id == id }.apply }
    }

    /** Factory reset: the Wi-Fi password changes. False: the camera's Wi-Fi service did not answer. */
    @Volatile var resetRotates = true

    override suspend fun action(action: CameraAction): ActionResult {
        call(needsAuth = true)
        when (action) {
            CameraAction.PHOTO -> {
                val now = LocalDateTime.ofInstant(clock(), zone).withNano(0)
                val c = data.clip("PH", now, nextIndex(), null, liveScene(CameraSide.FRONT) to liveScene(CameraSide.REAR))
                synchronized(lock) { clips.add(0, c) }
                emitEvent(CameraEvent.ClipSaved(clock(), clipId = c.id, category = "Photo"))
            }
            CameraAction.RECORD_START -> setSection { it.copy(recording = it.recording!!.copy(state = RecordingState.RECORDING, since = clock())) }
            CameraAction.RECORD_STOP -> setSection { it.copy(recording = it.recording!!.copy(state = RecordingState.STOPPED, since = null)) }
            CameraAction.FACTORY_RESET -> {
                val known = synchronized(lock) {
                    activeVoice = null; speedcamList = null; speedcamVoicePack = null; startPictureId = null; screenPack = null
                    settingsValues.putAll(data.initialValues)
                    cameraId = ByteArray(8).also(random::nextBytes).toHex()
                    clients.keys.toList().also { clients.clear(); clientMeta.clear() }
                }
                if (resetRotates) passphrase = newPassphrase()
                known.forEach(revoked::tryEmit)
                return ActionResult(rotated = resetRotates, homeCleared = resetRotates)
            }
            CameraAction.REBOOT, CameraAction.FORMAT_SD -> Unit
        }
        return ActionResult()
    }

    override suspend fun setTime(utc: Instant, utcOffsetS: Int, country: String?): TimeResult {
        call(needsAuth = true)
        if (utc.atZone(ZoneId.of("UTC")).year !in 2024..2099) throw CameraApiException(ErrorCodes.INVALID_VALUE, "Out of range.", 400)
        epoch = hex(8)
        setSection { it.copy(device = it.device!!.copy(time = utc, timeValid = true, timeSource = TimeSource.PHONE, utcOffsetS = utcOffsetS, epoch = epoch,
            country = country?.uppercase() ?: it.device.country)) }
        emitEvent(CameraEvent.EpochChanged(clock(), epoch = epoch, reason = "clock_set"))
        return TimeResult(utc, epoch)
    }

    override suspend fun updateStatus(): UpdateStatus {
        call(needsAuth = true)
        return updateStatus.copy(armed = armed.takeIf { reportsArmed })
    }

    /**
     * Resumes from what the camera already holds for this package (API §11 `GET /update/package`),
     * like core's `uploadUpdateFile`. A cancelled collection leaves the received bytes in place.
     * On completion the camera checks the signature and the counter (`rollback` when not above
     * the installed one).
     */
    override fun uploadUpdate(pkg: UpdatePackage): Flow<TransferProgress> = flow {
        call(needsAuth = true)
        if ((_state.value.thermal?.step ?: 0) >= 2) throw CameraApiException(ErrorCodes.HEAT, "Too hot to update.", 503)
        val sha = pkg.sha256.lowercase()
        if (!armed && synchronized(lock) { updateReceived[sha] ?: 0 } == 0L) {
            throw CameraApiException(ErrorCodes.NOT_ARMED, "This camera needs a one-time setup over the SD card.", 409)
        }
        if (updateStatus.state == UpdateState.VERIFIED && updateStatus.stagedSha256 == sha) {
            emit(TransferProgress(pkg.sizeBytes, pkg.sizeBytes, done = true))
            return@flow
        }
        var sent = synchronized(lock) { updateReceived[sha]?.coerceAtMost(pkg.sizeBytes) ?: 0 }
        stagedCounter = pkg.counter
        setUpdate(UpdateStatus(UpdateState.RECEIVING, updateStatus.currentVersion, updateStatus.currentCounter, pkg.version, sha, (sent * 100 / pkg.sizeBytes.coerceAtLeast(1)).toInt()))
        emit(TransferProgress(sent, pkg.sizeBytes))
        while (sent < pkg.sizeBytes) {
            delay(config.updateChunkDelayMs)
            if (binding == null) throw CameraApiException(ErrorCodes.NOT_CONNECTED, "No link to the camera.", 0)
            sent = minOf(pkg.sizeBytes, sent + config.updateChunkBytes)
            synchronized(lock) { updateReceived[sha] = sent }
            setUpdate(updateStatus.copy(progressPct = (sent * 100 / pkg.sizeBytes).toInt()))
            emit(TransferProgress(sent, pkg.sizeBytes))
        }
        setUpdate(updateStatus.copy(state = UpdateState.VERIFYING, progressPct = null))
        delay(600)
        synchronized(lock) { updateReceived.remove(sha) }
        val failure = when {
            !pkg.signatureValid -> "bad_signature"
            pkg.counter <= updateStatus.currentCounter -> "rollback"
            else -> null
        }
        if (failure != null) {
            setUpdate(updateStatus.copy(state = UpdateState.FAILED, code = failure))
            emitEvent(CameraEvent.Update(clock(), null, UpdateState.FAILED, pkg.version, failure))
            throw CameraApiException(failure, "The camera refused the package.", 0)
        }
        setUpdate(updateStatus.copy(state = UpdateState.VERIFIED))
        emitEvent(CameraEvent.Update(clock(), null, UpdateState.VERIFIED, pkg.version, null))
        emit(TransferProgress(sent, pkg.sizeBytes, done = true))
    }

    override suspend fun installUpdate(sha256: String) {
        call(needsAuth = true)
        if (!armed) throw CameraApiException(ErrorCodes.NOT_ARMED, "This camera needs a one-time setup over the SD card.", 409)
        if (updateStatus.state != UpdateState.VERIFIED || !updateStatus.stagedSha256.equals(sha256, ignoreCase = true)) {
            throw CameraApiException(ErrorCodes.INVALID_VALUE, "Nothing verified to install.", 409)
        }
        if (_state.value.recording?.eventActive == true) throw CameraApiException(ErrorCodes.BUSY, "An event clip is being written.", 409)
        val target = updateStatus.stagedVersion ?: return
        val counter = stagedCounter
        val outcome = nextInstallOutcome.also { nextInstallOutcome = null }
        setUpdate(updateStatus.copy(state = UpdateState.INSTALLING, progressPct = 0))
        emitEvent(CameraEvent.Update(clock(), null, UpdateState.INSTALLING, target, null))
        scope.launch {
            delay(config.updateInstallMs)
            if (outcome != null && outcome != "rolled_back") {
                setUpdate(updateStatus.copy(state = UpdateState.FAILED, code = outcome, progressPct = null))
                emitEvent(CameraEvent.Update(clock(), null, UpdateState.FAILED, target, outcome))
                return@launch
            }
            setUpdate(updateStatus.copy(state = UpdateState.RESTARTING, progressPct = null))
            emitEvent(CameraEvent.Update(clock(), null, UpdateState.RESTARTING, target, null))
            delay(config.updateRestartMs)
            if (outcome == "rolled_back") {
                // The trial boot fell back to the old slot (updater README "Fallback").
                setUpdate(UpdateStatus(UpdateState.IDLE, updateStatus.currentVersion, updateStatus.currentCounter, code = "rolled_back"))
                emitEvent(CameraEvent.Update(clock(), null, UpdateState.IDLE, updateStatus.currentVersion, "rolled_back"))
                return@launch
            }
            setUpdate(UpdateStatus(UpdateState.IDLE, target, counter.coerceAtLeast(updateStatus.currentCounter + 1)))
            setSection { it.copy(device = it.device!!.copy(osVersion = target)) }
            emitEvent(CameraEvent.Update(clock(), null, UpdateState.IDLE, target, null))
        }
    }

    // ================= internals =================

    private suspend fun call(needsAuth: Boolean) {
        if (config.latencyMs > 0) delay(config.latencyMs)
        val b = binding ?: throw CameraApiException(ErrorCodes.NOT_CONNECTED, "No link to the camera.", 0)
        if (needsAuth) {
            if (_display.value.pairingOpen) throw CameraApiException(ErrorCodes.PAIRING_MODE, "The camera is pairing a phone.", 503, retryAfterS = 10)
            val c = b.credentials ?: throw CameraApiException("auth_required", "Not paired.", 401)
            val key = clients[c.kid] ?: throw CameraApiException("unknown_key", "Unknown or revoked key.", 401)
            if (!key.contentEquals(c.apiKey)) throw CameraApiException(ErrorCodes.BAD_SIGNATURE, "Signature mismatch.", 401)
        }
    }

    private fun requireFeature(f: Feature) {
        if (f !in features) throw CameraApiException(ErrorCodes.NOT_SUPPORTED, "${f.wire} is not supported by this build.", 501)
    }

    private fun closePairingWindow() {
        _display.value = Display(false, null, null, 0)
        session = null
        pendingKeys.clear()
        setWifiMode(WifiMode.HOTSPOT)
    }

    private fun setWifiMode(mode: WifiMode) = setSection { it.copy(wifi = it.wifi?.copy(mode = mode)) }

    private fun newCode(): String = "%06d".fmt(random.nextInt(0, 1_000_000))

    private fun nextIndex(): Int = synchronized(lock) { (clips.maxOfOrNull { it.index } ?: 100) + 1 }

    private fun liveScene(camera: CameraSide): Scene {
        val h = LocalDateTime.ofInstant(clock(), zone).hour
        return when {
            h in 7..16 -> if (camera == CameraSide.FRONT) Scene.DAY_FRONT else Scene.DAY_REAR
            h in 17..19 -> if (camera == CameraSide.FRONT) Scene.DUSK_FRONT else Scene.DUSK_REAR
            else -> if (camera == CameraSide.FRONT) Scene.NIGHT_FRONT else Scene.NIGHT_REAR
        }
    }

    private fun setSection(f: (CameraState) -> CameraState) {
        _state.update(f)
        updates.tryEmit(CameraUpdate.State(_state.value))
    }

    private fun setUpdate(s: UpdateStatus) {
        updateStatus = s
        setSection { it.copy(update = UpdateBrief(s.state, s.stagedVersion ?: s.currentVersion, s.progressPct)) }
    }

    private fun emitEvent(e: CameraEvent) {
        if (e.historyId != null) synchronized(lock) { history += e }
        updates.tryEmit(CameraUpdate.Event(e, _state.value))
    }

    /** One step per second: position along the latest route, speed, temperatures, card space. */
    private suspend fun drive() {
        val route = Trips.compute(dtt.a800s.camera.logic.GpsLines.points(data.gpsLogs.last().second)).firstOrNull()?.points ?: return
        var i = 0
        while (true) {
            val p = route[i % route.size]
            setSection { s ->
                val th = s.thermal!!
                val wobble = ((i % 120) - 60) / 600.0
                s.copy(
                    gps = s.gps!!.copy(lat = p.lat, lon = p.lon, speedMps = (p.speed ?: 0.0) / 3.6, headingDeg = p.heading),
                    thermal = th.copy(socC = ((th.socC ?: 52.0) + wobble).coerceIn(30.0, 95.0), batteryC = ((th.batteryC ?: 38.0) + wobble / 2).coerceIn(20.0, 70.0)),
                    sd = if (i % 30 == 29) s.sd!!.copy(freeBytes = (s.sd.freeBytes - 64L * 1024 * 1024).coerceAtLeast(0)) else s.sd,
                )
            }
            i += 1
            delay(1_000)
        }
    }

    private fun initialState(): CameraState {
        val now = clock()
        val total = 128_000_000_000L
        return CameraState(
            device = DeviceInfo(cameraId, "A800S", "0.2.4", "1.1", 8040, now - Duration.ofSeconds(3), timeValid = false,
                timeSource = TimeSource.UNSET, utcOffsetS = zone.rules.getOffset(now).totalSeconds, epoch = epoch, country = ""),
            recording = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, audio = true, since = now - Duration.ofMinutes(42), eventActive = false),
            cameras = mapOf(
                CameraSide.FRONT to Feed(FeedState.OK, "3840x2160", 30, "h265"),
                CameraSide.REAR to Feed(FeedState.OK, "1920x1080", 30, "h265"),
            ),
            sd = SdCard(SdState.OK, total, (total * 0.38).toLong(), 9_800_000_000L, 21, loopOk = true, label = "SanDisk High Endurance 128 GB"),
            gps = Gps(GpsFix.FIX_3D, 9, 12.9716, 77.5946, 13.0, 45.0, 0.9),
            thermal = Thermal(0, "normal", 52.0, 41.0, emptySet()),
            power = Power(PowerSource.ACC, acc = true, parking = false, battery = Battery(4100, charging = true, pct = 96), supplyMv = 12_600),
            wifi = WifiStatus(WifiMode.HOTSPOT, "5ghz", 40, 1, HomeWifi(configured = true, connected = false, ssid = "Home")),
            activity = Activity(0, 0, false, 0),
            update = UpdateBrief(UpdateState.IDLE, "0.2.4"),
        )
    }

    private fun hex(bytes: Int): String = random.nextBytes(bytes).toHex()

    private fun ByteArray.toHex(): String = joinToString("") { "%02x".fmt(it.toInt() and 0xff) }

    private fun sha256(b: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(b)
}

/** Shared with [dtt.a800s.camera.logic.PictureRules]: the camera ends live at heat step 2+ or `live_off`. */
internal object PictureRulesBridge {
    fun heatEndsLive(s: CameraState): Boolean = dtt.a800s.camera.logic.PictureRules.liveBlockedByHeat(s.thermal)
}
