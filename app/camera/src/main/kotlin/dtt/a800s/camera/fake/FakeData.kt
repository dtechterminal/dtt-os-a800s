package dtt.a800s.camera.fake

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.SettingOption
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.logic.ClipNames
import dtt.a800s.camera.logic.Trips
import dtt.a800s.camera.logic.fmt
import java.time.Duration
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.sin

/** Which bundled sample picture a clip or a still uses. */
enum class Scene { DUSK_FRONT, DUSK_REAR, NIGHT_FRONT, NIGHT_REAR, DAY_FRONT, DAY_REAR }

/** Sample JPEG frames for the simulated camera (bundled assets in the app, tiny arrays in tests). */
interface FrameSource {
    fun count(scene: Scene): Int
    fun frame(scene: Scene, index: Int): ByteArray
}

/** Setting ids the simulated camera uses. Real ids come from the camera's schema (API §10.1). */
object FakeSettingIds {
    const val FRONT_VIDEO = "FrontVideo"
    const val REAR_VIDEO = "RearVideo"
    const val CLIP_LENGTH = "ClipLength"
    const val AUDIO = "RecordAudio"
    const val IMPACT_SENSITIVITY = "ImpactSensitivity"
    const val EVENT_WINDOW = "EventWindow"
    const val HOME_SYNC = "HomeSync"
    const val SSH = "RemoteLogin"
    const val HEAT_STEP_DOWN = "HeatStepDown"
    const val SCREEN_TIMEOUT = "ScreenTimeout"
    const val MINIMAL_DRIVING = "MinimalDriving"
    const val SPEED_UNIT = "SpeedUnit"
}

/**
 * The simulated camera's history: a week of trips around Bengaluru (the canvas uses 12.9716 N,
 * 77.5946 E), clips for the last two days, parking events and GPS logs in the stock line format.
 * Everything is relative to [now], so the Library and Trips read "today" whenever the app runs.
 */
class FakeData(val now: Instant, val zone: ZoneId) {

    val places = listOf(
        Trips.Place("Home", 12.9352, 77.6245),
        Trips.Place("Office", 12.9716, 77.5946),
        Trips.Place("Airport", 13.1986, 77.7066),
    )
    private val home = places[0]
    private val office = places[1]
    private val airport = places[2]

    data class TripPlan(
        val start: Instant,
        val minutes: Int,
        val from: Trips.Place,
        val to: Trips.Place,
        val scene: Pair<Scene, Scene>,
        /** Minutes after start of a hard stop with an impact event, if any. */
        val impactAtMin: Int? = null,
        val impactG: Double = 0.9,
        val withClips: Boolean,
    )

    val trips: List<TripPlan> = buildList {
        val dusk = Scene.DUSK_FRONT to Scene.DUSK_REAR
        val day = Scene.DAY_FRONT to Scene.DAY_REAR
        add(TripPlan(now - Duration.ofMinutes(45), 41, office, home, dusk, impactAtMin = 39, withClips = true))
        add(TripPlan(now - Duration.ofMinutes(9 * 60 + 50), 36, home, office, day, withClips = true))
        add(TripPlan(now - Duration.ofHours(27), 58, home, airport, day, withClips = true))
        for (d in 2..6) {
            add(TripPlan(now - Duration.ofDays(d.toLong()) - Duration.ofMinutes(9 * 60 + 40), 37, home, office, day, withClips = false))
            add(TripPlan(now - Duration.ofDays(d.toLong()), 40, office, home, dusk, withClips = false))
        }
        add(TripPlan(now - Duration.ofDays(4) + Duration.ofHours(2), 22, home, office, dusk, withClips = false))
    }

    /** Parking events "last night". */
    val parkingEvents: List<Instant> = listOf(
        now - Duration.ofHours(21) - Duration.ofMinutes(12),
        now - Duration.ofHours(18) - Duration.ofMinutes(40),
        now - Duration.ofHours(16) - Duration.ofMinutes(5),
    )

    // ---- GPS logs ----

    /** One `GPSData%06d.txt` per trip, oldest first, 2 s between fixes. */
    val gpsLogs: List<Pair<String, String>> by lazy {
        trips.sortedBy { it.start }.mapIndexed { i, t -> "GPSData%06d.txt".fmt(i + 1) to gpsText(t) }
    }

