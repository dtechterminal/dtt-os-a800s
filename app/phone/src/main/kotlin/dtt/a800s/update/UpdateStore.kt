package dtt.a800s.update

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.io.File

/** An APK on its way to being installed (this app, or the "A800S live" package next to it). */
@Serializable
data class AppJob(
    val release: AppRelease,
    val stage: Stage,
    /** Why it waits or failed, in words. */
    val detail: String? = null,
    /** The user was told (permission or confirmation notification), so it is not posted again. */
    val notified: Boolean = false,
) {
    enum class Stage {
        DOWNLOADING,
        /** Downloaded and its size, SHA-256 and signing checked. */
        READY,
        /** "Install unknown apps" is off for this app. */
        NEEDS_PERMISSION,
        /** Committed to PackageInstaller. */
        INSTALLING,
        /** Android asks the user to confirm (first time, or not the installer of record). */
        NEEDS_USER,
        FAILED,
    }

    companion object {
        /** The [detail] of a job the user cancelled; [UpdateCards] says it in the app's language. */
        const val CANCELLED = "Cancelled"
    }
}

/** The camera package of a release on its way to the camera (API §11). */
@Serializable
data class CameraJob(
    val release: CameraRelease,
    val stage: Stage,
    /** The camera's code on failure (`bad_signature`, `rollback`, `rolled_back`, …). */
    val code: String? = null,
    /** What the camera ran when install was tapped. */
    val fromVersion: String? = null,
    val fromCounter: Int? = null,
    /** "Ready to install" was posted. */
    val notified: Boolean = false,
    /** When it reached [Stage.DONE]: a fallback seen soon after still counts as a rollback. */
    val doneAtMs: Long? = null,
) {
    enum class Stage { DOWNLOADING, DOWNLOADED, UPLOADING, READY, INSTALLING, RESTARTING, DONE, ROLLED_BACK, FAILED }

    val installing: Boolean get() = stage == Stage.INSTALLING || stage == Stage.RESTARTING
}

/** Everything the updater keeps between runs (one JSON file in app-private storage). */
@Serializable
data class UpdateRecord(
    /** The `ETag` of the last 200 for `releases/latest` (sent back as `If-None-Match`). */
    val etag: String? = null,
    val lastCheckMs: Long? = null,
    val lastOutcome: Outcome? = null,
    /** GitHub's rate limit: no request before this. */
    val notBeforeMs: Long? = null,
    /** Errors in a row (not counting "no releases" and the rate limit). */
    val failures: Int = 0,
    /** The latest usable release; null with no release (404) or an ignored one. */
    val index: ReleaseIndex? = null,
    val ignoredReason: String? = null,
    /** "Download updates on mobile data" (off by default). */
    val allowMobileData: Boolean = false,
    val apps: List<AppJob> = emptyList(),
    val camera: CameraJob? = null,
    /** The paired camera's software when last seen (API §11 `current`). */
    val cameraVersion: String? = null,
    val cameraCounter: Int? = null,
) {
    @Serializable
    enum class Outcome { FOUND, NO_RELEASES, IGNORED, LIMITED, FAILED }
}

interface UpdateStore {
    fun load(): UpdateRecord
    fun save(r: UpdateRecord)
}

class MemoryUpdateStore(var record: UpdateRecord = UpdateRecord()) : UpdateStore {
    override fun load() = record
    override fun save(r: UpdateRecord) { record = r }
}

/** [UpdateRecord] as `state.json`; written to a temporary file and renamed, so a crash keeps the old one. */
class FileUpdateStore(private val file: File) : UpdateStore {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = false }

    override fun load(): UpdateRecord = runCatching { json.decodeFromString(UpdateRecord.serializer(), file.readText()) }.getOrDefault(UpdateRecord())

    override fun save(r: UpdateRecord) {
        file.parentFile?.mkdirs()
        val tmp = File(file.parentFile, file.name + ".tmp")
        tmp.writeText(json.encodeToString(UpdateRecord.serializer(), r))
        if (!tmp.renameTo(file)) { file.delete(); tmp.renameTo(file) }
    }
}
