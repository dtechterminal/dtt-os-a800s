package dtt.a800s.camera

import dtt.a800s.camera.logic.Fmp4Index
import java.time.Instant
import java.time.LocalDateTime

// Types mirroring docs/API.md v1. Names follow the API's snake_case fields in camelCase.
// Unknown enum values from the camera map to UNKNOWN (API §1, "Versioning"), never to a failure.

/** `front` or `rear` in API paths (CONTRACTS: folders `Front`/`Back`, letters `F`/`B`). */
enum class CameraSide(val wire: String) {
    FRONT("front"),
    REAR("rear");

    companion object {
        fun fromWire(s: String): CameraSide? = entries.firstOrNull { it.wire == s }
    }
}

/** `GET /api/v1/hello` feature flags (API §1). Clients hide what is absent. */
enum class Feature(val wire: String) {
    EVENTS("events"), STILL("still"), LIVE("live"), FILES("files"), GPS("gps"), THUMBS("thumbs"),
    MOMENTS("moments"), NOT_EVENT("not_event"), INCIDENT("incident"), SETTINGS("settings"),
    ACTIONS("actions"), TIME("time"), NETWORK("network"), CLIENTS("clients"), UPDATE("update"), VOICE("voice"),
    /** API §17: timed tests, laps and results (perfd). */
    PERFORMANCE("performance"),
    /** Speed-camera alerts: the camera takes a list of cameras from the phone (`/api/v1/speedcams`). */
    SPEEDCAMS("speedcams"),
    /** API §19: the redacted diagnostics bundle for problem reports (`GET /api/v1/diagnostics`). */
    DIAGNOSTICS("diagnostics"),
    /** Where the fragments of a recording lie (`GET /api/v1/index/{path}`), to play it while it downloads. */
    CLIP_INDEX("clip_index"),
    /** The owner's picture while the camera starts (`/api/v1/start-picture`). */
    START_PICTURE("start_picture"),
    /** The language pack of the camera's own screen (`/api/v1/screen/language`). */
    SCREEN_LANGUAGE("screen_language"),
    /** API §20: offline maps and a route on the camera's screen (`/api/v1/nav`). */
    NAV("nav");

    companion object {
        fun parse(values: Iterable<String>): Set<Feature> =
            values.mapNotNull { v -> entries.firstOrNull { it.wire == v } }.toSet()
    }
}

enum class PairingWindowState { OPEN, CLOSED, UNKNOWN }

data class PairingWindow(
    val state: PairingWindowState,
    val codeExpiresInS: Int? = null,
    val attemptsLeft: Int? = null,
    /** While the camera asks its user to approve a phone (API 1.1, §3.2): `pending`, `approved`, … */
    val approval: String? = null,
)

/** `GET /api/v1/hello` (API §4.1). Open endpoint; reveals nothing secret. */
data class Hello(
    val api: Int,
    val apiRevision: String,
    val product: String,
    val model: String,
    val cameraId: String,
    val ssid: String,
    val epoch: String,
    val time: Instant,
    val timeValid: Boolean,
    val paired: Boolean,
    val pairing: PairingWindow,
    val features: Set<Feature>,
)

// ---- Pairing (API §3) ----

/**
 * The SPAKE2 password (API §3.3): the scanned QR payload (method `qr`; the secret inside it is the
 * password) or the 6-digit code typed from the camera display (method `code`, the fallback).
 */
sealed interface PairingPassword {
    class Qr(val payload: String) : PairingPassword {
        override fun toString() = "PairingPassword.Qr(<redacted>)"
    }

    class Code(val code: String) : PairingPassword {
        override fun toString() = "PairingPassword.Code(<redacted>)"
    }
}

/** `pair/confirm` (API §3.4) while it is not an error. Denied and timed out are [CameraApiException]s. */
sealed interface Confirmation {
    /** 202: the camera still waits for its button. Ask again in a second. */
    data class Pending(val expiresInS: Int?) : Confirmation

    /** 200: approved on the camera; the key is active. */
    data object Approved : Confirmation
}

/** `GET /api/v1/clients` (API §10.5). */
data class ClientInfo(
    val kid: String,
    /** `phone` or `browser`. */
    val kind: String,
    val name: String,
    val createdAt: Instant?,
    val lastSeenAt: Instant?,
    /** The client making the call (this phone). */
    val current: Boolean,
)

