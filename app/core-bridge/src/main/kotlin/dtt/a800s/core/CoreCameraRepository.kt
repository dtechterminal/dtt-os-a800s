package dtt.a800s.core

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.DeleteResult
import dtt.a800s.camera.ErrorCodes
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
import dtt.a800s.camera.PairingSession
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.TimeResult
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.camera.logic.PictureRules
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.withContext
import uniffi.dtt_core.ClientConfig
import uniffi.dtt_core.CursorStep
import uniffi.dtt_core.DttClient
import uniffi.dtt_core.DttEventSocket
import uniffi.dtt_core.DttException
import uniffi.dtt_core.FilesQuery
import uniffi.dtt_core.MessageType
import uniffi.dtt_core.ResumeCursor
import uniffi.dtt_core.Status
import uniffi.dtt_core.cursorOnMessage
import uniffi.dtt_core.reconnectDelayMs
import java.io.File
import java.net.InetAddress
import java.time.Instant

/**
 * The real [CameraRepository]: every call goes to the Rust `dtt-core` client (D12) through the
 * UniFFI bindings (D13). Core does the HTTP and WebSocket client, `DTT1-HMAC-SHA256` signing with
 * retry-once (API §4), SPAKE2 pairing and the bundle (§3), still ETags (§6), Range/If-Range
 * downloads (§8.4), moments (§9.1), settings (§10.1) and time (§10.3).
 *
 * Threading: the core client blocks, so every call runs on [io] and streams are exposed as Flows.
 *
 * Network: [bind] passes `Network.getNetworkHandle()` from the connection layer as
 * `ClientConfig.networkHandle`; core binds every socket (HTTP and the events WebSocket) to the
 * app-only Wi-Fi with `android_setsocknetwork` before connecting. With a handle the host must be
 * an IP literal (192.168.1.1 on the hotspot); [bind] rejects anything else.
 *
 * Not in the dtt-core client yet, so they answer `not_supported` and [hello] leaves their
 * feature flags out (screens hide them): live (§7), event history, files summary, thumbnails,
 * delete, GPS logs, Not an event, Incident packs, actions and updates.
 */
