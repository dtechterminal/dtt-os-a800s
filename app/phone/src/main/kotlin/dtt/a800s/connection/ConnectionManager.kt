package dtt.a800s.connection

import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.Feature
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.logic.TimeSyncPolicy
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withTimeoutOrNull
import java.time.Instant
import java.time.ZoneId

sealed interface ConnectionState {
    data object NotPaired : ConnectionState
    /**
     * Not linked. [wifiOff]: the phone's Wi-Fi is off, so the app waits for it instead of trying
     * (A34); [hotspotOn]: the phone hosts a hotspot meanwhile. [joinFailure]: why Android could
     * not join the camera's hotspot (Android 14+, A53); [retrying] false: the loop stopped on
     * that reason ([JoinRetry]) and waits for the user or a new pairing.
     */
    data class Disconnected(
        val lastSeen: Instant?,
        val problem: String? = null,
        val wifiOff: Boolean = false,
        val hotspotOn: Boolean = false,
        val joinFailure: JoinFailure? = null,
        val retrying: Boolean = true,
    ) : ConnectionState {
        /** The camera no longer knows this phone's key: only pairing again helps. */
        val needsPairing: Boolean get() = isPairingProblem(problem)

        /** The camera's hotspot kept refusing the stored passphrase: pair again (A53). */
        val wrongPassword: Boolean get() = joinFailure == JoinFailure.AUTHENTICATION && !retrying

        /** Only pairing again helps: removed from the camera, or a refused passphrase. */
        val pairAgain: Boolean get() = needsPairing || wrongPassword
    }

    /** [lastFailure]: why the attempt before failed (Android 14+), so screens keep saying it. */
    data class Connecting(val attempt: Int, val lastFailure: JoinFailure? = null) : ConnectionState
    data class Connected(val networkHandle: Long, val since: Instant) : ConnectionState
}

/** API §2.3 codes that mean the camera no longer knows this phone's key. */
private val PAIRING_CODES = setOf("unknown_key", "auth_required", "session_expired", "revoked")

/**
 * True when [problem] (a `CameraApiException` message, "code: message", as the connection loop
 * keeps it) says the camera removed or never knew this phone: reconnecting cannot help.
 */
fun isPairingProblem(problem: String?): Boolean {
    if (problem == null) return false
    val code = problem.substringBefore(':').trim()
    return code in PAIRING_CODES || problem.contains("revoked", ignoreCase = true) ||
        problem.contains("unpaired", ignoreCase = true)
}

/**
 * Why the app wants the camera link. The link is held while any reason is active (API §5.1).
 * DOWNLOAD: a clip download running in `ClipDownloadService` after the app left the screen.
 */
enum class Want { UI, SERVICE, CAR, MEDIA, DOWNLOAD }

/** What screens and system surfaces read. [ConnectionManager] implements it. */
interface CameraSession {
    val connection: StateFlow<ConnectionState>
    val state: StateFlow<CameraState?>
    val events: SharedFlow<CameraEvent>
    val features: StateFlow<Set<Feature>>
    val paired: StateFlow<PairedCamera?>
    /** Chip and battery temperatures over the last hour, newest last (Health). */
    val temperatures: StateFlow<List<TempSample>>
    /**
     * When [state]'s `device` section last arrived. The camera sends it only in a snapshot or on a
     * change (API §5.1), so Health counts its `uptime_s` on from here.
     */
    val deviceReceivedAt: StateFlow<Instant?>

    fun want(reason: Want)
    fun release(reason: Want)
    fun reloadPairing()

    /** Drops any backoff wait and tries again now ("Connect" on Home, the tile, the widget). */
    fun reconnect()

    /** Live Performance samples (API §17.2), flowing while someone holds [holdPerformance]. Display only. */
    val performance: SharedFlow<LiveSample>

    /**
     * The Performance screens hold this while visible. The camera keeps one events socket per
     * key, so instead of a second socket the events stream is reopened with `performance=1`
     * (and back without it once the last hold goes): that is what puts the camera in
     * performance mode (API §17.1).
     */
    fun holdPerformance(on: Boolean)
}

data class TempSample(val at: Instant, val socC: Double?, val batteryC: Double?)

