package dtt.a800s.speedcam

import android.content.Context
import android.telephony.TelephonyManager
import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.logic.PhoneCountry
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.io.File
import java.io.InputStream
import java.time.Instant
import java.util.Locale

/** One country in the list for the camera: [sent] of its [total] cameras. */
@Serializable
data class CountryPart(val code: String, val total: Int, val sent: Int)

/** The owner's countries and the list made of them; kept in `files/speedcams/world/world.json`. */
@Serializable
data class WorldRecord(
    /** ISO codes; null until the first check picks the phone's own country. */
    val chosen: List<String>? = null,
    val version: String? = null,
    val count: Int = 0,
    val parts: List<CountryPart> = emptyList(),
    val sources: List<StoredSource> = emptyList(),
    /** What the list was made of; the same again is not made again. */
    val madeOf: String? = null,
)

/** Which cameras go when the chosen countries have more than the camera holds. */
object SpeedcamFit {
    class Country(val code: String, val cameras: List<Speedcam>) {
        val center: Pair<Double, Double> = median(cameras.map { it.lat }) to median(cameras.map { it.lon })

        private fun median(v: List<Double>) = if (v.isEmpty()) 0.0 else v.sorted()[v.size / 2]
    }

    /**
     * Whole countries, [home] first and then the ones nearest to it, while they fit. Of the first
     * that does not, the cameras nearest to the middle of [home]; the rest stay out.
     */
    fun fit(countries: List<Country>, home: String?, max: Int = SpeedcamLimits.MAX_CAMERAS): Pair<List<Speedcam>, List<CountryPart>> {
        val first = countries.firstOrNull { it.code == home } ?: countries.firstOrNull() ?: return emptyList<Speedcam>() to emptyList()
        fun far(lat: Double, lon: Double) = SpeedcamMerge.distanceM(first.center.first, first.center.second, lat, lon)
        val seen = HashSet<String>()
        val out = ArrayList<Speedcam>()
        val parts = countries.sortedBy { if (it === first) -1.0 else far(it.center.first, it.center.second) }.map { c ->
            // A camera on a border can be in both countries' lists.
            val cams = c.cameras.filter { it.id !in seen }
            val room = max - out.size
            val take = if (cams.size <= room) cams else cams.sortedBy { far(it.lat, it.lon) }.take(room)
            take.forEach { seen += it.id }
            out += take
            CountryPart(c.code, c.cameras.size, c.cameras.size - (cams.size - take.size))
        }
        return out.sortedBy { it.id } to parts
    }
}

/**
 * The phone's list for its camera, for any country: India from netbus.in ([NetbusRefresher]),
 * every other one from OpenStreetMap ([CountryLists]). With India alone the camera gets netbus's
 * document as before. The countries are the owner's choice; until then the phone's own (SIM,
 * then network, then language region; never its position). A camera file the owner imported
 * ([own]) goes first, and takes the place of the countries' cameras at the same spots.
 */