/** Opaque handle for one SPAKE2 session between `pair/start` and `pair/finish`. Core keeps the secrets. */
class PairingSession(val sessionId: String, val expiresInS: Int, val handle: Any? = null)

/** The per-phone key derived by both sides (API §3.3). Never logged; stored Keystore-wrapped (API §4.5). */
class ClientCredentials(val kid: String, val apiKey: ByteArray) {
    override fun toString(): String = "ClientCredentials(kid=$kid, apiKey=<redacted>)"
}

/** The hotspot never runs open (UI-12): every value has a passphrase. */
enum class HotspotSecurity(val wire: String) {
    WPA2_PSK("wpa2-psk"),
    WPA3_SAE_TRANSITION("wpa3-sae-transition"),
    WPA3_SAE("wpa3-sae");

    companion object {
        fun fromWire(s: String): HotspotSecurity = entries.firstOrNull { it.wire == s } ?: WPA2_PSK
    }
}

/** The opened pairing bundle (API §3.4) plus the derived credentials. */
class PairingBundle(
    val credentials: ClientCredentials,
    val cameraId: String,
    val cameraName: String,
    val ssid: String,
    val passphrase: String,
    val security: HotspotSecurity,
    val bssid: String,
    val address: String,
    val port: Int,
    val deviceKey: ByteArray,
    val deviceKeyId: String,
    /** The 4-digit check code the camera display shows while it asks to approve this phone (API §3.3). */
    val checkCode: String = "",
) {
    override fun toString(): String =
        "PairingBundle(kid=${credentials.kid}, camera=$cameraName, ssid=$ssid, bssid=$bssid, passphrase=<redacted>)"
}

/** Where and how to reach a paired camera: the Android `Network` handle the link came up on (for socket binding). */
data class LinkBinding(
    /** `android.net.Network.getNetworkHandle()`. Core binds its sockets with `android_setsocknetwork`. */
    val networkHandle: Long,
    val address: String = "192.168.1.1",
    val port: Int = 8080,
    /** Null during pairing (only `hello` and the `pair` endpoints are reachable). */
    val credentials: ClientCredentials? = null,
    /** The camera's Ed25519 device key from pairing (API §3.4): Incident packs are verified with it (§9.3). */
    val deviceKey: ByteArray? = null,
)

// ---- Status (API §5.2) ----

enum class RecordingState { RECORDING, STOPPED, STARTING, ERROR, UNKNOWN }
enum class RecordingMode { NORMAL, PARKING, LAPSE, UNKNOWN }
enum class FeedState { OK, ABSENT, NO_SIGNAL, ERROR, UNKNOWN }
enum class SdState { OK, MISSING, ERROR, FULL, FORMATTING, SLOW, NEEDS_FORMAT, UNKNOWN }
enum class GpsFix { NONE, FIX_2D, FIX_3D, UNKNOWN }
enum class PowerSource { ACC, USB, BATTERY, UNKNOWN }
enum class WifiMode { HOTSPOT, HOME, PAIRING, OFF, UNKNOWN }
enum class TimeSource { UNSET, PHONE, GPS, NTP, UNKNOWN }

data class DeviceInfo(
    val cameraId: String,
    val model: String,
    val osVersion: String,
    val apiRevision: String,
    val uptimeS: Long,
    val time: Instant,
    val timeValid: Boolean,
    val timeSource: TimeSource,
    val utcOffsetS: Int,
    val epoch: String,
    /**
     * The country the phone last gave with the time (ISO 3166-1 alpha-2; the camera's anti-flicker
     * follows its mains): `""` before any, `null` from a camera that does not take one.
     */
    val country: String? = null,
)

data class Recording(
    val state: RecordingState,
    val mode: RecordingMode,
    val audio: Boolean,
    val since: Instant?,
    val eventActive: Boolean,
)

data class Feed(val state: FeedState, val resolution: String?, val fps: Int?, val codec: String?)

data class SdCard(
    val state: SdState,
    val totalBytes: Long,
    val freeBytes: Long,
    val protectedBytes: Long,
    val writeLatencyMs: Int?,
    /** Null when the camera doesn't say (the Phase 1 camweb has no loop state). */
    val loopOk: Boolean?,
    /** Not in API §5.2; the fake fills it so Health can show the card. Optional, ignored if absent. */
    val label: String? = null,
)

