package dtt.a800s.data

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.logic.SettingsBackup
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.diag.AppLog
import java.io.File
import java.io.IOException
import java.time.Instant
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Keeps a copy of the camera's settings on the phone. An update of the camera, over the air or from
 * a card, leaves its settings alone; a factory reset and the original firmware's card do not. After
 * either the camera has a new id, and [offer] says what this phone could bring back. The owner
 * decides: a reset is never undone by itself.
 *
 * In the app's own files, which are never backed up or put on the card. No secrets
 * ([SettingsBackup.keeps]). The voice and the speed-camera list are not in it: the app sends those
 * again by itself.
 */
class SettingsKeeper(
    private val repo: CameraRepository,
    private val session: CameraSession,
    /** What the pages of Settings show: a change there is a reason to look again. */
    private val shown: StateFlow<SettingsDoc?>,
    private val dir: File,
    private val scope: CoroutineScope,
    private val clock: () -> Instant = Instant::now,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    /** The camera shows another language than English only with its pack, so that goes first. */
    private val languages: ScreenLanguages? = null,
) {
    /** The camera has other settings than this phone kept from [from]. [settings]: how many; [picture]: also the start picture. */
    data class Offer(val from: Instant, val settings: Int, val picture: Boolean)

    /** What came back; [refused]: the labels of settings the camera did not take. */
    data class Restored(val settings: Int, val picture: Boolean, val refused: List<String>)

    private val backupFile get() = File(dir, "settings.json")
    private val pictureFile get() = File(dir, "start-picture.bin")
    private val lock = Mutex()
    private val _offer = MutableStateFlow<Offer?>(null)
    val offer: StateFlow<Offer?> = _offer.asStateFlow()
    private val _read = MutableStateFlow<SettingsDoc?>(null)
    /** The camera's settings as this last read them: after each connection, and after a change. */
    val read: StateFlow<SettingsDoc?> = _read.asStateFlow()

    fun start() {
        scope.launch {
            combine(session.connection, session.features, session.paired, shown) { c, f, p, d ->
                if (c is ConnectionState.Connected && Feature.SETTINGS in f && p != null) Triple(p.cameraId, f, d) else null
            }.distinctUntilChanged().collectLatest { ready ->
                if (ready == null) { _offer.value = null; return@collectLatest }
                // Several changes in a row are one look.
                delay(SETTLE_MS)
                try {
                    look()
                } catch (e: CameraApiException) {
                    AppLog.w(TAG, "settings not kept: ${e.code}")
                } catch (e: IOException) {
                    AppLog.w(TAG, "settings not kept: $e")
                }
            }
        }
    }

    /** One look: updates the copy, or makes the [offer] when the copy is from before a reset. */
    suspend fun look() = lock.withLock {
        val id = session.paired.value?.cameraId ?: return@withLock
        val now = fetch()
        val kept = withContext(io) { load() }
        if (kept == null || kept.cameraId == id) {
            _offer.value = null
            keep(id, now, kept)
            return@withLock
        }
        val settings = kept.missingFrom(now).size
        val picture = pictureToRestore(kept) != null
        if (settings == 0 && !picture) {
            _offer.value = null
            keep(id, now, kept)
        } else {
            _offer.value = Offer(kept.at, settings, picture)
        }
    }

    private suspend fun fetch(): SettingsDoc = repo.settings().also { _read.value = it }

    /** Brings the settings back. Throws when the camera can't be reached; the offer then stays. */
    suspend fun restore(): Restored = lock.withLock {
        val id = session.paired.value?.cameraId
        val kept = withContext(io) { load() }
        if (id == null || kept == null) return@withLock Restored(0, false, emptyList())
        var now = fetch()
        val wanted = kept.missingFrom(now)
        // Together when the camera takes it: some values are judged as a set (the shares of the card).
        if (wanted.isNotEmpty() && !sent(wanted)) wanted.forEach { (k, v) -> sent(mapOf(k to v)) }
        now = fetch()
        // One value can move others, or be refused until another is in place: once more, one at a time.
        val left = kept.missingFrom(now)
        if (left.isNotEmpty()) {
            left.forEach { (k, v) -> sent(mapOf(k to v)) }
            now = fetch()
        }
        val refused = kept.missingFrom(now).keys
        val picture = pictureToRestore(kept)?.let { repo.setStartPicture(it); true } ?: false
        keep(id, now, kept)
        _offer.value = null
        Restored((wanted.keys - refused).size, picture, now.schema.filter { it.id in refused }.map { it.label })
    }

    /** False: the camera refused the values. */
    private suspend fun sent(values: Map<String, String>): Boolean = try {
        values[ScreenLanguages.SETTING]?.let { languages?.prepare(it) }
        repo.updateSettings(values)
        true
    } catch (e: CameraApiException) {
        if (e.httpStatus !in 400..499 || e.httpStatus == 401) throw e
        false
    }

    /** The camera's settings as they are now are the ones to keep. */
    suspend fun startFresh() = lock.withLock {
        val id = session.paired.value?.cameraId ?: return@withLock
        val now = fetch()
        withContext(io) { pictureFile.delete() }
        keep(id, now, null)
        _offer.value = null
    }

    /** The start picture this phone sent, if it is the one the camera calls [id]. */
    suspend fun picture(id: String?): ByteArray? = withContext(io) {
        if (id == null || !pictureFile.exists()) null else pictureFile.readBytes().takeIf { StartPictureFile.id(it) == id }
    }

    /** After the camera took [file] as its start picture, or null for its own start screen. */
    suspend fun pictureChanged(file: ByteArray?) = lock.withLock {
        withContext(io) {
            if (file == null) pictureFile.delete() else write(pictureFile, file)
            // Before a reset's offer is answered the copy is still the old camera's.
            val kept = load()
            if (kept != null && kept.cameraId == session.paired.value?.cameraId) save(kept.copy(pictureId = file?.let(StartPictureFile::id)))
        }
    }

    private suspend fun pictureToRestore(kept: SettingsBackup): ByteArray? {
        if (kept.pictureId == null || Feature.START_PICTURE !in session.features.value) return null
        val file = picture(kept.pictureId) ?: return null
        return file.takeIf { repo.startPicture().id != kept.pictureId }
    }

    private suspend fun keep(id: String, now: SettingsDoc, before: SettingsBackup?) = withContext(io) {
        val fresh = SettingsBackup.of(id, now, clock(), if (pictureFile.exists()) StartPictureFile.id(pictureFile.readBytes()) else null)
        // What the camera leaves out for the moment (its screen's settings while that restarts) stays.
        val all = fresh.copy(values = before?.values.orEmpty() + fresh.values)
        if (before == null || all.copy(at = before.at) != before) save(all)
    }

    private fun load(): SettingsBackup? = if (backupFile.exists()) SettingsBackup.decode(backupFile.readText()) else null

    private fun save(b: SettingsBackup) = write(backupFile, b.encode().toByteArray())

    private fun write(to: File, bytes: ByteArray) {
        dir.mkdirs()
        val tmp = File(dir, to.name + ".tmp")
        tmp.writeBytes(bytes)
        if (!tmp.renameTo(to)) throw IOException("cannot write ${to.name}")
    }

    private companion object {
        const val TAG = "DttKeeper"
        const val SETTLE_MS = 2_000L
    }
}
