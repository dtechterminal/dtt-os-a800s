package dtt.a800s.camera.perf

import dtt.a800s.i18n.trKey
import dtt.a800s.i18n.trOf

/**
 * The tests the picker offers. The camera's own presets (§17.3: 0–100 km/h, 0–60 mph, 100–0
 * km/h, 60–0 mph) come first and are sent by id; the rest are the common speed ranges and
 * drag-strip distances, sent as custom setups (`preset: "custom"`), which the camera times the
 * same way. Grouped as Acceleration, Distance and Braking, metric or imperial first by the
 * owner's unit.
 */
object PerfCatalog {

    enum class Group(private val key: String) {
        ACCELERATION(trKey("Acceleration")), DISTANCE(trKey("Distance")), BRAKING(trKey("Braking"));

        val title: String get() = trOf(key)
    }

    data class Entry(val id: String, val group: Group, val unit: SpeedUnit, val test: TestSetup) {
        val label: String get() = PerfMath.label(test)
    }

    private fun accel(id: String, from: Int, to: Int, u: SpeedUnit, preset: Boolean = false) =
        Entry(id, Group.ACCELERATION, u, TestSetup(Perf.ACCEL, if (preset) id else CUSTOM, u.toMps(from.toDouble()), u.toMps(to.toDouble()), unit = u.wire))

    private fun brake(id: String, from: Int, to: Int, u: SpeedUnit, preset: Boolean = false) =
        Entry(id, Group.BRAKING, u, TestSetup(Perf.DECEL, if (preset) id else CUSTOM, u.toMps(from.toDouble()), u.toMps(to.toDouble()), trigger = "speed", unit = u.wire))

    private fun distance(id: String, m: Double, u: SpeedUnit) =
        Entry(id, Group.DISTANCE, u, TestSetup(Perf.ACCEL, CUSTOM, 0.0, 0.0, rollout = u == SpeedUnit.MPH, unit = u.wire, endDistanceM = m))

    const val CUSTOM = "custom"

    val ALL: List<Entry> = listOf(
        accel("0_100_kmh", 0, 100, SpeedUnit.KMH, preset = true),
        accel("0_60_mph", 0, 60, SpeedUnit.MPH, preset = true),
        accel("0_60_kmh", 0, 60, SpeedUnit.KMH),
        accel("0_160_kmh", 0, 160, SpeedUnit.KMH),
        accel("0_200_kmh", 0, 200, SpeedUnit.KMH),
        accel("80_120_kmh", 80, 120, SpeedUnit.KMH),
        accel("100_200_kmh", 100, 200, SpeedUnit.KMH),
        accel("0_30_mph", 0, 30, SpeedUnit.MPH),
        accel("0_100_mph", 0, 100, SpeedUnit.MPH),
        accel("0_130_mph", 0, 130, SpeedUnit.MPH),
        accel("60_130_mph", 60, 130, SpeedUnit.MPH),
        accel("100_150_mph", 100, 150, SpeedUnit.MPH),
        distance("eighth_mile", Perf.MILE / 8, SpeedUnit.MPH),
        distance("quarter_mile", Perf.MILE / 4, SpeedUnit.MPH),
        distance("half_mile", Perf.MILE / 2, SpeedUnit.MPH),
        distance("one_mile", Perf.MILE, SpeedUnit.MPH),
        distance("0_200_m", 200.0, SpeedUnit.KMH),
        distance("0_400_m", 400.0, SpeedUnit.KMH),
        distance("0_800_m", 800.0, SpeedUnit.KMH),
        distance("0_1000_m", 1000.0, SpeedUnit.KMH),
        brake("100_0_kmh", 100, 0, SpeedUnit.KMH, preset = true),
        brake("60_0_mph", 60, 0, SpeedUnit.MPH, preset = true),
        brake("80_0_kmh", 80, 0, SpeedUnit.KMH),
        brake("200_0_kmh", 200, 0, SpeedUnit.KMH),
        brake("30_0_mph", 30, 0, SpeedUnit.MPH),
        brake("100_0_mph", 100, 0, SpeedUnit.MPH),
    )

    /** The picker's groups, the owner's unit first within each. */
    fun grouped(unit: SpeedUnit): List<Pair<Group, List<Entry>>> = Group.entries.map { g ->
        g to ALL.filter { it.group == g }.sortedBy { if (it.unit == unit) 0 else 1 }
    }

    fun byId(id: String): Entry? = ALL.firstOrNull { it.id == id }

    /** The catalogue entry a setup came from (by preset id, else by the same numbers). */
    fun match(t: TestSetup?): Entry? {
        if (t == null) return null
        t.preset?.takeIf { it != CUSTOM }?.let { p -> byId(p)?.let { return it } }
        return ALL.firstOrNull {
            it.test.kind == t.kind && near(it.test.startSpeedMps, t.startSpeedMps) && near(it.test.endSpeedMps, t.endSpeedMps) &&
                near(it.test.endDistanceM ?: -1.0, t.endDistanceM ?: -1.0)
        }
    }

    private fun near(a: Double, b: Double) = kotlin.math.abs(a - b) < 0.05

    /** What the custom sheet builds: whole numbers in [unit]; distance in metres or feet by unit. */
    fun custom(kind: CustomKind, from: Double, to: Double, unit: SpeedUnit, rollout: Boolean, accelTrigger: Boolean, triggerG: Double): TestSetup =
        when (kind) {
            CustomKind.ACCELERATION -> TestSetup(Perf.ACCEL, CUSTOM, unit.toMps(from), unit.toMps(to), rollout = rollout && from <= 0, unit = unit.wire)
            CustomKind.BRAKING -> TestSetup(
                Perf.DECEL, CUSTOM, unit.toMps(from), unit.toMps(to),
                trigger = if (accelTrigger) "accel" else "speed", accelTriggerG = if (accelTrigger) triggerG else null, unit = unit.wire,
            )
            CustomKind.DISTANCE -> TestSetup(
                Perf.ACCEL, CUSTOM, 0.0, 0.0, rollout = rollout, unit = unit.wire,
                endDistanceM = if (unit == SpeedUnit.KMH) to else to * Perf.FOOT,
            )
        }

    enum class CustomKind(private val key: String) {
        ACCELERATION(trKey("Acceleration")), DISTANCE(trKey("Distance")), BRAKING(trKey("Braking"));

        val title: String get() = trOf(key)
    }
}
