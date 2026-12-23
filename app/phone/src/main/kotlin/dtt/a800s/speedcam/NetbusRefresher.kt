package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.time.Instant
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream

/** The HTTP validators kept for one file: what the server sent with the copy the phone holds. */
@Serializable
data class Validators(val etag: String? = null, val lastModified: String? = null)

/** The answer to one GET. */
sealed interface HttpAnswer<out T> {
    data class Ok<T>(val value: T, val validators: Validators) : HttpAnswer<T>
    data object NotModified : HttpAnswer<Nothing>
    data class Failed(val status: Int, val retryAfterS: Long? = null) : HttpAnswer<Nothing>
}

/** The phone's own internet (never the camera link). Transport failures throw [IOException]. */
interface NetbusHttp {
    /** GET [url] with [headers]; [read] consumes the body of a 200 (it runs on the calling thread). */
    suspend fun <T> get(url: String, headers: Map<String, String>, read: (InputStream) -> T): HttpAnswer<T>
}

/**
 * Conditional requests. The phone sends validators only for a file it still holds, so a lost
 * copy is always fetched whole. netbus sends a weak `ETag` and no `Last-Modified` (20 Dec 2026);
 * both are handled, and a weak tag is sent back as received (RFC 9110 weak comparison).
 */
object Conditional {
    fun headers(kept: Validators?, haveCopy: Boolean): Map<String, String> = buildMap {
        if (!haveCopy || kept == null) return@buildMap
        kept.etag?.takeIf { it.isNotBlank() }?.let { put("If-None-Match", it) }
        kept.lastModified?.takeIf { it.isNotBlank() }?.let { put("If-Modified-Since", it) }
    }
}

/** How often the phone asks netbus, and how it backs off. */
object NetbusPolicy {
    /** A scheduled check is skipped when the last answer is newer than this (WorkManager runs daily). */
    const val SCHEDULED_MIN_MS = 20L * 3600_000
    /** "Check now" at most once a minute. */
    const val MANUAL_MIN_MS = 60_000L
    const val BACKOFF_FIRST_MS = 3600_000L
    const val BACKOFF_MAX_MS = 24L * 3600_000
    /** A server's Retry-After is honoured up to a week. */
    const val RETRY_AFTER_MAX_MS = 7L * 24 * 3600_000

    /** The wait after [failures] failures in a row: 1 h, 2 h, 4 h, … up to a day, or the server's Retry-After if longer. */
    fun backoffMs(failures: Int, retryAfterS: Long? = null): Long {
        val n = failures.coerceAtLeast(1)
        val exp = if (n >= 6) BACKOFF_MAX_MS else (BACKOFF_FIRST_MS shl (n - 1)).coerceAtMost(BACKOFF_MAX_MS)
        val server = retryAfterS?.takeIf { it > 0 }?.let { (it * 1000).coerceAtMost(RETRY_AFTER_MAX_MS) } ?: 0
        return maxOf(exp, server)
    }

    /** Why a check should not run now, or null when it should. */
    fun skip(state: NetbusState, trigger: Trigger, nowMs: Long): String? = when (trigger) {
        Trigger.MANUAL -> state.lastCheckMs?.takeIf { nowMs - it in 0 until MANUAL_MIN_MS }?.let { "checked less than a minute ago" }
        Trigger.SCHEDULED -> when {
            state.nextAttemptMs != null && nowMs < state.nextAttemptMs -> "backing off after an error"
            state.lastSuccessMs != null && nowMs - state.lastSuccessMs in 0 until SCHEDULED_MIN_MS -> "checked recently"
            else -> null
        }
    }
}

enum class Trigger { SCHEDULED, MANUAL }

sealed interface RefreshOutcome {
    data class Skipped(val reason: String) : RefreshOutcome
    /** netbus has nothing new (304, or the same cameras). */
    data object Unchanged : RefreshOutcome
    data class Updated(val version: String, val count: Int) : RefreshOutcome
    data class Failed(val message: String, val retryAtMs: Long) : RefreshOutcome
}

@Serializable
data class StoredSource(val name: String, val licence: String, val attribution: String, val updated: String? = null) {
    fun toSource() = SpeedcamSource(name, licence, attribution, updated)
}

