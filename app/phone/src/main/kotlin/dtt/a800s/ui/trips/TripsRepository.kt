package dtt.a800s.ui.trips

import dtt.a800s.camera.CameraRepository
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

    init {
        scope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) cache = null }
        }
    }

    suspend fun trips(): List<Trips.Trip> = mutex.withLock {
        cache ?: withContext(Dispatchers.Default) {
            val logs = repo.gpsLogs()
            val points = logs.flatMap { repo.gpsTrack(it.name) }
            Trips.compute(points, places)
        }.also { cache = it }
    }
}