class WorldSpeedcams(
    val netbus: NetbusRefresher,
    val lists: CountryLists,
    private val dir: File,
    private val region: () -> String?,
    private val scope: CoroutineScope,
    private val clock: () -> Long = System::currentTimeMillis,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val max: Int = SpeedcamLimits.MAX_CAMERAS,
    val own: OwnCameras = OwnCameras(File(dir, "own"), clock, io, max),
) : LocalSpeedcams {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    private val store = SpeedcamStore(dir)
    private val recordFile = File(dir, "world.json")
    private val making = Mutex()
    private var fetching: Job? = null

    private val _record = MutableStateFlow(read())
    val record: StateFlow<WorldRecord> = _record.asStateFlow()
    private val _current = MutableStateFlow(localOf(_record.value))
    override val current: StateFlow<LocalList?> = _current.asStateFlow()
    val checking: Flow<Boolean> = combine(netbus.checking, lists.checking) { a, b -> a || b }

    /** The chosen countries. A phone that has netbus's list from before it could choose keeps India. */
    fun chosen(r: WorldRecord = _record.value): List<String> = r.chosen
        ?: if (netbus.state.value.version != null) listOf(INDIA) else listOfNotNull(home())

    /** The phone's own country, which comes first when not everything fits. */
    fun home(): String? = region()

    /** Adds or removes a country. The choice shows at once; the files are fetched when no other follows for a moment. */
    fun choose(code: String, on: Boolean) {
        val now = chosen()
        val next = if (on) (now + code).distinct() else now - code
        if (next == now) return
        _record.update { it.copy(chosen = next) }
        fetching?.cancel()
        fetching = scope.launch {
            withContext(io) { write() }
            delay(SETTLE_MS)
            make() // one that was removed goes without the network
            refresh(Trigger.MANUAL)
        }
    }

    /** The countries to choose from, when the phone has no recent index of them. */
    suspend fun loadIndex() {
        val trigger = if (lists.state.value.index == null) Trigger.MANUAL else Trigger.SCHEDULED
        lists.refresh(chosen() - INDIA, trigger)
    }

    override suspend fun refreshIfDue() {
        refresh(Trigger.SCHEDULED)
    }

    suspend fun refresh(trigger: Trigger): RefreshOutcome {
        val codes = chosen()
        if (_record.value.chosen == null && codes.isNotEmpty()) save { it.copy(chosen = codes) } // it stays, also abroad
        val before = _current.value?.version
        val done = buildList {
            if (INDIA in codes) add(netbus.refresh(trigger))
            val others = codes - INDIA
            if (others.isNotEmpty()) add(lists.refresh(others, trigger))
        }
        val made = make() // also with one source down: the other may have something new
        (done.firstOrNull { it is RefreshOutcome.Failed } ?: made)?.let { return it }
        val now = _current.value
        return when {
            now != null && now.version != before -> RefreshOutcome.Updated(now.version, now.count)
            else -> done.firstOrNull()?.takeIf { done.all { d -> d is RefreshOutcome.Skipped } } ?: RefreshOutcome.Unchanged
        }
    }

    /** [NetbusRefresher.setIncludeOther], and the list made again with it. */
    suspend fun setIncludeOther(on: Boolean) {
        netbus.setIncludeOther(on)
        make()
    }

    /** Takes the owner's camera file and makes the list with it; false when it was refused. */
    suspend fun importFile(name: String, open: () -> InputStream?): Boolean = own.import(name, open) && make() == null

    suspend fun removeFile() {
        own.remove()
        make()
    }

    override suspend fun document(): ByteArray? =
        if (onlyIndia(chosen())) netbus.document() else withContext(io) { store.document() }

    private fun onlyIndia(codes: List<String>) = codes == listOf(INDIA) && own.state.value.info == null

    private fun localOf(r: WorldRecord): LocalList? = when {
        onlyIndia(chosen(r)) -> netbus.current.value
        else -> r.version?.takeIf { store.hasDocument() }?.let { LocalList(it, r.count) }
    }

    /** Makes the camera's list from what the phone holds, when that changed. A failure keeps the last list. */
    private suspend fun make(): RefreshOutcome.Failed? = making.withLock {
        try {
            withContext(io) { makeNow() }
            null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            AppLog.w(TAG, "list not made: ${e.message ?: e.javaClass.simpleName}")
            RefreshOutcome.Failed(e.message ?: e.javaClass.simpleName, clock())
        }
    }

    private suspend fun makeNow() {
        val r = _record.value
        val codes = chosen(r)
        if (onlyIndia(codes)) {
            _current.value = netbus.current.value
            return
        }
        val held = lists.state.value.held
        val home = home()
        val file = own.state.value.info
        val madeOf = codes.joinToString(" ", postfix = " home $home" + file?.let { " file ${it.sha256} ${it.name} ${it.day}" }.orEmpty()) { c ->
            "$c:" + if (c == INDIA) netbus.current.value?.version else held[c]?.sha256
        }
        if (madeOf == r.madeOf && store.hasDocument()) {
            _current.value = localOf(r)
            return
        }
        val india = if (INDIA in codes) netbus.list() else null
        val mine = if (file != null) own.cameras() else emptyList()
        val countries = listOfNotNull(mine.takeIf { it.isNotEmpty() }?.let { SpeedcamFit.Country(OWN, it) }) + codes.mapNotNull { c ->
            val cams = SpeedcamMerge.without(if (c == INDIA) india?.first.orEmpty() else lists.cameras(c), mine)
            cams.takeIf { it.isNotEmpty() }?.let { SpeedcamFit.Country(c, it) }
        }
        if (countries.isEmpty()) {
            save { WorldRecord(it.chosen) }
            _current.value = null
            return
        }
        val (cameras, parts) = SpeedcamFit.fit(countries, if (mine.isNotEmpty()) OWN else home, max)
        val updated = codes.filter { it != INDIA }.mapNotNull { held[it]?.updated }.maxOrNull()
        val sources = SpeedcamDoc.fit(listOfNotNull(file?.source(), updated?.let { osmSource(it) }) + india?.second.orEmpty())
        val version = SpeedcamVersion.of(cameras, sources, updated)
        store.writeDocument { out -> SpeedcamDoc.write(out, version, Instant.ofEpochMilli(clock()), sources, cameras) }
        val origins = sources.map { StoredSource(it.name, it.licence, it.attribution, it.updated) }
        save { it.copy(version = version, count = cameras.size, parts = parts, sources = origins, madeOf = madeOf) }
        _current.value = localOf(_record.value)
        AppLog.i(TAG, "${cameras.size} cameras ($version) of ${parts.joinToString { "${it.code} ${it.sent}/${it.total}" }}")
    }

    private fun read(): WorldRecord =
        runCatching { if (recordFile.isFile) json.decodeFromString(WorldRecord.serializer(), recordFile.readText()) else null }.getOrNull() ?: WorldRecord()

    private suspend fun save(change: (WorldRecord) -> WorldRecord) {
        _record.update(change)
        withContext(io) { write() }
    }

    @Synchronized
    private fun write() {
        dir.mkdirs()
        val tmp = File(dir, recordFile.name + ".tmp")
        tmp.writeText(json.encodeToString(WorldRecord.serializer(), _record.value))
        if (!tmp.renameTo(recordFile)) tmp.copyTo(recordFile, overwrite = true)
    }

    companion object {
        private const val TAG = "WorldSpeedcams"
        const val INDIA = "IN"
        /** Stands for the owner's file among the countries. */
        const val OWN = "file"
        const val SETTLE_MS = 1_500L

        fun osmSource(updated: String?) = SpeedcamSource("OpenStreetMap", "ODbL 1.0", "© OpenStreetMap contributors", updated)

        /** The phone's own country: the SIM's, else the network's, else its language's region. */
        fun region(context: Context): String? {
            val tm = context.getSystemService(TelephonyManager::class.java)
            return PhoneCountry.pick(
                runCatching { tm?.simCountryIso }.getOrNull(),
                runCatching { tm?.networkCountryIso }.getOrNull(),
                Locale.getDefault().country,
            )
        }
    }
}
