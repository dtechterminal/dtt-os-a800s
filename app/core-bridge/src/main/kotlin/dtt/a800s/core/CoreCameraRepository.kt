package dtt.a800s.core

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.ActionResult
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ClientInfo
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ClipVerification
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.DeleteResult
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FilePage
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.FilesSummary
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.Hello
import dtt.a800s.camera.IncidentPack
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.MomentAck
import dtt.a800s.camera.NotEventResult
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingPassword
import dtt.a800s.camera.PairingSession
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.ScreenLanguage
import dtt.a800s.camera.SpeedcamStatus
import dtt.a800s.camera.SpeedcamVoiceStatus
import dtt.a800s.camera.StartPicture
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.TimeResult
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.camera.VoiceStatus
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfPreset
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.PerfResultsPage
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.IncidentZip
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.i18n.tr
import java.io.File
import java.net.InetAddress
import java.time.Instant
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.dtt_core.ClientConfig
import uniffi.dtt_core.CursorStep
import uniffi.dtt_core.DttClient
import uniffi.dtt_core.DttEventSocket
import uniffi.dtt_core.DttLiveStream
import uniffi.dtt_core.FilesQuery
import uniffi.dtt_core.ResumeCursor
import uniffi.dtt_core.Status
import uniffi.dtt_core.TransferListener
import uniffi.dtt_core.TransferProgress as CoreProgress
import uniffi.dtt_core.cursorOnMessage
import uniffi.dtt_core.publicKeyId
import uniffi.dtt_core.reconnectDelayMs
import uniffi.dtt_core.verifyIncidentFile

/**
 * The real [CameraRepository]: every call goes to the Rust `dtt-core` client (D12) through the
 * UniFFI bindings (D13). Core does the HTTP and WebSocket client, `DTT1-HMAC-SHA256` signing with
 * retry-once (API §4), SPAKE2 pairing and the bundle (§3), unpairing (§4.4), the events socket
 * (§5) and its history, still and thumbnail ETags (§6, §8.3), the live framing (§7),
 * Range/If-Range downloads with progress (§8.4), a clip's fragment index (§8.8), delete, GPS logs,
 * moments, Not an event and incident manifests (§8, §9), settings, actions and time (§10) and
 * resumable update uploads (§11).
 *
 * Threading: the core client blocks, so every call runs on [io] and streams are exposed as Flows.
 * The events socket and live view read on [io]; when the collector goes away, `disconnect()` wakes
 * the blocked read at once (core/README.md, "Streams, cancelling and progress"). Opening a stream
 * ([opening]) and the calls that only read ([read]) let a cancelled caller go at once too, so a
 * timeout around them holds; a call that changes something on the camera is always waited for,
 * since giving up on it would report a failure for something the camera then does.
 *
 * Network: [bind] passes `Network.getNetworkHandle()` from the connection layer as
 * `ClientConfig.networkHandle`; core binds every socket (HTTP, the events WebSocket, live view)
 * to the app-only Wi-Fi with `android_setsocknetwork` before connecting. With a handle the host
 * must be an IP literal (192.168.1.1 on the hotspot); [bind] rejects anything else.
 *
 * Downloads to a [FileSink] keep the file's ETag in `.<name>.etag` next to it, so a later
 * download resumes with `Range` + `If-Range`, and a file that is already complete is recognised
 * without a transfer ([ResumeTags]).
 *
 * Not offered by this repository (no screen uses them): home Wi-Fi (`network/home`) and the
 * `moments` list. [hello] hides `moments`; `network` stays visible because *Forget all* rotates
 * the hotspot passphrase with it.
 */