class CoreCameraRepository(
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val connectTimeoutMs: Long = 5_000,
    /** Above 30 s: the camera may pause a download for that long (§8.4). Also the events read timeout. */
    private val ioTimeoutMs: Long = 40_000,
    /** Where downloads to a non-file sink are staged (the app's cache dir). */
    private val scratchDir: File = File(System.getProperty("java.io.tmpdir") ?: "."),
) : CameraRepository {

    @Volatile private var client: DttClient? = null
    @Volatile private var schema: List<SettingSpec> = emptyList()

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
                DttClient(config).also { c -> l.credentials?.let { c.setCredentials(it.kid, it.apiKey) } }
            } catch (e: DttException) {
                throw CoreMapping.error(e)
            }
        }
        val old = synchronized(this) { client.also { client = next } }
        old?.close() // UniFFI frees the Rust object once in-flight calls have returned
    }

    private fun requireIpLiteral(host: String) {
        val literal = host.matches(Regex("""\d{1,3}(\.\d{1,3}){3}""")) || (host.contains(':') && runCatching { InetAddress.getByName(host) }.isSuccess)
        if (!literal) throw CameraApiException(ErrorCodes.INVALID_VALUE, "Camera address must be an IP literal on the bound network, not '$host'")
    }

    /** Runs one blocking core call on [io], mapping core errors to [CameraApiException]. */
    private suspend fun <T> call(block: (DttClient) -> T): T = withContext(io) {
        val c = client ?: throw CameraApiException(ErrorCodes.NOT_CONNECTED, "No camera link")
        try {
            block(c)
        } catch (e: DttException) {
            throw CoreMapping.error(e)
        }
    }

    private fun unsupported(what: String): Nothing =
        throw CameraApiException(ErrorCodes.NOT_SUPPORTED, "$what is not in the dtt-core client yet", 501)

    // ---- hello and pairing (API §3, §4.1) ----

    override suspend fun hello(): Hello = call { CoreMapping.hello(it.hello()) }

    /** Core runs `pair/start` and `pair/finish` in one call; this only records the code. */
    override suspend fun pairStart(clientName: String, code: String): PairingSession =
        PairingSession(sessionId = "core", expiresInS = 30, handle = PendingPair(code, clientName))

    override suspend fun pairFinish(session: PairingSession): PairingBundle {
        val p = session.handle as? PendingPair ?: throw CameraApiException("session_expired", "Unknown pairing session")
        return call { CoreMapping.bundle(it.pair(p.code, p.clientName, "phone")) }
    }

    /** Signed `pair/confirm` with the key from [pairFinish]; call only after the BSSID check. */
    override suspend fun pairConfirm(bundle: PairingBundle) = call { it.confirmPairing() }

    private class PendingPair(val code: String, val clientName: String)

    // ---- events (API §5) ----

    override fun events(): Flow<CameraUpdate> = flow {
        var cursor = ResumeCursor(null, null)
        var status: Status? = null
        var failures = 0
        while (true) {
            val socket: DttEventSocket = call { it.openEvents(cursor.takeIf { c -> c.stream != null }) }
            var reconnectNow = false
            try {
                while (!reconnectNow) {
                    val m = try {
                        socket.nextMessage() // blocks; heartbeats arrive every 15 s
                    } catch (e: DttException) {
                        throw CoreMapping.error(e)
                    }
                    currentCoroutineContext().ensureActive()
                    failures = 0
                    val step = cursorOnMessage(cursor, m)
                    cursor = step.cursor
                    when (val s = step.step) {
                        is CursorStep.Snapshot -> {
                            status = m.status ?: Status(null, null, null, null, null, null, null, null, null, null)
                            emit(CameraUpdate.State(CoreMapping.state(status), lost = s.lost))
                        }
                        CursorStep.Apply -> when (m.msgType) {
                            MessageType.STATE -> m.status?.let {
                                status = CoreMapping.merge(status, it)
                                emit(CameraUpdate.State(CoreMapping.state(status)))
                            }
                            MessageType.EVENT -> m.event?.let { e ->
                                val at = CoreMapping.instant(m.time) ?: Instant.now()
                                emit(CameraUpdate.Event(CoreMapping.event(e.kind, at, e.historyId?.toLong()), status?.let(CoreMapping::state) ?: CameraState()))
                            }
                            else -> Unit
                        }
                        is CursorStep.Heartbeat -> if (s.behind) reconnectNow = true
                        CursorStep.Gap -> reconnectNow = true
                        is CursorStep.Resumed, CursorStep.Duplicate, CursorStep.Ignore -> Unit
                    }
                }
            } catch (e: CameraApiException) {
                // Closed or timed out: reconnect with resume, 1, 2, 4, 8, 15 s (§5.1). If the
                // Wi-Fi itself is gone, the connection layer tears the whole session down.
                if (e.code != ErrorCodes.NOT_CONNECTED || failures >= 5) throw e
                delay(reconnectDelayMs(failures.toUInt()).toLong())
                failures++
            } finally {
                withContext(NonCancellable) {
                    socket.disconnect()
                    socket.close()
                }
            }
        }
    }.flowOn(io)

    override suspend fun status(): CameraState = call { CoreMapping.state(it.status()) }

    override suspend fun eventHistory(afterId: Long?, limit: Int): List<CameraEvent> = unsupported("Event history")

    // ---- still and live (API §6, §7) ----

    override suspend fun still(camera: CameraSide, size: StillSize, ifNoneMatch: String?): Still = call { c ->
        val s = c.still(CoreMapping.side(camera), size == StillSize.LARGE, ifNoneMatch)
        if (s == null) {
            Still.NotModified(PictureRules.DEFAULT_REFRESH_S)
        } else {
            Still.Frame(s.jpeg, s.etag.orEmpty(), CoreMapping.instant(s.capturedAt) ?: Instant.now(), s.refreshS.toInt())
        }
    }

    override fun live(camera: CameraSide): Flow<LiveFrame> = flow { unsupported("Live view") }

    // ---- files (API §8) ----

    override suspend fun files(query: FileQuery): FilePage = call {
        CoreMapping.page(it.files(FilesQuery(query.category?.wire, query.camera?.wire ?: "all", query.limit.toUInt(), query.cursor)))
    }

    override suspend fun filesSummary(): List<FilesSummary> = unsupported("Files summary")

    /** `/thumb` is not in the client yet; screens show a placeholder (null), as for Phase 1 clips. */
    override suspend fun thumbnail(path: String): ByteArray? = null

    /**
     * Range download straight to the file (resume from its current length). Core reports only
     * at the end, so progress is "started" then "done".
     */
    override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> = flow {
        emit(TransferProgress(resumeFrom, null))
        val target = (sink as? FileSink)?.file
        val dest = target ?: File.createTempFile("dtt-dl", ".part", scratchDir)
        try {
            val info = call { it.downloadToFile(path, dest.absolutePath, resumeFrom > 0, null) }
            if (target == null) {
                sink.open(append = false).use { out -> dest.inputStream().use { it.copyTo(out) } }
            }
            val total = info.totalSize?.toLong() ?: (info.start.toLong() + info.bytesWritten.toLong())
            emit(TransferProgress(info.start.toLong() + info.bytesWritten.toLong(), total, done = true))
        } finally {
            if (target == null) dest.delete()
        }
    }

    override suspend fun delete(paths: List<String>, ids: List<String>, includeProtected: Boolean): DeleteResult = unsupported("Delete")
    override suspend fun gpsLogs(): List<GpsLog> = unsupported("GPS logs")
    override suspend fun gpsLogText(name: String): String = unsupported("GPS logs")

    // ---- UI-8 (API §9) ----

    override suspend fun markMoment(at: Instant?, preS: Int, postS: Int): MomentAck = call {
        val m = it.mark(at?.epochSecond, preS.toUInt(), postS.toUInt())
        MomentAck(m.momentId.toLong(), m.clipIdsPending)
    }

    override suspend fun notAnEvent(clipIds: List<String>): NotEventResult = unsupported("Not an event")
    override suspend fun buildIncidentPack(clipIds: List<String>, sink: ByteSink): IncidentPack = unsupported("Incident pack")

    // ---- settings, actions, time (API §10) ----

    override suspend fun settings(): SettingsDoc = call { CoreMapping.settings(it.settingsJson()) }.also { schema = it.schema }

    override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
        if (schema.isEmpty()) settings()
        val body = CoreMapping.settingsPatch(values, schema)
        return call { CoreMapping.applied(it.patchSettingsJson(body)) }
    }

    override suspend fun action(action: CameraAction) = unsupported("Camera actions")

    override suspend fun setTime(utc: Instant, utcOffsetS: Int): TimeResult = call {
        val t = it.setTime(utc.toString(), utcOffsetS.toLong(), "phone")
        TimeResult(CoreMapping.instant(t.time) ?: utc, t.epoch)
    }

    // ---- updates (API §11) ----

    override suspend fun updateStatus(): UpdateStatus = unsupported("Updates")
    override fun uploadUpdate(pkg: UpdatePackage): Flow<TransferProgress> = flow { unsupported("Updates") }
    override suspend fun installUpdate(sha256: String) = unsupported("Updates")
}