    private fun gpsText(t: TripPlan): String {
        val sb = StringBuilder("\$V02\n")
        val steps = t.minutes * 30 // one fix every 2 s
        var prevLat = t.from.lat
        var prevLon = t.from.lon
        val stops = setOf(steps / 4, steps / 2 + 37, (steps * 3) / 4)
        var stopLeft = 0
        var progress = 0.0
        val baseStep = 1.0 / steps
        for (i in 0..steps) {
            if (i in stops) stopLeft = 15 // 30 s at a signal
            val impact = t.impactAtMin?.let { i == it * 30 } == true
            val moving = stopLeft <= 0
            if (moving) progress = (progress + baseStep * 1.12).coerceAtMost(1.0) else stopLeft--
            val f = progress
            val bend = sin(f * PI * 9) * 0.012 * sin(f * PI) // ~18 km Office→Home, ~36 km to the airport
            val lat = t.from.lat + (t.to.lat - t.from.lat) * f + bend * cos(f * PI)
            val lon = t.from.lon + (t.to.lon - t.from.lon) * f + bend
            val distKm = Trips.distanceM(prevLat, prevLon, lat, lon) / 1000.0
            val speed = if (impact) 0.0 else max(0.0, distKm / (2.0 / 3600.0))
            val heading = (Math.toDegrees(kotlin.math.atan2(lon - prevLon, lat - prevLat)) + 360) % 360
            val ts = t.start.epochSecond + i * 2L
            val local = LocalDateTime.ofInstant(Instant.ofEpochSecond(ts), zone)
            val clip = if (t.withClips) ClipNames.format("NO", local.withSecond(0), 101 + i / 30, CameraSide.FRONT, "mp4") else "x"
            sb.append("%d,A,%.6f,%.6f,%d,%d,0.00,0.00,0.00,%s,0,0,0\n".fmt(ts, lat, lon, speed.toInt(), heading.toInt(), clip))
            prevLat = lat
            prevLon = lon
        }
        return sb.toString()
    }

    // ---- Clips ----

    fun initialClips(): MutableList<Clip> {
        val clips = mutableListOf<Clip>()
        var index = 101
        for (t in trips.filter { it.withClips }.sortedBy { it.start }) {
            for (m in 0 until t.minutes) {
                val start = t.start + Duration.ofMinutes(m.toLong())
                val local = LocalDateTime.ofInstant(start, zone).withNano(0)
                val isImpact = t.impactAtMin != null && m == t.impactAtMin
                val type = if (isImpact) "EV" else "NO"
                val dur = if (m == t.minutes - 1) 41.0 else 60.0
                clips += clip(type, local, index++, dur, t.scene, reason = if (isImpact) "gsensor" else null, gPeak = if (isImpact) t.impactG else null)
            }
        }
        for (p in parkingEvents.sorted()) {
            val local = LocalDateTime.ofInstant(p, zone).withNano(0)
            clips += clip("PA", local, index++, 30.0, Scene.NIGHT_FRONT to Scene.NIGHT_REAR, reason = "parking", gPeak = 0.4)
        }
        return clips.sortedWith(NEWEST_FIRST).toMutableList()
    }

    fun clip(
        type: String,
        local: LocalDateTime,
        index: Int,
        durationS: Double?,
        scene: Pair<Scene, Scene>,
        reason: String? = null,
        gPeak: Double? = null,
    ): Clip {
        val category = ClipNames.TYPE_CATEGORY.getValue(type)
        val photo = category == ClipCategory.PHOTO
        val ext = if (photo) "jpg" else "mp4"
        val files = CameraSide.entries.map { side ->
            val name = ClipNames.format(type, local, index, side, ext)
            ClipFile(
                camera = side,
                name = name,
                path = ClipNames.path(category, side, name),
                sizeBytes = when {
                    photo -> if (side == CameraSide.FRONT) 2_400_000 else 600_000
                    side == CameraSide.FRONT -> (187_654_321 * ((durationS ?: 60.0) / 60.0)).toLong()
                    else -> (61_234_567 * ((durationS ?: 60.0) / 60.0)).toLong()
                },
                modifiedAt = local.atZone(zone).toInstant() + Duration.ofSeconds((durationS ?: 0.0).toLong()),
                kind = if (photo) FileKind.PHOTO else FileKind.VIDEO,
                growing = false,
                thumb = true,
                lowResPath = if (side == CameraSide.FRONT && !photo) "${category.wire}/.s_Front/$name" else null,
            )
        }
        val protected = category == ClipCategory.EVENT || type == "PA"
        return Clip(
            id = ClipNames.parse(files[0].name).let { (it as ClipNames.Result.Valid).clip.clipId!! },
            category = category,
            type = type,
            localTime = local,
            index = index,
            durationS = if (photo) null else durationS,
            protected = protected,
            reason = reason,
            hashed = category == ClipCategory.EVENT,
            files = files,
            gPeak = gPeak,
        ).also { scenes[it.id] = scene }
    }

