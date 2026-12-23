package dtt.a800s.ui.perf

import android.content.Context
import androidx.core.content.edit
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PowerUnit
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.i18n.tr
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * A car in the garage. Kept on the phone only: the camera knows nothing about the car, so the
 * power estimate (which needs the mass) is worked out here from the camera's trace.
 */
@Serializable
data class Vehicle(
    val id: String,
    val name: String,
    val massKg: Double = 1500.0,
    /** `fwd`, `rwd`, `awd`. */
    val drivetrain: String = "rwd",
    /** `na`, `turbo`, `supercharged`, `twin_turbo`, `electric`, `hybrid`. */
    val intake: String = "na",
    val year: Int? = null,
    /** Frontal area × drag coefficient, m². */
    val cdA: Double = 0.7,
    val crr: Double = 0.012,
    /** Drivetrain loss, percent of engine power. */
    val lossPct: Double = 15.0,
    val notes: String = "",
) {
    fun physics(): PerfMath.Vehicle = PerfMath.Vehicle(massKg, cdA, crr, lossPct / 100)

    val summary: String
        get() = listOfNotNull(year?.toString(), "${massKg.toInt()} kg", drivetrain.uppercase(), INTAKES[intake]).joinToString(" · ")

    companion object {
        val DRIVETRAINS = linkedMapOf("fwd" to "FWD", "rwd" to "RWD", "awd" to "AWD")
        val INTAKES: Map<String, String>
            get() = linkedMapOf(
                "na" to tr("Natural"), "turbo" to tr("Turbo"), "twin_turbo" to tr("Twin turbo"), "supercharged" to tr("Supercharged"),
                "hybrid" to tr("Hybrid"), "electric" to tr("Electric"),
            )
    }
}

/** A start/finish line kept on the phone, to put back on the camera at the same track. */
@Serializable
data class SavedLine(val name: String, val lat: Double, val lon: Double, val headingDeg: Double, val widthM: Double) {
    fun line() = LapLine(lat, lon, headingDeg, widthM)

    companion object {
        fun of(name: String, l: LapLine) = SavedLine(name, l.lat, l.lon, l.headingDeg, l.widthM)
    }
}

/** Phone-side Performance settings. */
@Serializable
data class PerfSettings(
    val unit: String = SpeedUnit.KMH.wire,
    val powerUnit: String = PowerUnit.HP.name,
    /** A result steeper than this either way is flagged (and shown with its level-road estimate). */
    val slopeLimitPct: Double = 1.0,
    val vehicleId: String? = null,
    /** Mirror the dashboard for a windscreen reflection. */
    val hudMirror: Boolean = false,
    val lines: List<SavedLine> = emptyList(),
) {
    val speedUnit: SpeedUnit get() = SpeedUnit.fromWire(unit) ?: SpeedUnit.KMH
    val power: PowerUnit get() = PowerUnit.entries.firstOrNull { it.name == powerUnit } ?: PowerUnit.HP
}

interface PerfStore {
    val settings: StateFlow<PerfSettings>
    val vehicles: StateFlow<List<Vehicle>>
    fun update(f: (PerfSettings) -> PerfSettings)
    /** Adds or replaces by id. */
    fun save(v: Vehicle)
    fun delete(id: String)

    val vehicle: Vehicle? get() = settings.value.vehicleId?.let { id -> vehicles.value.firstOrNull { it.id == id } } ?: vehicles.value.firstOrNull()
}

open class InMemoryPerfStore(settings: PerfSettings = PerfSettings(), vehicles: List<Vehicle> = emptyList()) : PerfStore {
    private val _settings = MutableStateFlow(settings)
    private val _vehicles = MutableStateFlow(vehicles)
    override val settings: StateFlow<PerfSettings> = _settings.asStateFlow()
    override val vehicles: StateFlow<List<Vehicle>> = _vehicles.asStateFlow()

    override fun update(f: (PerfSettings) -> PerfSettings) {
        _settings.update(f)
        persist()
    }

    override fun save(v: Vehicle) {
        _vehicles.update { list -> if (list.any { it.id == v.id }) list.map { if (it.id == v.id) v else it } else list + v }
        if (_settings.value.vehicleId == null) _settings.update { it.copy(vehicleId = v.id) }
        persist()
    }

    override fun delete(id: String) {
        _vehicles.update { list -> list.filterNot { it.id == id } }
        if (_settings.value.vehicleId == id) _settings.update { it.copy(vehicleId = _vehicles.value.firstOrNull()?.id) }
        persist()
    }

    protected open fun persist() = Unit
}

/** [PerfStore] in the app's shared preferences, as JSON. */
class AndroidPerfStore private constructor(context: Context, s: PerfSettings, v: List<Vehicle>) : InMemoryPerfStore(s, v) {
    private val prefs = context.getSharedPreferences(FILE, Context.MODE_PRIVATE)

    override fun persist() {
        prefs.edit {
            putString(SETTINGS, JSON.encodeToString(PerfSettings.serializer(), settings.value))
            putString(VEHICLES, JSON.encodeToString(kotlinx.serialization.builtins.ListSerializer(Vehicle.serializer()), vehicles.value))
        }
    }

    companion object {
        private const val FILE = "performance"
        private const val SETTINGS = "settings"
        private const val VEHICLES = "vehicles"
        private val JSON = Json { ignoreUnknownKeys = true; encodeDefaults = false }

        fun open(context: Context): AndroidPerfStore {
            val p = context.applicationContext.getSharedPreferences(FILE, Context.MODE_PRIVATE)
            val s = p.getString(SETTINGS, null)?.let { runCatching { JSON.decodeFromString(PerfSettings.serializer(), it) }.getOrNull() } ?: PerfSettings()
            val v = p.getString(VEHICLES, null)?.let {
                runCatching { JSON.decodeFromString(kotlinx.serialization.builtins.ListSerializer(Vehicle.serializer()), it) }.getOrNull()
            } ?: emptyList()
            return AndroidPerfStore(context.applicationContext, s, v)
        }
    }
}