class CoreCameraRepository(
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val connectTimeoutMs: Long = 5_000,
    /** Above 30 s: the camera may pause a download for that long (§8.4). Also the events read timeout. */
    private val ioTimeoutMs: Long = 40_000,
    /** Where downloads to a non-file sink, Incident pack clips and update packages are staged (the app's cache dir). */
    private val scratchDir: File = File(System.getProperty("java.io.tmpdir") ?: "."),
    /** How long [uploadUpdate] waits for the camera to check a received package's signature. */
    private val verifyTimeoutMs: Long = 120_000,
    private val clock: () -> Instant = Instant::now,
) : CameraRepository {

    @Volatile private var client: DttClient? = null
    @Volatile private var deviceKey: ByteArray? = null
    @Volatile private var schema: List<SettingSpec> = emptyList()

    /** The client whose events socket has opened once: later opens on that link are retried ([events]). */
    @Volatile private var eventsOpened: DttClient? = null

    /** What the camera on this client's link offers, from its last [hello] ([clipIndex]). */
    @Volatile private var offers: Pair<DttClient, Set<Feature>>? = null

    /** Tests give stand-ins for core's client and its backoff, which need the native library. */
    internal var newClient: (ClientConfig) -> DttClient = ::DttClient
    internal var retryDelayMs: (failures: Int) -> Long = { reconnectDelayMs(it.toUInt()).toLong() }

    override fun bind(link: LinkBinding?) {
        val next = link?.let { l ->
            requireIpLiteral(l.address)
            val config = ClientConfig(
                host = l.address,
                port = l.port.toUShort(),
                // 0 is NETWORK_UNSPECIFIED, never a real link's handle: no binding (host smoke tests).
                networkHandle = l.networkHandle.takeIf { it != 0L }?.toULong(),
                connectTimeoutMs = connectTimeoutMs.toULong(),
                ioTimeoutMs = ioTimeoutMs.toULong(),
            )
            // Creating the client validates the config; no I/O happens until the first call.
            try {
                newClient(config).also { c -> l.credentials?.let { c.setCredentials(it.kid, it.apiKey) } }
            } catch (e: Exception) {
                throw CoreMapping.error(e)
            }
        }
        val old = synchronized(this) {
            deviceKey = link?.deviceKey
            eventsOpened = null
            offers = null
            client.also { client = next }
        }
        // The new link owes nothing to the old one's calls; whoever waited for them goes on.
        val before = left
        left = Left()
        before.letGo()
        old?.close() // UniFFI frees the Rust object once in-flight calls have returned
    }

    private fun requireIpLiteral(host: String) {
        val literal = host.matches(Regex("""\d{1,3}(\.\d{1,3}){3}""")) || (host.contains(':') && runCatching { InetAddress.getByName(host) }.isSuccess)
        if (!literal) throw CameraApiException(ErrorCodes.INVALID_VALUE, "Camera address must be an IP literal on the bound network, not '$host'")
    }

    /** One blocking core call on this thread, mapping every core failure to [CameraApiException]. */
    private fun <T> onClient(block: (DttClient) -> T): T {
        val c = client ?: throw CameraApiException(ErrorCodes.NOT_CONNECTED, tr("No camera link"))
        return try {
            block(c)
        } catch (e: Exception) {
            throw CoreMapping.error(e)
        }
    }

    /** Runs one blocking core call on [io]. A cancelled caller waits until it has returned. */
    private suspend fun <T> call(block: (DttClient) -> T): T = withContext(io) { onClient(block) }

    /** Calls a caller may leave behind run here: they end by core's own timeouts, not with the caller. */
    private val own = CoroutineScope(SupervisorJob() + io)

    /** Calls on one link that still run although their caller has gone, by kind. */
    private class Left {
        val reads = MutableStateFlow(0)
        val lives = MutableStateFlow(0)
        val events = MutableStateFlow(0)

        /** Nobody waits for these any more. */
        fun letGo() = listOf(reads, lives, events).forEach { it.value = Int.MIN_VALUE / 2 }
    }

    @Volatile private var left = Left()

    /**
     * A blocking call that only reads. A cancelled caller goes at once and the call ends by itself
     * (5 s to connect, [ioTimeoutMs] per read). While [maxLeft] calls are left behind like that, the
     * next one waits (and can still be cancelled), so a stalled link never collects threads.
     */
    private suspend fun <T> read(maxLeft: Int = MAX_LEFT, block: (DttClient) -> T): T {
        val left = left.reads
        left.first { it < maxLeft }
        val d = own.async { runCatching { onClient(block) } }
        return try {
            d.await()
        } catch (e: CancellationException) {
            left.update { it + 1 }
            d.invokeOnCompletion { left.update { it - 1 } }
            throw e
        }.getOrThrow()
    }

    /**
     * Opens a stream. If the caller is cancelled meanwhile it goes at once, and the stream is
     * dropped the moment it arrives: left alone, it would keep the camera's viewer slot (or its
     * events socket) until the garbage collector closed it.
     *
     * While one of its kind ([left]) is left behind like that, the next open waits (and can still
     * be cancelled): a camera that answers late would give its two viewer slots to the streams
     * nobody wants and refuse the one that is shown.
     */
    private suspend fun <T> opening(left: MutableStateFlow<Int>, drop: (T) -> Unit, open: (DttClient) -> T): T {
        left.first { it < 1 }
        val d = own.async { runCatching { onClient(open) } }
        return try {
            d.await()
        } catch (e: CancellationException) {
            left.update { it + 1 }
            own.launch {
                try {
                    d.await().onSuccess(drop)
                } finally {
                    left.update { it - 1 }
                }
            }
            throw e
        }.getOrThrow()
    }

    private fun drop(s: DttEventSocket) { s.disconnect(); s.close() }
    private fun drop(s: DttLiveStream) { s.disconnect(); s.close() }

    /**
     * One blocking stream read on [io]. If the caller is cancelled meanwhile, [disconnect] wakes the
     * read at once (it returns `null` or `Closed`), so cancelling never waits for the next message.
     */
    private suspend fun <T> blockingRead(disconnect: () -> Unit, read: () -> T): T = coroutineScope {
        val r = async(io) { runCatching(read) }
        val result = try {
            r.await()
        } catch (e: CancellationException) {
            disconnect()
            throw e
        }
        result.getOrElse { throw CoreMapping.error(it) }
    }

    // ---- hello and pairing (API §3, §4) ----

    override suspend fun hello(): Hello = call { c -> CoreMapping.hello(c.hello()).also { offers = c to it.features } }.let { h ->
        // Incident packs are verified with the device key from pairing; without it, hide them.
        if (deviceKey == null) h.copy(features = h.features - Feature.INCIDENT) else h
    }

    /**
     * Core runs `pair/start` and `pair/finish` in one call; this only records the password. With
     * a QR payload core also checks that the camera is the one in the QR code and that the bundle
     * names the same SSID and BSSID.
     */
    override suspend fun pairStart(clientName: String, password: PairingPassword): PairingSession =
        PairingSession(sessionId = "core", expiresInS = 30, handle = PendingPair(password, clientName))

    override suspend fun pairFinish(session: PairingSession): PairingBundle {
        val p = session.handle as? PendingPair ?: throw CameraApiException("session_expired", tr("Unknown pairing session"))
        return call {
            CoreMapping.bundle(
                when (val pw = p.password) {
                    is PairingPassword.Qr -> it.pairQr(pw.payload, p.clientName, "phone")
                    is PairingPassword.Code -> it.pair(pw.code, p.clientName, "phone")
                },
            )
        }
    }

    /**
     * Signed `pair/confirm` with the key from [pairFinish]; call only after the BSSID check. Core
     * keeps the pending key for the next call until the camera approves.
     */
    override suspend fun pairConfirm(bundle: PairingBundle): Confirmation = call { CoreMapping.confirmation(it.confirmPairing()) }

    /** `DELETE /api/v1/clients/{own kid}`; core then forgets the key. Unknown keys count as unpaired. */
    override suspend fun unpair() = call { it.unpair() }

    override suspend fun clients(): List<ClientInfo> = call { c -> c.clients().map(CoreMapping::client) }

    override suspend fun revokeClient(kid: String) = call { it.revokeClient(kid) }

    // ---- voice (API §10.6) ----

    override suspend fun voice(): VoiceStatus = call { CoreMapping.voice(it.voiceStatus()) }

    override suspend fun installVoice(pack: ByteArray): VoiceStatus = call { CoreMapping.voice(it.voiceInstall(pack)) }

    override suspend fun resetVoice(): VoiceStatus = call { CoreMapping.voice(it.voiceReset()) }

    // ---- start picture (API §10.7) ----

    override suspend fun startPicture(): StartPicture = call { StartPicture(it.startPicture().id) }

    override suspend fun setStartPicture(file: ByteArray): StartPicture = call { StartPicture(it.startPictureSet(file).id) }

    override suspend fun resetStartPicture(): StartPicture = call { StartPicture(it.startPictureReset().id) }

    // ---- the camera screen's language (API §10.8) ----

    override suspend fun screenLanguage(): ScreenLanguage = call { screenLanguage(it.screenLanguage()) }

    override suspend fun setScreenLanguage(pack: ByteArray): ScreenLanguage = call { screenLanguage(it.screenLanguageSet(pack)) }

    private fun screenLanguage(s: uniffi.dtt_core.ScreenLanguage) = ScreenLanguage(s.styles, s.language, s.id, s.missing.toInt())

    // ---- maps and the route (feature nav, API §20) ----

    override suspend fun navStatus(): dtt.a800s.camera.nav.NavStatus = call { CoreNav.status(it.navStatus()) }

    override fun navSendPack(file: File, onSent: (dtt.a800s.camera.nav.NavSent) -> Unit): Flow<TransferProgress> = channelFlow {
        val producer = coroutineContext.job
        val size = file.length()
        val listener = object : TransferListener {
            override fun onProgress(progress: CoreProgress): Boolean {
                trySend(TransferProgress(progress.bytesDone.toLong(), progress.totalBytes?.toLong() ?: size))
                return producer.isActive
            }
        }
        // The call also waits while the camera reads the pack back (up to three minutes).
        val out = call { it.navUploadPackFile(file.absolutePath, listener) }
        ensureActive()
        if (out.cancelled) throw CameraApiException("cancelled", tr("The upload was stopped"))
        onSent(dtt.a800s.camera.nav.NavSent(out.id, out.installed, out.error))
        send(TransferProgress(out.receivedBytes.toLong(), out.sizeBytes.toLong(), done = true))
    }.buffer(Channel.CONFLATED)

    override suspend fun navRemovePack(id: String): dtt.a800s.camera.nav.NavStatus = call { CoreNav.status(it.navRemovePack(id)) }

    override suspend fun navSetRoute(route: ByteArray): dtt.a800s.camera.nav.NavStatus = call { CoreNav.status(it.navSetRoute(route)) }

    override suspend fun navClearRoute(): dtt.a800s.camera.nav.NavStatus = call { CoreNav.status(it.navClearRoute()) }
    override suspend fun navRemoveAddon(): dtt.a800s.camera.nav.NavStatus = call { CoreNav.status(it.navRemoveAddon()) }

    // ---- speed cameras (feature speedcams) ----

    override suspend fun speedcams(): SpeedcamStatus? = call { c -> c.speedcamsStatus()?.let(CoreMapping::speedcams) }

    override suspend fun putSpeedcams(gzippedDoc: ByteArray): SpeedcamStatus = call { CoreMapping.speedcams(it.speedcamsPut(gzippedDoc)) }

    override suspend fun speedcamVoice(): SpeedcamVoiceStatus = call { CoreMapping.speedcamVoice(it.speedcamsVoiceStatus()) }

    override suspend fun installSpeedcamVoice(pack: ByteArray): SpeedcamVoiceStatus = call { CoreMapping.speedcamVoice(it.speedcamsVoiceInstall(pack)) }

    override suspend fun rotateHotspotPassphrase(): String = call { it.rotateHotspotPassphrase().passphrase }

    private class PendingPair(val password: PairingPassword, val clientName: String)

    // ---- events (API §5) ----

    /**
     * One flow for as long as the camera can be reached: a dropped, timed out or refused socket is
     * opened again. Only the first open on a link fails directly, so a camera without events is
     * known at once; a flow collected again on the same link (the Performance hold) retries its
     * open like any other.
     */
    override fun events(performance: Boolean): Flow<CameraUpdate> = flow {
        var cursor = ResumeCursor(null, null)
        var status: Status? = null
        var failures = 0
        while (true) {
            val resume = cursor.takeIf { c -> c.stream != null }
            var socket: DttEventSocket? = null
            var reconnectNow = false
            val on = client
            try {
                val s = opening(left.events, ::drop) { if (performance) it.openEventsPerformance(resume) else it.openEvents(resume) }
                socket = s
                eventsOpened = on
                while (!reconnectNow) {
                    val m = blockingRead(s::disconnect) { s.nextMessage() } // heartbeats every 15 s
                    failures = 0
                    val step = cursorOnMessage(cursor, m)
                    cursor = step.cursor
                    when (val st = step.step) {
                        is CursorStep.Heartbeat -> if (st.behind) reconnectNow = true
                        CursorStep.Gap -> reconnectNow = true
                        else -> {
                            val (next, update) = CoreMapping.onMessage(st, m, status, clock)
                            status = next
                            update?.let { emit(it) }
                        }
                    }
                }
            } catch (e: CameraApiException) {
                // Closed, timed out or not opened: again with resume, 1, 2, 4, 8, 15 s (§5.1). A
                // revoked key (4002) ends the stream. If the Wi-Fi itself is gone, the connection
                // layer tears the whole session down.
                if (e.code != ErrorCodes.NOT_CONNECTED || failures >= 5 || eventsOpened !== on) throw e
                delay(retryDelayMs(failures))
                failures++
            } finally {
                // disconnect() may send a close frame (up to 1 s): off the collector's thread.
                socket?.let { withContext(NonCancellable + io) { drop(it) } }
            }
        }
    }

    override suspend fun status(): CameraState = read { CoreMapping.state(it.status()) }

    // ---- performance (API §17) ----

    override suspend fun diagnostics(boots: Int?): ByteArray = call { it.diagnostics(boots?.toUInt()) }

    override suspend fun performance(): PerfState = call { CorePerfMapping.section(it.performance()) }

    override suspend fun performancePresets(): List<PerfPreset> = call { c -> c.performancePresets().map(CorePerfMapping::preset) }

    override suspend fun setPerformanceTest(setup: TestSetup): TestSetup =
        call { CorePerfMapping.test(it.setPerformanceTest(CorePerfMapping.test(setup))) }

    override suspend fun performanceArm(setup: TestSetup?) = call { it.performanceArm(setup?.let(CorePerfMapping::test)) }

    override suspend fun performanceCancel() = call { it.performanceCancel() }

    override suspend fun performanceSpeedReset() = call { it.performanceSpeedReset() }

    override suspend fun setPerformanceGpsMode(mode: String) = call { it.setPerformanceGpsMode(mode) }

    override suspend fun lapLineSet(line: LapLine?, widthM: Double?): LapLine =
        call { CorePerfMapping.line(it.lapLineSet(line?.let(CorePerfMapping::line), widthM)) }

    override suspend fun lapLineClear() = call { it.lapLineClear() }

    override suspend fun lapStart() = call { it.lapStart() }

    override suspend fun lapStop(): String? = call { it.lapStop() }

    override suspend fun lapReferenceSet(resultId: String, lap: Int?) = call { it.lapReferenceSet(resultId, lap?.toUInt()) }

    override suspend fun lapReferenceClear() = call { it.lapReferenceClear() }

    override suspend fun performanceResults(limit: Int, cursor: String?): PerfResultsPage =
        call { CorePerfMapping.page(it.performanceResults(limit.coerceIn(1, 200).toUInt(), cursor)) }

    override suspend fun performanceResult(id: String, maxPoints: Int): PerfResultDetail =
        call { CorePerfMapping.detail(it.performanceResult(id, maxPoints.coerceAtLeast(2).toUInt())) }

    override suspend fun deletePerformanceResult(id: String) = call { it.deletePerformanceResult(id) }

    override suspend fun exportPerformanceResult(id: String, format: PerfExport): String = call { it.exportPerformanceResult(id, format.wire) }

    /** `GET /api/v1/events/history`, paged oldest first by the camera; returns the newest [limit] after [afterId]. */
    override suspend fun eventHistory(afterId: Long?, limit: Int): List<CameraEvent> = call { c ->
        val out = ArrayDeque<CameraEvent>()
        var after = afterId?.toULong()
        var pages = 0
        while (pages++ < MAX_HISTORY_PAGES) {
            val page = c.eventsHistory(after, HISTORY_PAGE.toUInt())
            for (e in page.items) {
                out.addLast(CoreMapping.history(e))
                if (out.size > limit) out.removeFirst()
            }
            if (page.items.isEmpty()) break
            after = page.nextCursor?.toULongOrNull() ?: break
        }
        out.toList()
    }

    // ---- still and live (API §6, §7) ----

    override suspend fun still(camera: CameraSide, size: StillSize, ifNoneMatch: String?): Still = read { c ->
        val s = c.still(CoreMapping.side(camera), size == StillSize.LARGE, ifNoneMatch)
        if (s == null) {
            Still.NotModified(PictureRules.DEFAULT_REFRESH_S)
        } else {
            Still.Frame(s.jpeg, s.etag.orEmpty(), CoreMapping.instant(s.capturedAt) ?: clock(), s.refreshS.toInt())
        }
    }

    /**
     * `Meta`, `Init`, then fragments, as core reads them from the framed HTTP body. Ends after a
     * [LiveFrame.End] (`Stopped`) or when the camera closes the stream. Cancelling the collection
     * disconnects at once and frees the camera's viewer slot.
     */
    override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
        val stream = opening(left.lives, ::drop) { it.openLive(CoreMapping.side(camera)) }
        try {
            while (true) {
                val m = blockingRead(stream::disconnect) { stream.nextMessage() } ?: break
                val f = CoreMapping.liveFrame(m)
                emit(f)
                if (f is LiveFrame.End) break
            }
        } finally {
            withContext(NonCancellable + io) { drop(stream) }
        }
    }

    // ---- files (API §8) ----

    override suspend fun files(query: FileQuery): FilePage = read {
        CoreMapping.page(it.files(FilesQuery(query.category?.wire, query.camera?.wire ?: "all", query.limit.toUInt(), query.cursor)))
    }

    override suspend fun filesSummary(): List<FilesSummary> = call { CoreMapping.summary(it.filesSummary()) }

    /** null when the camera has no thumbnail for the file (`no_thumbnail`), no such file, or no `thumbs` feature. */
    override suspend fun thumbnail(path: String): ByteArray? = try {
        read { it.thumbnail(path, null) }?.jpeg
    } catch (e: CameraApiException) {
        if (e.code in NO_THUMB_CODES) null else throw e
    }

    /**
     * `downloadToFileWithProgress`: reports at most every 100 ms (conflated for the collector).
     * The ETag of the first report is written to `.<name>.etag` next to a [FileSink] file; a later
     * call with [resumeFrom] > 0 resumes with `If-Range` against it, and starts over when there is
     * none (a resume without `If-Range` could splice two versions of a file).
     */
    override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> = channelFlow {
        val target = (sink as? FileSink)?.file
        val dest = target ?: withContext(io) { File.createTempFile("dtt-dl", ".part", scratchDir) }
        try {
            val ifRange = if (target != null && resumeFrom > 0) withContext(io) { ResumeTags.read(target).takeIf { target.length() > 0 } } else null
            var stored = ifRange
            val producer = coroutineContext.job
            val listener = object : TransferListener {
                override fun onProgress(progress: CoreProgress): Boolean {
                    if (target != null && progress.etag != stored) {
                        ResumeTags.write(target, progress.etag)
                        stored = progress.etag
                    }
                    trySend(TransferProgress(progress.bytesDone.toLong(), progress.totalBytes?.toLong(), etag = progress.etag))
                    return producer.isActive // false stops the transfer at the next report; the bytes stay
                }
            }
            val out = call { it.downloadToFileWithProgress(path, dest.absolutePath, ifRange != null, ifRange, listener) }
            ensureActive()
            if (out.cancelled) throw CameraApiException("cancelled", tr("The download was stopped"))
            if (target == null) withContext(io) { sink.open(append = false).use { o -> dest.inputStream().use { it.copyTo(o) } } }
            val info = out.info
            val bytes = info.start.toLong() + info.bytesWritten.toLong()
            send(TransferProgress(bytes, info.totalSize?.toLong() ?: bytes, done = true, etag = info.etag ?: stored))
        } finally {
            if (target == null) withContext(NonCancellable + io) { dest.delete() }
        }
    }.buffer(Channel.CONFLATED)

    override suspend fun clipIndex(path: String): ClipIndex? = try {
        read { c ->
            val offered = offers?.takeIf { it.first === c }?.second ?: CoreMapping.hello(c.hello()).features
            if (Feature.CLIP_INDEX in offered) CoreMapping.clipIndex(c.clipIndex(path)) else null
        }
    } catch (e: CameraApiException) {
        if (e.code == ErrorCodes.NOT_FRAGMENTED) null else throw e
    }

    /**
     * `downloadRangeToFile`: core writes each byte at its own offset and reports at most every
     * 100 ms (conflated for the collector) what is in the file. A file that has changed on the
     * camera is 412 `file_changed`.
     *
     * A cancelled collector goes at once ([read]), so a seek does not wait for the range it left.
     * That one closes its connection within 100 ms, also when nothing arrives, or when the
     * connection it is still making is there; what it writes until then are the same bytes at the
     * same place. A new link ends it too: the old one would only time out, after [ioTimeoutMs].
     */
    override fun downloadRange(path: String, file: File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = channelFlow {
        val collector = coroutineContext.job
        val out = read { c ->
            var gone = false
            val listener = object : TransferListener {
                override fun onProgress(progress: CoreProgress): Boolean {
                    val at = progress.bytesDone.toLong()
                    // Core also reports while it waits for the camera: that is no progress.
                    if (at > start) trySend(TransferProgress(at, progress.totalBytes?.toLong(), etag = progress.etag))
                    if (client !== c) gone = true
                    return collector.isActive && !gone
                }
            }
            c.downloadRangeToFile(path, file.absolutePath, start.toULong(), end?.toULong(), etag, listener).also {
                if (gone) throw CameraApiException(ErrorCodes.NOT_CONNECTED, tr("The camera link was closed"))
            }
        }
        send(TransferProgress(out.start.toLong() + out.bytesWritten.toLong(), out.totalSize?.toLong(), done = true, etag = out.etag))
    }.buffer(Channel.CONFLATED)

    override suspend fun delete(paths: List<String>, ids: List<String>, includeProtected: Boolean): DeleteResult =
        call { CoreMapping.deleted(it.deleteFiles(paths, ids, includeProtected)) }

    override suspend fun gpsLogs(): List<GpsLog> = read { c -> c.gpsLogs().map(CoreMapping::gpsLog) }

    /**
     * Core downloads the raw log and parses it on the phone with the v1 line rules (every column).
     * A long drive's log is tens of MB: never a second one next to one that was left behind.
     */
    override suspend fun gpsTrack(name: String): List<GpsLines.Line.Point> = read(maxLeft = 1) { c -> c.gpsLog(name).map(CoreMapping::gpsPoint) }

    // ---- UI-8 (API §9) ----

    override suspend fun markMoment(at: Instant?, preS: Int, postS: Int): MomentAck = call {
        val m = it.mark(at?.epochSecond, preS.toUInt(), postS.toUInt())
        MomentAck(m.momentId.toLong(), m.clipIdsPending)
    }

    override suspend fun notAnEvent(clipIds: List<String>): NotEventResult = call { CoreMapping.notEvent(it.notEvent(clipIds)) }

    /**
     * Downloads every file of the clips and its signed manifest, checks each with
     * `verifyIncidentFile` and the device key from pairing, and writes the ZIP only when all pass
     * ([IncidentZip]: STORED entries, index with SHA-256s). Staged in [scratchDir], removed after.
     */
    override suspend fun buildIncidentPack(clipIds: List<String>, sink: ByteSink): IncidentPack {
        val key = deviceKey ?: throw CameraApiException(ErrorCodes.NOT_SUPPORTED, tr("No device key from pairing to verify the clips with"))
        val clips = clipIds.map { id -> findClip(id) ?: throw CameraApiException(ErrorCodes.NOT_FOUND, tr("No clip {0}.", id), 404) }
        if (clips.any { !it.hashed }) throw CameraApiException(ErrorCodes.NOT_HASHED, tr("Only event and marked clips carry proof."), 404)
        val work = withContext(io) { File(scratchDir, "incident-${System.nanoTime()}").apply { mkdirs() } }
        try {
            val entries = mutableListOf<IncidentZip.Entry>()
            val verifications = mutableListOf<ClipVerification>()
            for (c in clips) for (f in c.files) {
                val local = File(work, f.name)
                call { it.downloadToFile(f.path, local.absolutePath, false, null) }
                val m = call { it.manifest(f.path) }
                val v = call { verifyIncidentFile(m.manifest, m.signature, key, local.absolutePath) }
                verifications += CoreMapping.verification(f.path, v)
                entries += IncidentZip.Entry.file(f.name, local)
                entries += IncidentZip.Entry.bytes("${f.name}.manifest.json", m.manifest)
                entries += IncidentZip.Entry.bytes("${f.name}.manifest.sig", m.signature)
            }
            if (!verifications.all { it.ok }) return IncidentPack(IncidentZip.FORMAT, emptyList(), verifications, 0)
            val cameraId = call { it.hello().cameraId }
            val info = IncidentZip.Info(cameraId, call { publicKeyId(key) }, clock())
            val written = withContext(io) {
                try {
                    IncidentZip.write(sink.open(append = false), info, entries)
                } catch (e: java.io.IOException) {
                    throw CoreMapping.error(e)
                }
            }
            return IncidentPack(IncidentZip.FORMAT, written.names, verifications, written.sizeBytes)
        } finally {
            withContext(NonCancellable + io) { work.deleteRecursively() }
        }
    }

    /** The clip with this id (`<Category>/<base>`), paging through its category. */
    private suspend fun findClip(id: String): Clip? {
        val category = ClipCategory.fromWire(id.substringBefore('/')) ?: return null
        var cursor: String? = null
        do {
            val page = files(FileQuery(category = category, limit = 200, cursor = cursor))
            page.items.firstOrNull { it.id == id }?.let { return it }
            cursor = page.nextCursor
        } while (cursor != null)
        return null
    }

    // ---- settings, actions, time (API §10) ----

    override suspend fun settings(): SettingsDoc = call { CoreMapping.settings(it.settingsJson()) }.also { schema = it.schema }

    override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
        if (schema.isEmpty()) settings()
        val body = CoreMapping.settingsPatch(values, schema)
        return call { CoreMapping.applied(it.patchSettingsJson(body)) }
    }

    /** The screens ask before `format_sd` and `factory_reset`, so those go with `confirm`. */
    override suspend fun action(action: CameraAction): ActionResult = call {
        val r = it.action(CoreMapping.action(action), action.needsConfirm)
        ActionResult(r.rotated, r.homeCleared)
    }

    override suspend fun setTime(utc: Instant, utcOffsetS: Int, country: String?): TimeResult = call {
        // API §1: whole seconds; Instant.toString() would add the phone clock's fraction.
        val t = it.setTime(utc.truncatedTo(java.time.temporal.ChronoUnit.SECONDS).toString(), utcOffsetS.toLong(), "phone", country)
        TimeResult(CoreMapping.instant(t.time) ?: utc, t.epoch)
    }

    // ---- updates (API §11) ----

    override suspend fun updateStatus(): UpdateStatus = call { CoreMapping.update(it.updateStatus()) }

    /**
     * Stages the package in [scratchDir] (kept until the camera has verified it, so a retry resumes
     * without copying again), uploads it in 4 MiB chunks from where the camera left off, then waits
     * for the camera to verify the release signature. Ends with `done`, or throws the camera's code.
     */
    override fun uploadUpdate(pkg: UpdatePackage): Flow<TransferProgress> = channelFlow {
        // A package already on the phone's storage (the app's update download) is uploaded from
        // there; anything else is staged in the scratch dir first.
        val own = pkg.file?.takeIf { it.isFile && it.length() == pkg.sizeBytes }
        val staged = own ?: File(scratchDir, "update-${pkg.sha256.filter { it.isLetterOrDigit() }.take(64)}.bin")
        withContext(io) {
            if (own == null && !(staged.isFile && staged.length() == pkg.sizeBytes)) {
                try {
                    pkg.bytes().use { input -> staged.outputStream().use { input.copyTo(it) } }
                } catch (e: java.io.IOException) {
                    throw CoreMapping.error(e)
                }
            }
        }
        val producer = coroutineContext.job
        val listener = object : TransferListener {
            override fun onProgress(progress: CoreProgress): Boolean {
                trySend(TransferProgress(progress.bytesDone.toLong(), progress.totalBytes?.toLong() ?: pkg.sizeBytes))
                return producer.isActive
            }
        }
        val out = call { if (pkg.addon) it.uploadAddonFile(staged.absolutePath, listener) else it.uploadUpdateFile(staged.absolutePath, listener) }
        ensureActive()
        if (out.cancelled) throw CameraApiException("cancelled", tr("The upload was stopped"))
        if (!out.sha256.equals(pkg.sha256, ignoreCase = true)) {
            throw CameraApiException("bad_hash", tr("The package on the phone does not match its SHA-256"))
        }
        val deadline = System.nanoTime() + verifyTimeoutMs * 1_000_000
        while (true) {
            val st = updateStatus()
            if (st.state == UpdateState.VERIFIED && (st.stagedSha256 == null || st.stagedSha256.equals(out.sha256, ignoreCase = true))) break
            if (st.state == UpdateState.FAILED) throw CameraApiException(st.code ?: "update_failed", tr("The camera refused the package"))
            if (System.nanoTime() > deadline) throw CameraApiException("timeout", tr("The camera did not finish checking the package"))
            delay(1_000)
        }
        if (own == null) withContext(io) { staged.delete() }
        send(TransferProgress(out.receivedBytes.toLong(), out.sizeBytes.toLong(), done = true))
    }.buffer(Channel.CONFLATED)

    override suspend fun installUpdate(sha256: String) = call { it.installUpdate(sha256) }

    private companion object {
        /** [read] calls left behind by their callers before the next one waits. */
        const val MAX_LEFT = 4
        const val HISTORY_PAGE = 200 // the camera's maximum (§5.4)
        const val MAX_HISTORY_PAGES = 10 // the camera keeps 500 events
        val NO_THUMB_CODES = setOf(ErrorCodes.NO_THUMBNAIL, ErrorCodes.NOT_FOUND, ErrorCodes.NOT_SUPPORTED)
    }
}

/**
 * The ETag of a downloaded or partial file, kept next to it as `.<name>.etag` (§8.4): a later
 * download resumes with `Range` + `If-Range` against it, and a complete file is recognised by a
 * `HEAD` instead of a transfer. Best effort: failing to store it only costs a restart later.
 */
internal object ResumeTags {
    fun fileFor(dest: File): File = File(dest.absoluteFile.parentFile, ".${dest.name}.etag")

    fun read(dest: File): String? = runCatching { fileFor(dest).takeIf { it.isFile }?.readText()?.trim() }.getOrNull()?.takeIf { it.isNotEmpty() }

    /** Stores [etag], or removes the tag when the file has none (a growing file cannot be resumed safely). */
    fun write(dest: File, etag: String?) {
        val f = fileFor(dest)
        runCatching {
            if (etag == null) {
                f.delete()
            } else {
                val tmp = File(f.parentFile, f.name + ".tmp")
                tmp.writeText(etag)
                if (!tmp.renameTo(f)) {
                    f.delete()
                    tmp.renameTo(f)
                }
            }
        }
    }
}