    /** Which sample pictures each clip shows. */
    val scenes = mutableMapOf<String, Pair<Scene, Scene>>()

    fun sceneFor(clipId: String, side: CameraSide): Scene {
        val s = scenes[clipId] ?: (Scene.DAY_FRONT to Scene.DAY_REAR)
        return if (side == CameraSide.FRONT) s.first else s.second
    }

    // ---- Settings (API §10.1) ----

    val schema: List<SettingSpec> = listOf(
        SettingSpec(FakeSettingIds.FRONT_VIDEO, "Recording", "Front camera", null, SettingType.ENUM,
            listOf(SettingOption("3840x2160P30", "4K · H.265 · 24 Mbit/s"), SettingOption("2560x1440P30", "1440p · H.265 · 16 Mbit/s"), SettingOption("1920x1080P30", "1080p · H.265 · 10 Mbit/s")),
            apply = ApplyMode.RESTART),
        SettingSpec(FakeSettingIds.REAR_VIDEO, "Recording", "Rear camera", null, SettingType.ENUM,
            listOf(SettingOption("1920x1080P30", "1080p · 30 fps"), SettingOption("1280x720P25", "720p · 25 fps")),
            apply = ApplyMode.RESTART),
        SettingSpec(FakeSettingIds.CLIP_LENGTH, "Recording", "Clip length", null, SettingType.ENUM,
            listOf(SettingOption("1", "1 min"), SettingOption("2", "2 min"), SettingOption("3", "3 min")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.AUDIO, "Recording", "Record sound", "Microphone on the front camera", SettingType.BOOL, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEED_UNIT, "Recording", "Speed unit", null, SettingType.ENUM,
            listOf(SettingOption("kmh", "km/h"), SettingOption("mph", "mph")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.IMPACT_SENSITIVITY, "Events", "Impact sensitivity", "1 locks only hard impacts, 5 locks light bumps",
            SettingType.INT, min = 1, max = 5, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.EVENT_WINDOW, "Events", "Keep before / after impact", null, SettingType.ENUM,
            listOf(SettingOption("10/20", "10 s / 20 s"), SettingOption("15/30", "15 s / 30 s"), SettingOption("30/30", "30 s / 30 s")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.HOME_SYNC, "Connections", "Home Wi-Fi sync", "Events only → NAS (SMB)", SettingType.BOOL, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SSH, "Connections", "Remote login (SSH)", "Per-camera key", SettingType.BOOL, apply = ApplyMode.RESTART),
        SettingSpec(FakeSettingIds.HEAT_STEP_DOWN, "Heat", "Step down when hot", "Screen → bitrate → rear 720p → pause rear", SettingType.BOOL, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SCREEN_TIMEOUT, "Display", "Camera screen timeout", "Any button wakes it", SettingType.ENUM,
            listOf(SettingOption("30", "30 s"), SettingOption("60", "1 min"), SettingOption("300", "5 min"), SettingOption("0", "Never")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.MINIMAL_DRIVING, "Display", "Minimal driving mode", "Camera display shows only REC", SettingType.BOOL, apply = ApplyMode.LIVE),
    )

    val initialValues: Map<String, String> = mapOf(
        FakeSettingIds.FRONT_VIDEO to "3840x2160P30",
        FakeSettingIds.REAR_VIDEO to "1920x1080P30",
        FakeSettingIds.CLIP_LENGTH to "1",
        FakeSettingIds.AUDIO to "true",
        FakeSettingIds.SPEED_UNIT to "kmh",
        FakeSettingIds.IMPACT_SENSITIVITY to "3",
        FakeSettingIds.EVENT_WINDOW to "15/30",
        FakeSettingIds.HOME_SYNC to "true",
        FakeSettingIds.SSH to "false",
        FakeSettingIds.HEAT_STEP_DOWN to "true",
        FakeSettingIds.SCREEN_TIMEOUT to "60",
        FakeSettingIds.MINIMAL_DRIVING to "false",
    )

    companion object {
        val NEWEST_FIRST: Comparator<Clip> = compareByDescending<Clip> { it.localTime }.thenByDescending { it.index }
    }
}