data class Gps(
    val fix: GpsFix,
    val satellites: Int,
    val lat: Double? = null,
    val lon: Double? = null,
    val speedMps: Double? = null,
    val headingDeg: Double? = null,
    val hdop: Double? = null,
)

data class Thermal(
    /** 0–3 (`normal`/`warm`/`hot`/`critical`); null when the camera has no heat steps (Phase 1). */
    val step: Int?,
    val stepName: String?,
    /** Null when the camera doesn't report it; never a made-up number. */
    val socC: Double?,
    val batteryC: Double?,
    /** Any of `screen_dim`, `live_off`, `downloads_paused`, `fps_reduced`, `shutdown_pending` (no `rear_off`: D18). */
    val actions: Set<String>,
) {
    /** The temperature to show in one number: the battery's, else the chip's (see [shownIsChip]). */
    val shownC: Double? get() = batteryC ?: socC
    val shownIsChip: Boolean get() = batteryC == null && socC != null
}

data class Battery(val mv: Int, val charging: Boolean, val pct: Int? = null)

data class Power(
    val source: PowerSource,
    val acc: Boolean,
    val parking: Boolean,
    val battery: Battery,
    val shutdownInS: Int? = null,
    /** Not in API §5.2: supply voltage for Health, if the camera reports it. */
    val supplyMv: Int? = null,
)

data class HomeWifi(val configured: Boolean, val connected: Boolean, val ssid: String? = null)

data class WifiStatus(
    val mode: WifiMode,
    val band: String,
    val channel: Int,
    val clients: Int,
    val home: HomeWifi,
)

data class Activity(
    val liveViewers: Int,
    val downloads: Int,
    val downloadsThrottled: Boolean,
    val eventClients: Int,
)

data class UpdateBrief(val state: UpdateState, val version: String? = null, val progressPct: Int? = null)

/** The merged state (API §5.2). Each section is replaced whole by a `state` message. */
data class CameraState(
    val device: DeviceInfo? = null,
    val recording: Recording? = null,
    val cameras: Map<CameraSide, Feed> = emptyMap(),
    val sd: SdCard? = null,
    val gps: Gps? = null,
    val thermal: Thermal? = null,
    val power: Power? = null,
    val wifi: WifiStatus? = null,
    val activity: Activity? = null,
    val update: UpdateBrief? = null,
    /** API §17.1 (feature `performance`). */
    val performance: dtt.a800s.camera.perf.PerfState? = null,
)

// ---- Events (API §5.3) ----

sealed interface CameraEvent {
    val time: Instant
    val historyId: Long?

    data class GSensor(
        override val time: Instant, override val historyId: Long?,
        val gPeak: Double, val parking: Boolean, val clipIds: List<String>,
    ) : CameraEvent

    data class MomentMarked(
        override val time: Instant, override val historyId: Long?,
        val momentId: Long, val clipIds: List<String>,
    ) : CameraEvent

    data class NotEvent(
        override val time: Instant, override val historyId: Long?,
        val moved: Map<String, String>,
    ) : CameraEvent

    data class ClipSaved(
        override val time: Instant, override val historyId: Long? = null,
        val clipId: String, val category: String,
    ) : CameraEvent

    data class Storage(
        override val time: Instant, override val historyId: Long?,
        val level: String, val reason: String, val freeBytes: Long?,
    ) : CameraEvent

    data class Heat(
        override val time: Instant, override val historyId: Long?,
        val step: Int, val previousStep: Int, val actions: Set<String>,
    ) : CameraEvent

    data class PowerChange(
        override val time: Instant, override val historyId: Long?,
        val change: String, val shutdownInS: Int?,
    ) : CameraEvent

    data class RecordingError(override val time: Instant, override val historyId: Long?, val message: String) : CameraEvent

    data class Client(
        override val time: Instant, override val historyId: Long?,
        val change: String, val kid: String, val name: String, val clientKind: String,
    ) : CameraEvent

    data class EpochChanged(override val time: Instant, override val historyId: Long? = null, val epoch: String, val reason: String) :
        CameraEvent

    data class Update(override val time: Instant, override val historyId: Long?, val state: UpdateState, val version: String?, val code: String?) :
        CameraEvent

