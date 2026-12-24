package dtt.a800s.camera

import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfPreset
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.PerfResultsPage
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.i18n.tr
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
     * `POST /api/v1/pair/start`: core runs SPAKE2 side B with [password]: the QR secret (method
     * `qr`) or the typed code (method `code`). Throws `pairing_closed`, `rate_limited`,
     * `approval_pending`, `invalid_value` (a QR payload that is not this camera's).
     */
    suspend fun pairStart(clientName: String, password: PairingPassword): PairingSession

    /**
     * `POST /api/v1/pair/finish` with the key confirmation, then opens the sealed bundle. The
     * camera then asks its user to approve this phone, showing [PairingBundle.checkCode].
     * Throws `bad_signature` (wrong code or stale QR: the camera shows new ones) or `too_many_attempts`.
     */
    suspend fun pairFinish(session: PairingSession): PairingBundle

    /**
     * `POST /api/v1/pair/confirm`, signed with the new key (§3.2 steps 7–8). [Confirmation.Pending]
     * until the camera's button is pressed: call again about once a second. Only
     * [Confirmation.Approved] activates the key. Throws `pairing_denied` or `approval_timeout`.
     */
    suspend fun pairConfirm(bundle: PairingBundle): Confirmation

    /**
     * Unpairs this phone: `DELETE /api/v1/clients/{own kid}` (§4.4). The camera forgets the key and
     * closes this phone's events socket (4002). A key the camera no longer knows counts as unpaired.
     * Throws (`not_connected`, `pairing_mode`, …) when the camera was not told: the caller must then
     * keep the stored key, or forget it on the phone only as an explicit, separate choice.
     */
    suspend fun unpair()

    /** `GET /api/v1/clients` (§10.5): phones and browser sessions; [ClientInfo.current] is this phone. */
    suspend fun clients(): List<ClientInfo>

    /** `DELETE /api/v1/clients/{kid}` for another client (§3.5). Throws `not_found`. */
    suspend fun revokeClient(kid: String)

    /** `GET /api/v1/voice` (§10.6). Cameras without the `voice` feature answer `not_supported`. */
    suspend fun voice(): VoiceStatus = notSupported("voice")

    /** `PUT /api/v1/voice/pack`: replaces the camera's voice. Throws `bad_voice_pack`, `too_large`. */
    suspend fun installVoice(pack: ByteArray): VoiceStatus = notSupported("voice")

    /** `DELETE /api/v1/voice/pack`: the built-in English voice again. */
    suspend fun resetVoice(): VoiceStatus = notSupported("voice")

    /** `GET /api/v1/start-picture` (§10.7, feature `start_picture`). */
    suspend fun startPicture(): StartPicture = notSupported("start_picture")

    /** `PUT /api/v1/start-picture`: a file from [dtt.a800s.camera.logic.StartPictureFile]. Throws `bad_picture`. */
    suspend fun setStartPicture(file: ByteArray): StartPicture = notSupported("start_picture")

    /** `DELETE /api/v1/start-picture`: the DTT OS start screen again. */
    suspend fun resetStartPicture(): StartPicture = notSupported("start_picture")

    /** `GET /api/v1/screen/language` (§10.8, feature `screen_language`): the camera's screens speak English and this pack. */
    suspend fun screenLanguage(): ScreenLanguage = notSupported("screen_language")

    /**
     * `PUT /api/v1/screen/language`: replaces the pack; the setting `language` then shows it. Throws
     * `bad_language_pack`, `language_pack_version`, `too_large`.
     */
    suspend fun setScreenLanguage(pack: ByteArray): ScreenLanguage = notSupported("screen_language")

    // ---- Maps and the route (feature `nav`, API §20) ----

    /** `GET /api/v1/nav`: the camera's packs, room, position, route and where the drive stands. */
    suspend fun navStatus(): dtt.a800s.camera.nav.NavStatus = notSupported("nav")

    /**
     * Sends a pack file in chunks, going on where an earlier attempt stopped, then waits for the
     * camera to check it; the last progress is `done`, and [dtt.a800s.camera.nav.NavSent] via [onSent] says how it
     * ended. Throws `moving` (the car moves), `maps_full`, `no_space`, `sd_missing`.
     */
    fun navSendPack(file: java.io.File, onSent: (dtt.a800s.camera.nav.NavSent) -> Unit): Flow<TransferProgress> = notSupported("nav")

    /** `DELETE /api/v1/nav/packs/{id}`. Throws `moving`. */
    suspend fun navRemovePack(id: String): dtt.a800s.camera.nav.NavStatus = notSupported("nav")

    /** `PUT /api/v1/nav/route`: guidance starts. Throws `bad_route`, `pack_missing`. */
    suspend fun navSetRoute(route: ByteArray): dtt.a800s.camera.nav.NavStatus = notSupported("nav")

    /** `DELETE /api/v1/nav/route`: guidance ends. */
    suspend fun navClearRoute(): dtt.a800s.camera.nav.NavStatus = notSupported("nav")

    /** `DELETE /api/v1/nav/addon`: guidance goes off and navigation leaves the camera; its maps stay on the card. */
    suspend fun navRemoveAddon(): dtt.a800s.camera.nav.NavStatus = notSupported("nav")

    // ---- Speed cameras (feature `speedcams`) ----

    /** `GET /api/v1/speedcams`: the list the camera holds, or null when it has none (404). */
    suspend fun speedcams(): SpeedcamStatus? = notSupported("speedcams")

    /**
     * `PUT /api/v1/speedcams` with a gzipped `dtt-speedcams` v1 document ([SpeedcamLimits]); the
     * camera answers with what it now holds (the same version again changes nothing). Throws
     * `bad_speedcams` (`details.reason`), `too_large`.
     */
    suspend fun putSpeedcams(gzippedDoc: ByteArray): SpeedcamStatus = notSupported("speedcams")

    /** `GET /api/v1/speedcams/voice`: the alert voice pack, if any. */
    suspend fun speedcamVoice(): SpeedcamVoiceStatus = notSupported("speedcams")

    /** `PUT /api/v1/speedcams/voice`: a `DTTVOX01` pack for the alerts. Throws `bad_voice_pack`, `too_large`. */
    suspend fun installSpeedcamVoice(pack: ByteArray): SpeedcamVoiceStatus = notSupported("speedcams")

    /**
     * `POST /api/v1/network/hotspot/rotate` (§10.4, hotspot only): the new passphrase. The caller
     * stores it for its next join; the camera switches to it within a few seconds.
     */
    suspend fun rotateHotspotPassphrase(): String

    // ---- §5 Status push ----

    /**
     * `GET /api/v1/events` (WebSocket, resume, heartbeat and backoff inside). The merged state plus
     * events. With [performance] the stream is opened with `?performance=1` and also carries the
     * live [CameraUpdate.Performance] samples (§17.2); that keeps the camera's performance mode on
     * while it is collected. The camera keeps one events socket per phone, so the app never opens
     * a second one: the connection layer reopens this one with the flag instead.
     */
    fun events(performance: Boolean = false): Flow<CameraUpdate>

    /** `GET /api/v1/status`: one-off read (widget refresh), not for polling. */
    suspend fun status(): CameraState

    /** `GET /api/v1/events/history?after=`: what happened while the phone was away. */
    suspend fun eventHistory(afterId: Long? = null, limit: Int = 50): List<CameraEvent>

    // ---- §6 Still, §7 Live ----

    /** `GET /api/v1/still/{camera}` with `If-None-Match`. */
    suspend fun still(camera: CameraSide, size: StillSize = StillSize.SMALL, ifNoneMatch: String? = null): Still

    /**
     * `GET /api/v1/live/{camera}`: framed fMP4 until cancelled or a [LiveFrame.End]. A camera sends
     * [LiveFrame.Meta], [LiveFrame.Init], then [LiveFrame.Media] fragments (the first a key frame);
     * a new Meta + Init pair means the decoder must be set up again. Cancelling the collection
     * ends the stream at once (a blocked read is woken, §7).
     */
    fun live(camera: CameraSide): Flow<LiveFrame>

    // ---- §8 Files ----

    suspend fun files(query: FileQuery = FileQuery()): FilePage
    suspend fun filesSummary(): List<FilesSummary>

    /** `GET /api/v1/thumb/{path}`; null on 404 `no_thumbnail` (and when the build has no `thumbs`). */
    suspend fun thumbnail(path: String): ByteArray?

    /**
     * `GET /api/v1/media/{path}` with Range/If-Range resume and stall tolerance (§8.4), reporting
     * progress as it goes. With a [FileSink] and [resumeFrom] > 0 the download continues the
     * partial file; implementations keep what they need to resume safely (dtt-core: the ETag of
     * the first report, stored next to the file) and start over when they cannot. Cancelling the
     * collection stops the transfer and keeps the partial file; during a camera-side pause (up to
     * 30 s) the stop waits for the next bytes.
     */
    fun download(path: String, sink: ByteSink, resumeFrom: Long = 0): Flow<TransferProgress>

    /**
     * `GET /api/v1/index/{path}` (feature `clip_index`): where the fragments of a recording lie.
     * Null when the camera has no such feature or the file is not fragmented: then it can only
     * be fetched whole ([download]).
     */
    suspend fun clipIndex(path: String): ClipIndex? = null

    /**
     * Fetches bytes [start]..[end] (inclusive; null: to the end) of `/api/v1/media/{path}` into
     * [file], each at its own offset; [file] is made if missing and never cut, so it may have
     * holes. [TransferProgress.bytes] is the offset reached: all from [start] up to it is in the
     * file. With [etag] a file that has changed on the camera is an error and nothing is written.
     * Cancelling the collection stops the transfer; what was reported stays.
     */
    fun downloadRange(path: String, file: java.io.File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = notSupported("clip_index")

    suspend fun delete(paths: List<String> = emptyList(), ids: List<String> = emptyList(), includeProtected: Boolean = false): DeleteResult

    suspend fun gpsLogs(): List<GpsLog>

    /** Every fix of one GPS log, parsed on the phone from the raw `GPSData*.txt` (trips are computed on the phone, PLAN §7). */
    suspend fun gpsTrack(name: String): List<GpsLines.Line.Point>

    // ---- §9 UI-8 features ----

    /** Mark this moment: `POST /api/v1/moments`. */
    suspend fun markMoment(at: Instant? = null, preS: Int = 30, postS: Int = 30): MomentAck

    /** Not an event: `POST /api/v1/files/not-event`. */
    suspend fun notAnEvent(clipIds: List<String>): NotEventResult

    /**
     * Incident pack: downloads the clips and their signed manifests, verifies each with the device
     * key from pairing (§9.3) and only then writes the ZIP (STORED entries) to [sink]. When any
     * file fails verification nothing is written: the result has no entries and size 0, and
     * [IncidentPack.verifications] says what failed.
     */
    suspend fun buildIncidentPack(clipIds: List<String>, sink: ByteSink): IncidentPack

    // ---- §10 Settings, actions, time ----

    suspend fun settings(): SettingsDoc

    /** Atomic `PATCH`: all values validated first (`invalid_value`, `unknown_setting`). */
    suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode>

    /**
     * `POST /api/v1/actions`. After [CameraAction.FACTORY_RESET] the camera knows no phone any more,
     * closes this one's events socket (4002) and, when the result says so, restarts its Wi-Fi with a
     * new password a few seconds later.
     */
    suspend fun action(action: CameraAction): ActionResult

    /**
     * `PUT /api/v1/time` (rotates the epoch). [country] (ISO 3166-1 alpha-2) sets the camera's
     * anti-flicker to that country's mains unless someone chose a value (API §10.3).
     */
    suspend fun setTime(utc: Instant, utcOffsetS: Int, country: String? = null): TimeResult

    // ---- §17 Performance (feature `performance`) ----

    /** `GET /api/v1/performance`. */
    suspend fun performance(): PerfState = notSupported("performance")

    /** `GET /api/v1/performance/presets`. */
    suspend fun performancePresets(): List<PerfPreset> = notSupported("performance")

    /** `PUT /api/v1/performance/test`: the setup as the camera stored it (presets filled in). Throws `invalid_value`. */
    suspend fun setPerformanceTest(setup: TestSetup): TestSetup = notSupported("performance")

    /** `POST /api/v1/performance/arm`, optionally setting the test first. Re-arms after every result. Throws `heat`, `busy`. */
    suspend fun performanceArm(setup: TestSetup? = null): Unit = notSupported("performance")

    /** `POST /api/v1/performance/cancel`. */
    suspend fun performanceCancel(): Unit = notSupported("performance")

    /** `POST /api/v1/performance/speed/reset`: max, average, trip distance and time from zero. */
    suspend fun performanceSpeedReset(): Unit = notSupported("performance")

    /** `PUT /api/v1/performance/gps` (§17.7). */
    suspend fun setPerformanceGpsMode(mode: String): Unit = notSupported("performance")

    /** `POST /api/v1/performance/lap/line`: [line], or through the current position and heading. Throws `no_fix`, `no_heading`. */
    suspend fun lapLineSet(line: LapLine? = null, widthM: Double? = null): LapLine = notSupported("performance")

    suspend fun lapLineClear(): Unit = notSupported("performance")

    /** Throws `no_line`, `heat`. */
    suspend fun lapStart(): Unit = notSupported("performance")

    /** The saved session's result id, or null when no lap was completed. */
    suspend fun lapStop(): String? = notSupported("performance")

    /** `PUT /api/v1/performance/lap/reference` (a lap of a saved session; null = its best). */
    suspend fun lapReferenceSet(resultId: String, lap: Int? = null): Unit = notSupported("performance")

    suspend fun lapReferenceClear(): Unit = notSupported("performance")

    /** `GET /api/v1/performance/results`, newest first. */
    suspend fun performanceResults(limit: Int = 50, cursor: String? = null): PerfResultsPage = notSupported("performance")

    /** `GET /api/v1/performance/results/{id}?max=`. Throws `not_found`. */
    suspend fun performanceResult(id: String, maxPoints: Int = 2000): PerfResultDetail = notSupported("performance")

    suspend fun deletePerformanceResult(id: String): Unit = notSupported("performance")

    /** `GET /api/v1/performance/results/{id}/export`: the file's text (CSV or VBO). */
    suspend fun exportPerformanceResult(id: String, format: PerfExport): String = notSupported("performance")

    // ---- §19 Diagnostics ----

    /**
     * `GET /api/v1/diagnostics?boots=`: the camera's redacted diagnostics bundle, a ZIP
     * (`dtt-diag-camera-v1`) with the current and [boots] previous boots' logs. Throws `busy`
     * while another bundle is being made.
     */
    suspend fun diagnostics(boots: Int? = null): ByteArray = notSupported("diagnostics")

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
    /** The camera's user pressed *Deny* (API §3.2). */
    const val PAIRING_DENIED = "pairing_denied"
    /** Nobody pressed the camera's button in time. */
    const val APPROVAL_TIMEOUT = "approval_timeout"
    /** Another phone is waiting for the camera's button. */
    const val APPROVAL_PENDING = "approval_pending"
    const val NOT_ON_HOTSPOT = "not_on_hotspot"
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
    /** The owner keeps old event clips and their share of the card is full (API §9.1). */
    const val EVENT_SPACE_FULL = "event_space_full"
    const val FILE_IN_USE = "file_in_use"
    const val INVALID_VALUE = "invalid_value"
    const val BUSY = "busy"
    /** The camera cannot install slot packages until its one-time SD-card setup (API §11 `armed`). */
    const val NOT_ARMED = "not_armed"
    /** Maps are not written to the card while the car moves (API §20.2). */
    const val MOVING = "moving"
    /** The camera's maps folder is at its limit. */
    const val MAPS_FULL = "maps_full"
    const val NO_SPACE = "no_space"
    const val SD_MISSING = "sd_missing"
    /** The route's map is not on the camera. */
    const val PACK_MISSING = "pack_missing"
    const val BAD_ROUTE = "bad_route"
    const val GUIDANCE_OFF = "guidance_off"
    /** Navigation, an add-on, is not on the camera. */
    const val ADDON_MISSING = "addon_missing"
    const val NOT_CONNECTED = "not_connected"
    /** The phone's storage is full (from this app, not the camera). */
    const val PHONE_FULL = "phone_full"
    /** A file on the phone cannot be read or written (from this app, not the camera). */
    const val IO_ERROR = "io_error"
    const val NOT_FOUND = "not_found"
    const val NO_THUMBNAIL = "no_thumbnail"
    const val NOT_HASHED = "not_hashed"
    /** The clip has no fragments to index (API §8.8): it can only be fetched whole. */
    const val NOT_FRAGMENTED = "not_fragmented"
    const val AUTH_REQUIRED = "auth_required"
    const val UNKNOWN_KEY = "unknown_key"
    /** This phone's key was revoked: its events socket closed with 4002 (§5.1), or a live stream stopped. */
    const val REVOKED = "revoked"
    /** A voice pack the camera refused (API §10.6); `details.reason` says why. */
    const val BAD_VOICE_PACK = "bad_voice_pack"
    /** A pack for the camera's screen it refused (API §10.8); `details.reason` says why. */
    const val BAD_LANGUAGE_PACK = "bad_language_pack"
    /** The pack is for another version of the camera's software. */
    const val LANGUAGE_PACK_VERSION = "language_pack_version"
    /** The setting `language` names one whose pack is not on the camera. */
    const val LANGUAGE_PACK_MISSING = "language_pack_missing"
    /** A speed-camera list the camera refused; `details.reason` says why. */
    const val BAD_SPEEDCAMS = "bad_speedcams"
    const val TOO_LARGE = "too_large"
    /** §17.5: lap timing needs a fix, movement, or a line first. */
    const val NO_FIX = "no_fix"
    const val NO_HEADING = "no_heading"
    const val NO_LINE = "no_line"
}

private fun notSupported(feature: String): Nothing =
    throw CameraApiException(ErrorCodes.NOT_SUPPORTED, tr("{0} is not supported by this camera.", feature), 501)