/** What the phone knows about its netbus copy; kept in `files/speedcams/state.json`. */
@Serializable
data class NetbusState(
    val attribution: Validators? = null,
    val layers: Map<String, Validators> = emptyMap(),
    /** netbus's `updated` of the list the phone holds. */
    val updated: String? = null,
    val version: String? = null,
    val count: Int = 0,
    /** When the phone built the list it holds (epoch ms). */
    val fetchedAtMs: Long? = null,
    val sources: List<StoredSource> = emptyList(),
    val lastCheckMs: Long? = null,
    val lastSuccessMs: Long? = null,
    val failures: Int = 0,
    val nextAttemptMs: Long? = null,
    val lastError: String? = null,
    /**
     * Send `other` cameras too (netbus `warning_zone`: OSM traffic-surveillance cameras, low
     * confidence). Off by default (owner, 20 Dec 2026); the camera's own `speedcam_types` cannot
     * leave them out, so the phone does.
     */
    val includeOther: Boolean = false,
    /** `other` cameras in netbus's data at the last build, sent or not. */
    val otherCount: Int = 0,
)

/** The list ready for the camera. */
data class LocalList(val version: String, val count: Int)

/** The phone's copy of the list for its camera. Implemented by [WorldSpeedcams] and [NetbusRefresher]; tests stub it. */
interface LocalSpeedcams {
    val current: StateFlow<LocalList?>
    /** The gzipped `dtt-speedcams` document of [current], or null when there is none. */
    suspend fun document(): ByteArray?

    /**
     * Fetches the list now when a scheduled check would run (none yet, or the last one is older
     * than [NetbusPolicy.SCHEDULED_MIN_MS], and not backing off); otherwise does nothing.
     */
    suspend fun refreshIfDue() {}
}

/**
 * Keeps the phone's copy of netbus.in's speed cameras: checks `attribution.json` (conditionally),
 * and only when it changed fetches the layer files (conditionally too), applies netbus's
 * suppression list, merges the layers, and writes the camera's document. A failed check leaves
 * the copy as it was and backs off ([NetbusPolicy]).
 */