    /** API §17.2: a test or lap session was saved. */
    data class PerformanceResult(
        override val time: Instant, override val historyId: Long?,
        val resultId: String, val resultKind: String, val timeS: Double?, val quality: String?,
    ) : CameraEvent

    /** A kind this client does not know (API §1: MUST be ignored, not fail). */
    data class Unknown(override val time: Instant, override val historyId: Long?, val kind: String) : CameraEvent
}

/** What the events socket (API §5) yields after the client library has merged it. */
sealed interface CameraUpdate {
    val state: CameraState

    /** After a `snapshot` or `state` message. [lost] when the camera says events may have been missed (§5.1). */
    data class State(override val state: CameraState, val lost: Boolean = false) : CameraUpdate

    data class Event(val event: CameraEvent, override val state: CameraState) : CameraUpdate

    /** A live Performance sample (API §17.2), only on a stream opened with `performance = true`. */
    data class Performance(val sample: dtt.a800s.camera.perf.LiveSample, override val state: CameraState) : CameraUpdate
}

// ---- Still picture (API §6) ----

enum class StillSize(val wire: String) { SMALL("small"), LARGE("large") }

sealed interface Still {
    /** Suggested refresh (`Dtt-Refresh-S`): 3 normally, 5 when warm, on battery or with a slow card. */
    val refreshS: Int

    class Frame(val jpeg: ByteArray, val etag: String, val capturedAt: Instant, override val refreshS: Int) : Still
    data class NotModified(override val refreshS: Int) : Still
}

// ---- Live view (API §7) ----

sealed interface LiveFrame {
    /** Kind 1. `format` is `h264` or `h265` from a camera; the simulated camera uses `jpeg`. */
    data class Meta(val codec: String, val width: Int, val height: Int, val format: String) : LiveFrame

    /** Kind 2: `ftyp`+`moov`. */
    class Init(val bytes: ByteArray) : LiveFrame

    /** Kinds 3 and 5: one `moof`+`mdat` (or one JPEG on the simulated camera). */
    class Media(val bytes: ByteArray, val keyFrame: Boolean) : LiveFrame

    /** Kind 4: the server ended the stream (`heat`, `slow_client`, `session_limit`, …). */
    data class End(val code: String, val message: String) : LiveFrame
}

// ---- Files (API §8) ----

enum class ClipCategory(val wire: String) {
    NORMAL("Normal"), EVENT("Event"), PARKING("Parking"), LAPSE("Lapse"), PHOTO("Photo");

    companion object {
        fun fromWire(s: String): ClipCategory? = entries.firstOrNull { it.wire == s }
    }
}

enum class FileKind { VIDEO, PHOTO }

data class ClipFile(
    val camera: CameraSide,
    val name: String,
    val path: String,
    val sizeBytes: Long,
    val modifiedAt: Instant,
    val kind: FileKind,
    val growing: Boolean,
    val thumb: Boolean,
    val lowResPath: String? = null,
)

/** One clip: the front and rear files of one recording (`clip_id`, API §8.1). */
data class Clip(
    val id: String,
    val category: ClipCategory,
    /** `NO`, `EV`, `PA`, `TL`, `PH`, `MK`, or an unknown code. */
    val type: String,
    val localTime: LocalDateTime,
    val index: Int,
    val durationS: Double?,
    val protected: Boolean,
    /** `gsensor`, `parking`, `manual` or `marked`. */
    val reason: String?,
    val hashed: Boolean,
    val files: List<ClipFile>,
    /** Peak g for event clips, from the event history. Not a §8.2 field; null when unknown. */
    val gPeak: Double? = null,
)

data class FileQuery(
    val category: ClipCategory? = null,
    val camera: CameraSide? = null,
    val limit: Int = 50,
    val cursor: String? = null,
)

data class FilePage(val items: List<Clip>, val nextCursor: String?)

data class FilesSummary(val category: ClipCategory, val camera: CameraSide, val count: Int, val bytes: Long, /** The low-resolution copies, not in [bytes]. */ val lowBytes: Long = 0)

data class ApiError(val code: String, val message: String)

data class DeleteResult(val deleted: List<String>, val failed: Map<String, ApiError>)

data class GpsLog(val name: String, val sizeBytes: Long, val modifiedAt: Instant)

