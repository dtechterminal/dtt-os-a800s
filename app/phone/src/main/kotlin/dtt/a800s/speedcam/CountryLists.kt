package dtt.a800s.speedcam

import dtt.a800s.diag.AppLog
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
import kotlinx.serialization.json.Json
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest

/** `index.json` of the lists by country (tools/speedcamgen/README.md). */
@Serializable
data class CountryIndex(val format: String, val v: Int, val checked: String = "", val countries: List<CountryEntry> = emptyList()) {
    fun of(code: String): CountryEntry? = countries.firstOrNull { it.code == code }
}

@Serializable
data class CountryEntry(
    /** ISO 3166-1 alpha-2. */
    val code: String,
    val cameras: Int,
    /** The day of its data, `YYYY-MM-DD`. */
    val updated: String,
    val sha256: String,
    /** The middle of its cameras: latitude, longitude. */
    val center: List<Double> = emptyList(),
)

/** Why the last check failed; the section words it. */
@Serializable
enum class ListError { NONE_YET, OFFLINE, SERVER, BAD_FILE }

/** What the phone knows of the lists by country; kept in `files/speedcams/countries/state.json`. */
@Serializable
data class CountryListsState(
    val index: CountryIndex? = null,
    val validators: Validators? = null,
    /** The files on the phone, each with its entry when it was fetched. */
    val held: Map<String, CountryEntry> = emptyMap(),
    val lastCheckMs: Long? = null,
    val lastSuccessMs: Long? = null,
    val failures: Int = 0,
    val nextAttemptMs: Long? = null,
    val error: ListError? = null,
)

/**
 * The speed cameras of the countries outside India: static files made from OpenStreetMap once a
 * week by this project (`.github/workflows/speedcams.yml`). The phone asks for the index
 * conditionally, then only for the files of the chosen countries whose checksum changed; the
 * server learns which countries, never where the phone is. Timing and backing off as for
 * netbus.in ([NetbusPolicy]).
 */
