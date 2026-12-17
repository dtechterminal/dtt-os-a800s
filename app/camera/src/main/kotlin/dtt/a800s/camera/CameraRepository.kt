package dtt.a800s.camera

import kotlinx.coroutines.flow.Flow
import java.time.Instant

/**
 * The camera API v1 (docs/API.md) as the app needs it.
 *
 * Implementations:
 * - `CoreCameraRepository` (module :core-bridge): the real one, calling the Rust `dtt-core` library
 *   through UniFFI (D12, D13). Core does HTTP, request signing (§4), SPAKE2 pairing (§3.3), the
 *   events socket (§5), the live framing (§7) and Incident pack checks (§9.3).
 * - [dtt.a800s.camera.fake.FakeCameraRepository]: a simulated camera for the emulator and tests.
 *
 * The app owns the Wi-Fi link (CDM + `WifiNetworkSpecifier`, PLAN §6) and hands the resulting
 * `Network` handle to [bind], so every socket goes over the app-only link and never over the
 * phone's default network.
 *
 * Errors: every call can throw [CameraApiException] carrying the API error `code` (§2.3).
 * Collecting a [Flow] opens the underlying stream; cancelling the collection closes it.
 */
interface CameraRepository {

    /** Routes all further requests over this link. Null unbinds (link lost or released). */
    fun bind(link: LinkBinding?)

    // ---- §4.1 / §3 Pairing ----

    /** `GET /api/v1/hello` (open). */
    suspend fun hello(): Hello

    /**
     * `POST /api/v1/pair/start`: core runs SPAKE2 side B with the 6-digit [code] as the password.
     * Throws `pairing_closed`, `rate_limited`, `session_replaced`.
     */
    suspend fun pairStart(clientName: String, code: String): PairingSession

    /**
     * `POST /api/v1/pair/finish` with the key confirmation, then opens the sealed bundle.
     * Throws `bad_signature` (wrong code: the camera shows a new one) or `too_many_attempts`.
     */
    suspend fun pairFinish(session: PairingSession): PairingBundle

    /** `POST /api/v1/pair/confirm`, signed with the new key. Only this activates the key (§3.2 step 6). */
    suspend fun pairConfirm(bundle: PairingBundle)

    // ---- §5 Status push ----

    /** `GET /api/v1/events` (WebSocket, resume, heartbeat and backoff inside). The merged state plus events. */
    fun events(): Flow<CameraUpdate>

    /** `GET /api/v1/status`: one-off read (widget refresh), not for polling. */
    suspend fun status(): CameraState

    /** `GET /api/v1/events/history?after=`: what happened while the phone was away. */
    suspend fun eventHistory(afterId: Long? = null, limit: Int = 50): List<CameraEvent>

    // ---- §6 Still, §7 Live ----

    /** `GET /api/v1/still/{camera}` with `If-None-Match`. */
    suspend fun still(camera: CameraSide, size: StillSize = StillSize.SMALL, ifNoneMatch: String? = null): Still

    /** `GET /api/v1/live/{camera}`: framed fMP4 until cancelled or a [LiveFrame.End]. */
    fun live(camera: CameraSide): Flow<LiveFrame>

    // ---- §8 Files ----

    suspend fun files(query: FileQuery = FileQuery()): FilePage
    suspend fun filesSummary(): List<FilesSummary>

    /** `GET /api/v1/thumb/{path}`; null on 404 `no_thumbnail`. */
    suspend fun thumbnail(path: String): ByteArray?

    /** `GET /api/v1/media/{path}` with Range/If-Range resume and stall tolerance (§8.4). */
    fun download(path: String, sink: ByteSink, resumeFrom: Long = 0): Flow<TransferProgress>

    suspend fun delete(paths: List<String> = emptyList(), ids: List<String> = emptyList(), includeProtected: Boolean = false): DeleteResult

    suspend fun gpsLogs(): List<GpsLog>

    /** The raw `GPSData*.txt` (trips are computed on the phone, PLAN §7). */
    suspend fun gpsLogText(name: String): String

    // ---- §9 UI-8 features ----

    /** Mark this moment: `POST /api/v1/moments`. */
    suspend fun markMoment(at: Instant? = null, preS: Int = 30, postS: Int = 30): MomentAck

    /** Not an event: `POST /api/v1/files/not-event`. */
    suspend fun notAnEvent(clipIds: List<String>): NotEventResult

    /** Incident pack: downloads clips and manifests, verifies them (§9.3) and writes the ZIP to [sink]. */
    suspend fun buildIncidentPack(clipIds: List<String>, sink: ByteSink): IncidentPack

    // ---- §10 Settings, actions, time ----

    suspend fun settings(): SettingsDoc

    /** Atomic `PATCH`: all values validated first (`invalid_value`, `unknown_setting`). */
    suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode>

    suspend fun action(action: CameraAction)

    /** `PUT /api/v1/time` (rotates the epoch). */
    suspend fun setTime(utc: Instant, utcOffsetS: Int): TimeResult

    // ---- §11 Updates ----

    suspend fun updateStatus(): UpdateStatus

    /** Resumable chunked upload (`PUT /api/v1/update/package/{sha256}`). */
    fun uploadUpdate(pkg: UpdatePackage): Flow<TransferProgress>

    suspend fun installUpdate(sha256: String)
}

/** An API error (§2.3). [httpStatus] is 0 for transport failures. */
class CameraApiException(
    val code: String,
    message: String,
    val httpStatus: Int = 0,
    val retryAfterS: Int? = null,
    val details: Map<String, String> = emptyMap(),
) : Exception("$code: $message")

/** Error codes the app reacts to (API §2.3). */
object ErrorCodes {
    const val BAD_SIGNATURE = "bad_signature"
    const val PAIRING_CLOSED = "pairing_closed"
    const val PAIRING_MODE = "pairing_mode"
    const val TOO_MANY_ATTEMPTS = "too_many_attempts"
    const val RATE_LIMITED = "rate_limited"
    const val SESSION_REPLACED = "session_replaced"
    const val NOT_SUPPORTED = "not_supported"
    const val CAMERA_UNAVAILABLE = "camera_unavailable"
    const val HEAT = "heat"
    const val TOO_MANY_VIEWERS = "too_many_viewers"
    const val SESSION_LIMIT = "session_limit"
    const val SLOW_CLIENT = "slow_client"
    const val PROTECTED = "protected"
    const val FILE_IN_USE = "file_in_use"
    const val INVALID_VALUE = "invalid_value"
    const val BUSY = "busy"
    const val NOT_CONNECTED = "not_connected"
}