/**
 * `GET /api/v1/index/{path}` (feature `clip_index`): where the fragments of a recording lie, for
 * its video track, without a cut tail. [etag] is the media's; null while the camera still records it.
 */
data class ClipIndex(
    val sizeBytes: Long,
    val etag: String?,
    /** Bytes before the first fragment. */
    val initSize: Long,
    val trackId: Long,
    val timescale: Long,
    val fragments: List<Fmp4Index.Fragment>,
)

// ---- Downloads (API §8.4) ----

/** Where a download or a pack is written. [open] is called with append = true when resuming. */
fun interface ByteSink {
    fun open(append: Boolean): java.io.OutputStream
}

/** A sink backed by a file. Repositories that download straight to a path (dtt-core) use [file]. */
class FileSink(val file: java.io.File) : ByteSink {
    override fun open(append: Boolean): java.io.OutputStream = java.io.FileOutputStream(file, append)
}

data class TransferProgress(
    val bytes: Long,
    val totalBytes: Long?,
    /** The camera paused sending because recording needs the card (`downloads_throttled`). */
    val throttled: Boolean = false,
    val done: Boolean = false,
    /**
     * Download: the strong `ETag` of the file, known from the first report on (null for a growing
     * file and for uploads). A later download resumes with `Range` + `If-Range` against it (§8.4).
     */
    val etag: String? = null,
)

// ---- UI-8 features (API §9) ----

data class MomentAck(val momentId: Long, val clipIdsPending: Boolean)

data class NotEventResult(val moved: Map<String, String>, val failed: Map<String, ApiError>)

enum class FragmentCheck { OK, MISMATCH, MISSING }

/** Verification of one clip file in an Incident pack (API §9.3, "Verification"). */
data class ClipVerification(
    val path: String,
    val signatureValid: Boolean,
    val fragments: List<FragmentCheck>,
    val wholeFileMatches: Boolean,
) {
    val ok: Boolean get() = signatureValid && wholeFileMatches && fragments.all { it == FragmentCheck.OK }
}

data class IncidentPack(
    val format: String,
    val entries: List<String>,
    val verifications: List<ClipVerification>,
    val sizeBytes: Long,
) {
    val allVerified: Boolean get() = verifications.isNotEmpty() && verifications.all { it.ok }
}

// ---- Settings, actions, time (API §10) ----

enum class SettingType { ENUM, BOOL, INT, STRING, UNKNOWN }
enum class ApplyMode { LIVE, RESTART, UNKNOWN }

data class SettingOption(val value: String, val label: String)

data class SettingSpec(
    val id: String,
    val group: String,
    val label: String,
    val help: String?,
    val type: SettingType,
    val options: List<SettingOption> = emptyList(),
    val min: Int? = null,
    val max: Int? = null,
    val apply: ApplyMode,
    /**
     * The camera gave the option values as numbers (recorderd's clip length: 60, 120, 180) and
     * takes only a number back. Others are strings also when they look like numbers (`"50"` Hz).
     */
    val numericOptions: Boolean = false,
)

data class SettingsDoc(val schema: List<SettingSpec>, val values: Map<String, String>)

// ---- Voice (API §10.6, UI-13) ----

/** One voice pack as the camera describes it. [id] is null for a built-in pack the firmware lacks. */
data class VoicePackInfo(
    val id: String?,
    val language: String,
    val label: String,
    val source: String? = null,
    val builtin: Boolean = false,
    val clips: Int = 0,
)

/** `GET /api/v1/voice`: the active pack, the built-in one (English), and what a pack must carry. */
data class VoiceStatus(
    val active: VoicePackInfo,
    val builtin: VoicePackInfo,
    val required: List<String> = emptyList(),
    val maxBytes: Long = 1536L shl 10,
)

/** `GET /api/v1/start-picture` (API §10.7). [id]: the owner's picture ([dtt.a800s.camera.logic.StartPictureFile.id]); null: the DTT OS start screen. */
data class StartPicture(val id: String?)

/**
 * `GET /api/v1/screen/language` (API §10.8): the pack that is on the camera, if any. [styles]: what
 * a pack must be made for ([dtt.a800s.camera.logic.LanguagePackRef.styles]; null: any); [id]: that
 * pack's; [missing]: how many of the camera's texts it does not have, which show in English.
 */