class CountryLists(
    private val http: NetbusHttp,
    private val dir: File,
    /** The folder of the files, with a slash at its end. */
    private val base: String,
    private val clock: () -> Long = System::currentTimeMillis,
    private val io: CoroutineDispatcher = Dispatchers.IO,
) {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    private val mutex = Mutex()
    private val stateFile = File(dir, "state.json")
    private val _state = MutableStateFlow(readState())
    val state: StateFlow<CountryListsState> = _state.asStateFlow()
    private val _checking = MutableStateFlow(false)
    val checking: StateFlow<Boolean> = _checking.asStateFlow()

    private fun file(code: String) = File(dir, "$code.json")

    /** The cameras of [code] on the phone; empty when it has none. Blocking. */
    fun cameras(code: String): List<Speedcam> {
        val f = file(code).takeIf { it.isFile && code in _state.value.held } ?: return emptyList()
        val read = f.inputStream().buffered().use(Netbus::readLayer)
        return read.records.records.mapNotNull { SpeedcamConvert.camera(it, SpeedcamConvert.LAYER_OSM) }
    }

    /** The chosen countries' new files, and the index when it is due. Files of other countries go. */
    suspend fun refresh(codes: List<String>, trigger: Trigger): RefreshOutcome = mutex.withLock {
        val now = clock()
        val st = _state.value
        val skip = NetbusPolicy.skip(NetbusState(lastCheckMs = st.lastCheckMs, lastSuccessMs = st.lastSuccessMs, nextAttemptMs = st.nextAttemptMs), trigger, now)
        // A country chosen just now does not wait for the next check.
        val missing = codes.any { stale(st, it) } && (trigger == Trigger.MANUAL || st.nextAttemptMs == null || now >= st.nextAttemptMs)
        if (skip != null && !missing) return RefreshOutcome.Skipped(skip)
        _checking.value = true
        try {
            withContext(io) { check(codes, now, askIndex = skip == null) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: SerializationException) {
            fail(now, ListError.BAD_FILE, null, e.javaClass.simpleName)
        } catch (e: IOException) {
            fail(now, ListError.OFFLINE, null, e.message ?: e.javaClass.simpleName)
        } catch (e: IllegalStateException) {
            fail(now, ListError.BAD_FILE, null, e.message.orEmpty())
        } finally {
            _checking.value = false
        }
    }

    private fun stale(st: CountryListsState, code: String): Boolean {
        val e = st.index?.of(code) ?: return false
        return st.held[code]?.sha256 != e.sha256 || !file(code).isFile
    }

    private suspend fun check(codes: List<String>, now: Long, askIndex: Boolean): RefreshOutcome {
        if (askIndex) {
            val st = _state.value
            when (val a = http.get(base + INDEX, Conditional.headers(st.validators, st.index != null)) { readAll(it, MAX_INDEX_BYTES) }) {
                HttpAnswer.NotModified -> Unit
                is HttpAnswer.Failed -> return failed(now, a)
                is HttpAnswer.Ok -> {
                    val index = json.decodeFromString(CountryIndex.serializer(), a.value.decodeToString())
                    check(index.format == FORMAT && index.v == 1 && index.countries.all { CODE.matches(it.code) }) { "index.json is not one" }
                    save(st.copy(index = index, validators = a.validators))
                }
            }
        }
        var changed = false
        for (code in codes) {
            if (!stale(_state.value, code)) continue
            val entry = _state.value.index?.of(code) ?: continue
            val bytes = when (val a = http.get("$base$code.json", emptyMap()) { readAll(it, MAX_FILE_BYTES) }) {
                is HttpAnswer.Ok -> a.value
                is HttpAnswer.Failed -> return failed(now, a)
                HttpAnswer.NotModified -> error("$code: 304 to an unconditional request")
            }
            // Also when the server's copies of the index and the file are of different weeks.
            check(sha256(bytes) == entry.sha256) { "$code.json is not the file of the index" }
            write(file(code), bytes)
            save(_state.value.let { it.copy(held = it.held + (code to entry)) })
            changed = true
        }
        val st = _state.value
        val keep = st.held.filterKeys { it in codes && (st.index == null || st.index.of(it) != null) }
        (st.held.keys - keep.keys).forEach { file(it).delete() }
        val checked = if (askIndex) st.copy(lastCheckMs = now, lastSuccessMs = now) else st
        save(checked.copy(held = keep, failures = 0, nextAttemptMs = null, error = null))
        return if (changed) RefreshOutcome.Updated(st.index?.checked.orEmpty(), keep.values.sumOf { it.cameras }) else RefreshOutcome.Unchanged
    }

    private fun failed(now: Long, a: HttpAnswer.Failed): RefreshOutcome =
        fail(now, if (a.status == 404) ListError.NONE_YET else ListError.SERVER, a.retryAfterS, "HTTP ${a.status}")

    private fun fail(now: Long, error: ListError, retryAfterS: Long?, detail: String): RefreshOutcome {
        val st = _state.value
        val failures = st.failures + 1
        val retryAt = now + NetbusPolicy.backoffMs(failures, retryAfterS)
        AppLog.w(TAG, "lists by country: $error ($detail), $failures in a row")
        save(st.copy(lastCheckMs = now, failures = failures, nextAttemptMs = retryAt, error = error))
        return RefreshOutcome.Failed(detail, retryAt)
    }

    private fun readState(): CountryListsState =
        runCatching { if (stateFile.isFile) json.decodeFromString(CountryListsState.serializer(), stateFile.readText()) else null }.getOrNull() ?: CountryListsState()

    private fun save(s: CountryListsState) {
        write(stateFile, json.encodeToString(CountryListsState.serializer(), s).toByteArray())
        _state.value = s
    }

    private fun write(f: File, bytes: ByteArray) {
        dir.mkdirs()
        val tmp = File(dir, f.name + ".tmp")
        tmp.writeBytes(bytes)
        if (!tmp.renameTo(f)) {
            tmp.copyTo(f, overwrite = true)
            tmp.delete()
        }
    }

    companion object {
        private const val TAG = "CountryLists"
        const val INDEX = "index.json"
        const val FORMAT = "dtt-speedcam-index"
        /** The branch the weekly job writes; plain files, no API. */
        const val BRANCH = "speedcam-data"
        private val CODE = Regex("[A-Z]{2}")
        /** Far above what the files are (all countries' index 40 kB, the largest file about 1 MB). */
        private const val MAX_INDEX_BYTES = 1 shl 20
        private const val MAX_FILE_BYTES = 16 shl 20

        fun base(repo: String) = "https://raw.githubusercontent.com/$repo/$BRANCH/"

        private fun readAll(input: InputStream, max: Int): ByteArray {
            val out = ByteArrayOutputStream()
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) return out.toByteArray()
                check(out.size() + n <= max) { "over ${max shr 20} MB" }
                out.write(buf, 0, n)
            }
        }

        internal fun sha256(b: ByteArray): String = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }
    }
}
