package dtt.a800s.ui.trips

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.time.Duration
import java.time.Instant

/**
 * Trips computed on the phone from the camera's GPS logs (PLAN §7), cached per connection. Each
 * log's fixes come from [CameraRepository.gpsTrack]: dtt-core downloads the raw `GPSData*.txt`
 * and parses it on the phone (`gpsLogs` + `gpsLog`); the simulated camera parses its own logs.
 * Trip splitting and hard-brake detection are [Trips] (dtt-core does not compute trips yet, D12).
 *
 * The A800S keeps one log for days (62 MB on the lab card, about 80 s to fetch over its Wi-Fi), so
 * each log's fixes are kept for the process and fetched again only when its size or time changes;
 * a new connection only redoes the trips. The kept fixes drop the columns trips don't use.
 *
 * Trips worked out before a clip ended say nothing about it, so [placeOf] lists the logs again for
 * a later clip, at most once a minute: the log being written is fetched whole each time.
 */
class TripsRepository(
    private val repo: CameraRepository,
    session: CameraSession,
    private val scope: CoroutineScope,
    /** Named places for trip ends. The simulated camera's; a real build has none yet. */
    var places: List<Trips.Place> = emptyList(),
    private val clock: () -> Instant = Instant::now,
) {
    /** What the logs say: the drives, and all fixes in [runs] ([Trips.runs]), also of a car that stood still. */
    class Known(val trips: List<Trips.Trip>, val runs: List<List<GpsLines.Line.Point>>) {
        /** The last fix, Unix seconds: the car may have moved after it. */
        val lastFixS: Long? = runs.maxOfOrNull { it.last().t }
    }

    /** What was [known] as of [listedAt], when the camera listed [logs]. */
    private class Read(val known: Known, val logs: List<GpsLog>, val listedAt: Instant)

    private val mutex = Mutex()
    @Volatile private var cache: Read? = null
    /** When the logs were last read again for a later clip, or that failed. */
    private var rereadAt: Instant? = null
    /** The last trips worked out, kept across connections for screens without a link (A35). */
    @Volatile private var last: Known? = null
    /** Counts up when the camera is forgotten: a read begun before that is not kept. */
    @Volatile private var era = 0
    private val fixes = HashMap<String, Pair<GpsLog, List<GpsLines.Line.Point>>>()

    init {
        scope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) cache = null }
        }
    }

    // Outside the lock, so nobody who only wants the known trips waits for a clip's new read.
    suspend fun trips(): List<Trips.Trip> = (cache ?: mutex.withLock { cache ?: read(null) }).known.trips

    /** The trips from the logs as they are now; [old] still stands when they have not changed. */
    private suspend fun read(old: Read?): Read {
        val asOf = era
        return withContext(Dispatchers.Default) {
            val at = clock()
            val logs = repo.gpsLogs()
            if (old != null && logs == old.logs) return@withContext Read(old.known, logs, at)
            fixes.keys.retainAll(logs.map { it.name }.toSet())
            val points = logs.flatMap { log ->
                fixes[log.name]?.takeIf { it.first == log }?.second
                    ?: repo.gpsTrack(log.name).map { it.copy(aux = emptyList(), clip = null) }.also { fixes[log.name] = log to it }
            }
            val runs = Trips.runs(points)
            Read(Known(Trips.compute(runs, places), runs), logs, at)
        }.also { if (era == asOf) { cache = it; last = it.known } }
    }

    /**
     * Where the car was during a clip from [fromS] to [toS] (Unix seconds), or null when the logs
     * don't say. "Parked" needs logs read after the clip that hold a fix from its time on, unless
     * the camera itself recorded the clip [parked] (parking mode, often without GPS indoors): else
     * the car may have driven since the last trip they know.
     */
    suspend fun placeOf(fromS: Long, toS: Long, parked: Boolean): TrackGeo.ClipPlace? {
        val r = mutex.withLock {
            val known = cache ?: read(null)
            val now = clock()
            val again = rereadAt
            if (known.listedAt.epochSecond >= toS || (again != null && Duration.between(again, now) < REREAD_EVERY)) known
            else try { read(known) } finally { rereadAt = clock() }
        }
        val place = TrackGeo.clipPlace(r.known.trips, fromS, toS, r.known.runs) ?: return null
        if (!place.parked) return place
        val told = parked || ((r.known.lastFixS ?: 0L) >= fromS)
        return place.takeIf { told && r.listedAt.epochSecond >= toS }
    }

    /** The trips last worked out in this process, without asking the camera; null if none yet. */
    fun cached(): List<Trips.Trip>? = last?.trips

    /** The same with the fixes of a car that stood still. */
    fun known(): Known? = last

    /** The camera was forgotten: its trips and fixes go. */
    fun forget() {
        era++
        cache = null
        last = null
        scope.launch { mutex.withLock { fixes.clear() } }
    }

    private companion object {
        val REREAD_EVERY: Duration = Duration.ofMinutes(1)
    }
}