data class ScreenLanguage(val styles: String?, val language: String?, val id: String?, val missing: Int)

/** One source of a speed-camera list, as the phone credits it (`dtt-speedcams` document, `sources`). */
data class SpeedcamSource(
    val name: String,
    val licence: String,
    val attribution: String,
    /** The source's own date (`YYYY-MM-DD`), when it has one. */
    val updated: String? = null,
)

/**
 * `GET /api/v1/speedcams`: the list the camera holds. [version] is the phone's hash of the list
 * (`dtt-speedcams` v1), so the phone sends its list again only when it differs.
 */
data class SpeedcamStatus(
    val version: String,
    val count: Int,
    /** When the phone fetched the list from its sources (RFC 3339), as the phone sent it. */
    val fetchedAt: Instant? = null,
    val sources: List<SpeedcamSource> = emptyList(),
)

/**
 * `GET /api/v1/speedcams/voice`: the pack speed-camera alerts are spoken from ([active] null: none,
 * so the camera chimes and shows the alert). [VoicePackInfo.id] is the pack file's SHA-256.
 */
data class SpeedcamVoiceStatus(
    val active: VoicePackInfo?,
    val required: List<String> = emptyList(),
    val maxBytes: Long = 1536L shl 10,
)

/** Limits of `PUT /api/v1/speedcams` (contract `dtt-speedcams` v1). */
object SpeedcamLimits {
    /** The gzipped document. The camera takes 2 MiB; the phone stays under 2 MB. */
    const val MAX_GZIP_BYTES = 2_000_000
    /** The camera's cap (dtt_core::speedcams::MAX_CAMERAS, sized by its memory). */
    const val MAX_CAMERAS = 50_000
    /** Camera ids: 1–64 bytes (UTF-8). */
    const val MAX_ID_BYTES = 64
    const val MIN_LIMIT_KMH = 1
    const val MAX_LIMIT_KMH = 250
    const val MAX_SOURCES = 16
    /** Each source string. */
    const val MAX_SOURCE_CHARS = 256
}

enum class CameraAction(val wire: String, val needsConfirm: Boolean = false) {
    RECORD_START("record_start"),
    RECORD_STOP("record_stop"),
    PHOTO("photo"),
    REBOOT("reboot"),
    FORMAT_SD("format_sd", needsConfirm = true),
    FACTORY_RESET("factory_reset", needsConfirm = true),
}

/**
 * What the camera says it did (API §10.2). Only `factory_reset` fills these in; null: it did not say.
 * [rotated]: the hotspot's Wi-Fi password changes. [homeCleared]: the saved home network is gone.
 */
data class ActionResult(val rotated: Boolean? = null, val homeCleared: Boolean? = null)

data class TimeResult(val time: Instant, val epoch: String)

// ---- Updates (API §11) ----

enum class UpdateState { IDLE, RECEIVING, VERIFYING, VERIFIED, INSTALLING, RESTARTING, FAILED, UNKNOWN }

data class UpdateStatus(
    val state: UpdateState,
    val currentVersion: String,
    val currentCounter: Int,
    val stagedVersion: String? = null,
    val stagedSha256: String? = null,
    val progressPct: Int? = null,
    val code: String? = null,
    /**
     * The camera can install slot packages (API §11 `armed`); every release package is one.
     * `false`: it needs a one-time setup over the SD card first. `null`: a camera older than the field.
     */
    val armed: Boolean? = null,
)

/**
 * A DTT update package on the phone. The phone checks its size and SHA-256 against the release
 * index ([signatureValid] then means "matches what the release names"); the camera checks the
 * Ed25519 release signature and the counter when the upload completes (API §11).
 */
data class UpdatePackage(
    val version: String,
    val sha256: String,
    val sizeBytes: Long,
    val counter: Int,
    val releaseKeyId: String,
    val signatureValid: Boolean,
    val restart: String,
    /** The lowest camera counter this package installs over (release index `min_counter`). */
    val minCounter: Int? = null,
    /** The package already on the phone's storage: uploaded from here without another copy. */
    val file: java.io.File? = null,
    /** An add-on (navigation): a camera takes it even when it cannot install updates over Wi-Fi. */
    val addon: Boolean = false,
    val bytes: () -> java.io.InputStream,
)