class NetbusRefresher(
    private val http: NetbusHttp,
    private val store: SpeedcamStore,
    private val clock: () -> Long = System::currentTimeMillis,
    private val io: CoroutineDispatcher = Dispatchers.IO,
) : LocalSpeedcams {
    private val mutex = Mutex()
    private val _state = MutableStateFlow(store.readState())
    val state: StateFlow<NetbusState> = _state.asStateFlow()
    private val _checking = MutableStateFlow(false)
    val checking: StateFlow<Boolean> = _checking.asStateFlow()
    private val _current = MutableStateFlow(localOf(_state.value))
    override val current: StateFlow<LocalList?> = _current.asStateFlow()

    override suspend fun document(): ByteArray? = withContext(io) { store.document() }

    override suspend fun refreshIfDue() {
        refresh(Trigger.SCHEDULED)
    }

    /** The cameras of [current] and their sources, for a list with other countries ([WorldSpeedcams]); null when there are none. */
    suspend fun list(): Pair<List<Speedcam>, List<SpeedcamSource>>? = mutex.withLock {
        withContext(io) {
            val st = _state.value
            val attribution = store.attributionFile.takeIf { it.isFile && localOf(st) != null }?.inputStream()?.use(Netbus::readAttribution)
            val layers = attribution?.layers.orEmpty().filter { it.layer in Netbus.KNOWN_LAYERS && store.layerFile(it.layer).isFile }
            if (attribution == null || layers.isEmpty()) null
            else build(attribution, layers, st.includeOther) { store.layerFile(it) }.let { it.cameras to it.sources }
        }
    }

    private fun localOf(s: NetbusState): LocalList? = s.version?.takeIf { store.hasDocument() }?.let { LocalList(it, s.count) }

    suspend fun refresh(trigger: Trigger): RefreshOutcome = mutex.withLock {
        val now = clock()
        NetbusPolicy.skip(_state.value, trigger, now)?.let { return RefreshOutcome.Skipped(it) }
        _checking.value = true
        try {
            withContext(io) { check(now) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            fail(now, describe(e), null, e.toString())
        } finally {
            _checking.value = false
        }
    }

    private suspend fun check(now: Long): RefreshOutcome {
        val st = _state.value
        val haveList = localOf(st) != null && store.attributionFile.exists()
        val attrHeaders = Conditional.headers(st.attribution, haveList)
        val attr = when (val a = http.get(Netbus.BASE + Netbus.ATTRIBUTION, attrHeaders) { input -> ByteArrayOutputStream().also { copyLimited(input, it, MAX_ATTRIBUTION_BYTES, Netbus.ATTRIBUTION) }.toByteArray() }) {
            HttpAnswer.NotModified -> return succeeded(st.copy(lastCheckMs = now), now, RefreshOutcome.Unchanged)
            is HttpAnswer.Failed -> return fail(now, tr("netbus.in answered {0}", a.status), a.retryAfterS, "HTTP ${a.status}")
            is HttpAnswer.Ok -> a
        }
        val attribution = Netbus.readAttribution(attr.value.inputStream())
        val layers = attribution.layers.filter { it.layer in Netbus.KNOWN_LAYERS }
        check(layers.isNotEmpty()) { tr("attribution.json names no known layer") }

        // Each layer conditionally: a 304 reuses the phone's copy. New copies go to .part files and
        // replace the old ones only when the whole list was built.
        val validators = HashMap<String, Validators>()
        val parts = HashMap<String, File>()
        try {
            for (l in layers) {
                val file = Netbus.fileOf(l) ?: continue
                val copy = store.layerFile(l.layer)
                val part = store.partFile(l.layer)
                val headers = Conditional.headers(st.layers[l.layer], copy.exists())
                when (val a = http.get(Netbus.BASE + file, headers) { input -> GZIPOutputStream(part.outputStream()).use { copyLimited(input, it, MAX_LAYER_BYTES, file) } }) {
                    HttpAnswer.NotModified -> validators[l.layer] = st.layers[l.layer] ?: Validators()
                    is HttpAnswer.Failed -> return fail(now, tr("netbus.in answered {0} for {1}", a.status, file), a.retryAfterS, "HTTP ${a.status} for $file")
                    is HttpAnswer.Ok -> {
                        validators[l.layer] = a.validators
                        parts[l.layer] = part
                    }
                }
            }
            val built = build(attribution, layers, st.includeOther) { layer -> parts[layer] ?: store.layerFile(layer) }
            val version = SpeedcamVersion.of(built.cameras, built.sources, attribution.updated)
            if (version != st.version || !store.hasDocument()) {
                store.writeDocument { out -> SpeedcamDoc.write(out, version, Instant.ofEpochMilli(now), built.sources, built.cameras) }
            }
            parts.forEach { (layer, part) -> store.commit(part, store.layerFile(layer)) }
            store.writeAttribution(attr.value)
            val changed = version != st.version
            val next = st.copy(
                attribution = attr.validators, layers = validators, updated = attribution.updated,
                version = version, count = built.cameras.size, otherCount = built.others,
                fetchedAtMs = if (changed || st.fetchedAtMs == null) now else st.fetchedAtMs,
                sources = built.sources.map { StoredSource(it.name, it.licence, it.attribution, it.updated) },
                lastCheckMs = now,
            )
            AppLog.i(TAG, "netbus: ${built.cameras.size} cameras ($version); ${built.others} other${if (st.includeOther) "" else " left out"}, ${built.suppressed} superseded, ${built.duplicates} duplicates, ${built.skipped} unreadable")
            return succeeded(next, now, if (changed) RefreshOutcome.Updated(version, built.cameras.size) else RefreshOutcome.Unchanged)
        } finally {
            // Also the one a failed download left half written.
            layers.forEach { store.partFile(it.layer).delete() }
        }
    }

    /**
     * Sends `other` cameras or not. Rebuilds the list from the phone's copies of netbus's files,
     * without the network (the camera then gets it as any new list); before the first download it
     * only stores the choice.
     */
    suspend fun setIncludeOther(on: Boolean): RefreshOutcome = mutex.withLock {
        val st = _state.value
        if (st.includeOther == on) return RefreshOutcome.Unchanged
        val chosen = st.copy(includeOther = on)
        withContext(io) {
            val attribution = store.attributionFile.takeIf { it.isFile }?.inputStream()?.use { runCatching { Netbus.readAttribution(it) }.getOrNull() }
            val layers = attribution?.layers.orEmpty().filter { it.layer in Netbus.KNOWN_LAYERS }
            if (attribution == null || layers.isEmpty() || layers.any { !store.layerFile(it.layer).isFile }) {
                save(chosen)
                return@withContext RefreshOutcome.Unchanged
            }
            try {
                val built = build(attribution, layers, on) { store.layerFile(it) }
                val version = SpeedcamVersion.of(built.cameras, built.sources, attribution.updated)
                val fetched = Instant.ofEpochMilli(st.fetchedAtMs ?: clock())
                store.writeDocument { out -> SpeedcamDoc.write(out, version, fetched, built.sources, built.cameras) }
                save(chosen.copy(version = version, count = built.cameras.size, otherCount = built.others))
                if (version != st.version) RefreshOutcome.Updated(version, built.cameras.size) else RefreshOutcome.Unchanged
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                save(chosen) // the old document stays; the next netbus change builds with the new choice
                RefreshOutcome.Failed(describe(e), clock())
            }
        }
    }

    private class Built(val cameras: List<Speedcam>, val sources: List<SpeedcamSource>, val suppressed: Int, val duplicates: Int, val skipped: Int, val others: Int)

    private fun build(attribution: NetbusAttribution, layers: List<NetbusLayerInfo>, includeOther: Boolean, fileOf: (String) -> File): Built {
        var skipped = 0
        val byLayer = layers.associate { l ->
            val read = GZIPInputStream(fileOf(l.layer).inputStream().buffered()).use(Netbus::readLayer)
            skipped += read.skipped
            val contractLayer = if (l.layer == Netbus.LAYER_GOVT) SpeedcamConvert.LAYER_GOVT else SpeedcamConvert.LAYER_OSM
            l.layer to read.records.records.mapNotNull { SpeedcamConvert.camera(it, contractLayer) }
        }
        val merged = SpeedcamMerge.merge(
            byLayer[Netbus.LAYER_GOVT].orEmpty(), byLayer[Netbus.LAYER_OSM].orEmpty(),
            attribution.suppression?.osmIdsSupersededByGovt.orEmpty().toSet(),
        )
        // After merging, so a government camera still absorbs its OSM twin of any type.
        val others = merged.cameras.count { it.type == "other" }
        val cameras = if (includeOther) merged.cameras else merged.cameras.filter { it.type != "other" }
        check(cameras.isNotEmpty()) { tr("netbus.in's files have no usable cameras") }
        return Built(cameras, sourcesOf(attribution, layers), merged.suppressed, merged.duplicates, skipped, others)
    }

    private fun succeeded(next: NetbusState, now: Long, outcome: RefreshOutcome): RefreshOutcome {
        save(next.copy(lastCheckMs = now, lastSuccessMs = now, failures = 0, nextAttemptMs = null, lastError = null))
        return outcome
    }

    /** [message] is for the user; [log] is the same in English. */
    private fun fail(now: Long, message: String, retryAfterS: Long?, log: String): RefreshOutcome.Failed {
        val st = _state.value
        val failures = st.failures + 1
        val retryAt = now + NetbusPolicy.backoffMs(failures, retryAfterS)
        AppLog.w(TAG, "netbus check failed ($failures in a row): $log")
        save(st.copy(lastCheckMs = now, failures = failures, nextAttemptMs = retryAt, lastError = message))
        return RefreshOutcome.Failed(message, retryAt)
    }

    private fun save(s: NetbusState) {
        store.writeState(s)
        _state.value = s
        _current.value = localOf(s)
    }

    private fun describe(e: Exception): String = when (e) {
        is SerializationException -> tr("netbus.in sent a file this app can't read")
        is IOException -> tr("Couldn't reach netbus.in ({0})", e.message ?: e.javaClass.simpleName)
        else -> e.message ?: e.javaClass.simpleName
    }

    companion object {
        private const val TAG = "NetbusRefresher"
        /** Far above netbus's files (a few MB): a server that keeps sending must not fill the phone. */
        const val MAX_ATTRIBUTION_BYTES = 4L shl 20
        const val MAX_LAYER_BYTES = 32L shl 20

        /** Copies [input] to [out]; a body over [max] bytes fails the check. */
        private fun copyLimited(input: InputStream, out: OutputStream, max: Long, name: String) {
            val buf = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) return
                total += n
                check(total <= max) { tr("netbus.in's {0} is over {1} MB", name, max shr 20) }
                out.write(buf, 0, n)
            }
        }

        /** The credits each layer's licence asks for, as the camera and the app show them. */
        fun sourcesOf(attribution: NetbusAttribution, layers: List<NetbusLayerInfo>): List<SpeedcamSource> = SpeedcamDoc.fit(
            layers.map { l ->
                SpeedcamSource(
                    name = if (l.layer == Netbus.LAYER_GOVT) "netbus.in government-verified layer" else "netbus.in OpenStreetMap layer",
                    licence = l.license ?: if (l.layer == Netbus.LAYER_OSM) "ODbL 1.0" else "",
                    attribution = l.attribution ?: if (l.layer == Netbus.LAYER_OSM) "© OpenStreetMap contributors" else "",
                    updated = l.snapshot ?: attribution.updated,
                )
            },
        )
    }
}