/**
 * Holds the app-only link and the events stream while someone wants them, reconnecting with the
 * backoff of API §5.1 (1, 2, 4, 8 s, capped at 15 s). The steps count tries in a row that did not
 * give a good connection: one that lasted ([GOOD_AFTER_S]) starts them again at 1 s. On connect it
 * reads `hello` for the feature flags and sets the camera's clock when API §10.3 says so.
 */
class ConnectionManager(
    private val repo: CameraRepository,
    private val link: CameraLink,
    private val store: PairingStore,
    private val prefs: Prefs,
    private val scope: CoroutineScope,
    private val clock: () -> Instant = Instant::now,
    private val zone: () -> ZoneId = { ZoneId.systemDefault() },
    /** Grace before dropping the link once nobody wants it (screen rotation, quick app switches). */
    private val releaseGraceMs: Long = 10_000,
    /** Where the phone is (ISO 3166-1 alpha-2), sent with the time for the camera's anti-flicker. */
    private val country: () -> String? = { null },
) : CameraSession {

    private val _paired = MutableStateFlow(store.load())
    override val paired: StateFlow<PairedCamera?> = _paired.asStateFlow()

    private val _connection = MutableStateFlow(initialState())
    override val connection: StateFlow<ConnectionState> = _connection.asStateFlow()

    private val _state = MutableStateFlow<CameraState?>(null)
    override val state: StateFlow<CameraState?> = _state.asStateFlow()

    private val _events = MutableSharedFlow<CameraEvent>(extraBufferCapacity = 32)
    override val events: SharedFlow<CameraEvent> = _events.asSharedFlow()

    private val _features = MutableStateFlow<Set<Feature>>(emptySet())
    override val features: StateFlow<Set<Feature>> = _features.asStateFlow()

    private val _temps = MutableStateFlow<List<TempSample>>(emptyList())
    override val temperatures: StateFlow<List<TempSample>> = _temps.asStateFlow()

    private val _deviceAt = MutableStateFlow<Instant?>(null)
    override val deviceReceivedAt: StateFlow<Instant?> = _deviceAt.asStateFlow()

    private val _performance = MutableSharedFlow<LiveSample>(extraBufferCapacity = 64)
    override val performance: SharedFlow<LiveSample> = _performance.asSharedFlow()

    private val perfHolds = MutableStateFlow(0)

    override fun holdPerformance(on: Boolean) {
        perfHolds.update { maxOf(0, it + if (on) 1 else -1) }
    }

    private val wants = mutableSetOf<Want>()
    private var job: Job? = null
    private var releaseJob: Job? = null

    /**
     * Set when the loop stopped on a join failure ([JoinRetry]): wanting the link again (a screen,
     * the service) does not restart it; [reconnect], [resume] or a new pairing do.
     */
    @Volatile private var stoppedFor: JoinFailure? = null

    private fun initialState(): ConnectionState =
        if (_paired.value == null) ConnectionState.NotPaired
        else ConnectionState.Disconnected(prefs.lastSeenMs.value?.let(Instant::ofEpochMilli))

    /**
     * The paired camera, for a trigger that acts only when there is one. A process the car just
     * started may have found the pairing unreadable for a moment ([dtt.a800s.data.KeystorePairingStore]), so this
     * reads it again while there is none.
     */
    @Synchronized
    fun pairedNow(): PairedCamera? {
        if (_paired.value == null) {
            store.load()?.let {
                _paired.value = it
                _connection.value = ConnectionState.Disconnected(lastSeen())
            }
        }
        return _paired.value
    }

    override fun reloadPairing() {
        // A new pairing brings the current passphrase: try again.
        stoppedFor = null
        _paired.value = store.load()
        if (_paired.value == null) {
            stop()
            _connection.value = ConnectionState.NotPaired
        } else if (_connection.value == ConnectionState.NotPaired) {
            _connection.value = ConnectionState.Disconnected(null)
        }
        if (wants.isNotEmpty()) start()
    }

    @Synchronized
    override fun want(reason: Want) {
        wants += reason
        releaseJob?.cancel()
        releaseJob = null
        start()
    }

    @Synchronized
    override fun release(reason: Want) {
        wants -= reason
        if (wants.isNotEmpty()) return
        releaseJob?.cancel()
        releaseJob = scope.launch {
            if (reason in GRACED) delay(releaseGraceMs)
            synchronized(this@ConnectionManager) { if (wants.isEmpty()) stop() }
        }
    }

    @Synchronized
    override fun reconnect() {
        if (_connection.value is ConnectionState.Connected) return
        stoppedFor = null
        stop()
        start()
    }

    /**
     * A start from a trigger ([CameraConnectionService]): [byUser] for the tile, the widget, a
     * notification tap or the System screen; false for the car triggers. Ends a stop after a join
     * failure when [JoinRetry.resumes] says so.
     */
    @Synchronized
    fun resume(byUser: Boolean) {
        stoppedFor?.let { if (JoinRetry.resumes(it, byUser)) stoppedFor = null }
        start()
    }

    /** Ends the link now (Disconnect in the notification, unpair). */
    fun disconnectNow() {
        synchronized(this) { wants.clear() }
        stop()
    }

    private fun stop() {
        job?.cancel()
        job = null
    }

    private fun start() {
        if (job?.isActive == true) return
        if (pairedNow() == null) {
            _connection.value = ConnectionState.NotPaired
            return
        }
        if (stoppedFor != null) return
        job = scope.launch { runLoop() }
    }

    private suspend fun runLoop() {
        var attempt = 0
        var lastFailure: JoinFailure? = null
        // Since when every attempt ended in a refused passphrase ([JoinRetry.next]).
        var refusedSince: Instant? = null
        try {
            while (true) {
                val p = _paired.value ?: return
                if (!link.radio.value.enabled) {
                    // Joining can't work with Wi-Fi off: say so and wait for it, no retries (A34).
                    link.radio.takeWhile { !it.enabled }.collect { r ->
                        _connection.value = ConnectionState.Disconnected(lastSeen(), wifiOff = true, hotspotOn = r.hotspotOn)
                    }
                    attempt = 0
                    lastFailure = null
                    refusedSince = null
                    continue
                }
                attempt++
                _connection.value = ConnectionState.Connecting(attempt, lastFailure)
                var failure: JoinFailure? = null
                var good = false
                val problem = try {
                    session(p) { good = true }
                    attempt = 0
                    null
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    failure = (e as? LinkException)?.failure
                    e.message ?: e.javaClass.simpleName
                }
                // The drop after a good connection waits 1 s, not where an earlier drop left off.
                if (good) attempt = 1
                // Android 14+ says why a join failed (A53): a passphrase refused for a minute or a
                // cancelled system dialog stop the retries; the rest back off as before.
                refusedSince = if (failure == JoinFailure.AUTHENTICATION) refusedSince ?: clock() else null
                val next = JoinRetry.next(failure, refusedSince?.let { clock().epochSecond - it.epochSecond } ?: 0)
                lastFailure = failure
                if (next != JoinRetry.Next.RETRY) {
                    stoppedFor = failure
                    _connection.value = ConnectionState.Disconnected(lastSeen(), problem, joinFailure = failure, retrying = false)
                    return
                }
                _connection.value = ConnectionState.Disconnected(lastSeen(), problem, joinFailure = failure)
                // Removed on the camera (its screen, another phone, Forget all): every retry would
                // join the camera's Wi-Fi only to be refused. Wait for Pair again or Connect.
                if (isPairingProblem(problem)) return
                // Wi-Fi switched off during the wait: go straight to waiting for it.
                withTimeoutOrNull(backoffMs(attempt)) { link.radio.first { !it.enabled } }
            }
        } finally {
            val c = _connection.value
            if (c !is ConnectionState.NotPaired && !(c is ConnectionState.Disconnected && (c.needsPairing || !c.retrying))) {
                _connection.value = ConnectionState.Disconnected(lastSeen())
            }
        }
    }

    private fun lastSeen(): Instant? = prefs.lastSeenMs.value?.let(Instant::ofEpochMilli)

    /**
     * One link-up period: join, bind, hello, events until the link or the socket drops. Calls
     * [wasGood] at its end when it had events and had been connected for [GOOD_AFTER_S]. Reaching
     * Connected alone does not count: a camera that answers `hello` and then fails the events
     * socket would be left and joined again about once a second.
     */
    private suspend fun session(p: PairedCamera, wasGood: () -> Unit) {
        val joined = link.join(JoinSpec(p.ssid, p.bssid, p.passphrase, p.security))
        var connectedAt: Instant? = null
        var first = true
        try {
            repo.bind(LinkBinding(joined.networkHandle, p.address, p.port, p.credentials, p.deviceKey))
            _features.value = repo.hello().features
            val since = clock()
            connectedAt = since
            _connection.value = ConnectionState.Connected(joined.networkHandle, since)
            coroutineScope {
                val watcher = launch {
                    joined.lost.first { it }
                    throw LinkException(LinkException.Reason.UNAVAILABLE, tr("The camera's Wi-Fi was lost."))
                }
                streamEvents { u ->
                    onUpdate(u)
                    if (first) {
                        first = false
                        maybeSetTime(u.state)
                    }
                }
                watcher.cancel()
            }
        } finally {
            if (!first && connectedAt != null && clock().epochSecond - connectedAt.epochSecond >= GOOD_AFTER_S) wasGood()
            repo.bind(null)
            link.release(joined)
            remember()
        }
    }

    /**
     * The events stream until it ends, reopened with or without `performance=1` whenever the
     * Performance hold changes. The old socket closes before the new one opens.
     */
    private suspend fun streamEvents(each: suspend (CameraUpdate) -> Unit) {
        while (true) {
            val on = perfHolds.value > 0
            val ended = coroutineScope {
                val switch = async { perfHolds.first { (it > 0) != on }; false }
                val stream = async { repo.events(performance = on).collect { each(it) }; true }
                select { switch.onAwait { it }; stream.onAwait { it } }.also { switch.cancel(); stream.cancel() }
            }
            if (ended) return
        }
    }

    private fun onUpdate(u: CameraUpdate) {
        u.state.device?.let { if (it != _state.value?.device) _deviceAt.value = clock() }
        _state.value = u.state
        u.state.thermal?.let { t ->
            val now = clock()
            val cutoff = now.minusSeconds(3600)
            val list = _temps.value
            if (list.isEmpty() || now.epochSecond - list.last().at.epochSecond >= 10) {
                _temps.value = (list + TempSample(now, t.socC, t.batteryC)).dropWhile { it.at < cutoff }
            }
        }
        if (u is CameraUpdate.Event) _events.tryEmit(u.event)
        if (u is CameraUpdate.Performance) _performance.tryEmit(u.sample)
    }

    private suspend fun maybeSetTime(s: CameraState) {
        val now = clock()
        val offset = zone().rules.getOffset(now).totalSeconds
        val cc = runCatching { country() }.getOrNull()
        if (Feature.TIME in _features.value && TimeSyncPolicy.shouldSet(s.device, s.gps, now, offset, cc)) {
            runCatching { repo.setTime(now, offset, cc) }
                .onFailure { dtt.a800s.diag.AppLog.w("DttConnection", "Setting the camera's time failed: ${it.message}") }
        }
    }

    private fun remember() {
        val s = _state.value
        val summary = s?.let { st ->
            val rec = if (st.recording?.state == dtt.a800s.camera.RecordingState.RECORDING) "Recording" else "Not recording"
            val heat = st.thermal?.shownC?.let { " · %.0f°".format(java.util.Locale.ROOT, it) } ?: ""
            rec + heat
        }
        prefs.setLastSeen(clock().toEpochMilli(), summary)
    }

    companion object {
        /**
         * Releases that keep the link for [releaseGraceMs]: the app's screens (rotation, quick
         * switches) and Android Auto's live app, whose pipes close for a moment whenever it
         * restarts or the full app's process is replaced. Without the grace each of those
         * dropped the camera's Wi-Fi and the next pipe had to join again (seconds of
         * "Connecting to the camera…" in the car).
         */
        val GRACED = setOf(Want.UI, Want.CAR)

        /** Connected this long, with events, is a good connection: the backoff starts again after it. */
        const val GOOD_AFTER_S = 30L

        /** API §5.1: 1, 2, 4, 8 s, capped at 15 s. */
        fun backoffMs(attempt: Int): Long = when {
            attempt <= 1 -> 1_000
            attempt == 2 -> 2_000
            attempt == 3 -> 4_000
            attempt == 4 -> 8_000
            else -> 15_000
        }
    }
}
