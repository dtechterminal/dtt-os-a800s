package dtt.a800s.ui.trips

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Trips computed on the phone from the camera's GPS logs (PLAN §7), cached per connection. Each
 * log's fixes come from [CameraRepository.gpsTrack]: dtt-core downloads the raw `GPSData*.txt`
 * and parses it on the phone (`gpsLogs` + `gpsLog`); the simulated camera parses its own logs.
 * Trip splitting and hard-brake detection are [Trips] (dtt-core does not compute trips yet, D12).
 *
 * The A800S keeps one log for days (62 MB on the lab card, about 80 s to fetch over its Wi-Fi), so
 * each log's fixes are kept for the process and fetched again only when its size or time changes;
 * a new connection only redoes the trips. The kept fixes drop the columns trips don't use.
 */
class TripsRepository(
    private val repo: CameraRepository,
    session: CameraSession,
    scope: CoroutineScope,
    /** Named places for trip ends. The simulated camera's; a real build has none yet. */
    var places: List<Trips.Place> = emptyList(),
) {
    private val mutex = Mutex()
    private var cache: List<Trips.Trip>? = null
    /** The last trips worked out, kept across connections for screens without a link (A35). */
    @Volatile private var last: List<Trips.Trip>? = null
    private val fixes = HashMap<String, Pair<GpsLog, List<GpsLines.Line.Point>>>()

    init {
        scope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) cache = null }
        }
    }

    suspend fun trips(): List<Trips.Trip> = mutex.withLock {
        cache ?: withContext(Dispatchers.Default) {
            val logs = repo.gpsLogs()
            fixes.keys.retainAll(logs.map { it.name }.toSet())
            val points = logs.flatMap { log ->
                fixes[log.name]?.takeIf { it.first == log }?.second
                    ?: repo.gpsTrack(log.name).map { it.copy(aux = emptyList(), clip = null) }.also { fixes[log.name] = log to it }
            }
            Trips.compute(points, places)
        }.also { cache = it; last = it }
    }

    /** The trips last worked out in this process, without asking the camera; null if none yet. */
    fun cached(): List<Trips.Trip>? = last
}
