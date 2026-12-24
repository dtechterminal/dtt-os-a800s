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
import dtt.a800s.i18n.I18n
import java.time.Duration
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import kotlin.math.PI
import kotlin.math.cos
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
    // The camera screen's own settings (camweb's group "Camera screen", forwarded to the shell, API §10.1).
    const val DRIVING_VIEW = "driving_view"
    /** "hidden" (default): no button labels on the camera's screen while moving; "shown": every button reads SAVE. */
    const val DRIVING_KEYS = "driving_keys"
    /** Other than "en" it needs the language's pack on the camera ([dtt.a800s.camera.CameraRepository.setScreenLanguage]). */
    const val LANGUAGE = "language"
    const val SPEED_UNIT = "SpeedUnit"
    const val VOICE_MODE = "voice.mode"
    const val VOICE_VOLUME = "voice.volume"
    const val VOICE_DETER = "voice.deter"
    // Speed-camera alerts (the dtt-speedcams contract's settings, group "Speed cameras").
    const val SPEEDCAM_ALERTS = "speedcam_alerts"
    const val SPEEDCAM_VOLUME = "speedcam_volume"
    /** ON: with the camera's speaker off, alerts are still spoken at its Low level. Default OFF. */
    const val SPEEDCAM_SPEAK_WHEN_OFF = "speedcam_speak_when_speaker_off"
    const val SPEEDCAM_TYPES = "speedcam_types"
    const val SPEEDCAM_OVERSPEED = "speedcam_overspeed"
    const val SPEEDCAM_OVERSPEED_TOLERANCE = "speedcam_overspeed_tolerance"
    const val SPEEDCAM_REST = "speedcam_rest_reminder"

    // What the recorder burns into the clips, with camweb's ids (Phase 1 stock group "Watermark").
    const val WATERMARK = "watermark"
    const val SPEED_STAMP = "SpeedStamp"
    const val GPS_STAMP = "GpsStamp"
}

/**
 * The simulated camera's history: a week of trips around Bengaluru (the canvas uses 12.9716 N,
 * 77.5946 E) along real roads, clips for the last two days, parking events and GPS logs in the stock line format.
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

    /**
     * Road geometry for each simulated route: OSRM routes over OpenStreetMap fetched once at
     * development time and kept as encoded polylines in `routes.polyline` (resources, next to this
     * class). Derived from OpenStreetMap data, (c) OpenStreetMap contributors, ODbL 1.0. Office ↔
     * Home runs Vittal Mallya Road, Richmond Road and Hosur Road into Koramangala; Home → Airport
     * the Outer Ring Road and the airport road.
     */
    private val roads: Map<Pair<String, String>, List<Pair<Double, Double>>> by lazy { loadRoads() }

    /** The road from [from] to [to]; the reverse of the stored direction when only that one exists. */
    internal fun road(from: Trips.Place, to: Trips.Place): List<Pair<Double, Double>> =
        roads[from.name to to.name] ?: roads[to.name to from.name]?.reversed()
            ?: listOf(from.lat to from.lon, to.lat to to.lon)

    /** The point [m] metres along [way]. */
    private fun along(way: List<Pair<Double, Double>>, cumulative: DoubleArray, m: Double): Pair<Double, Double> {
        if (m <= 0) return way.first()
        for (k in 1 until way.size) {
            if (m <= cumulative[k]) {
                val seg = cumulative[k] - cumulative[k - 1]
                val f = if (seg > 0) (m - cumulative[k - 1]) / seg else 0.0
                val (aLat, aLon) = way[k - 1]
                val (bLat, bLon) = way[k]
                return (aLat + (bLat - aLat) * f) to (aLon + (bLon - aLon) * f)
            }
        }
        return way.last()
    }

    /**
     * A drive along the road in one fix every 2 s: city speed that varies, three signals where the
     * car slows over 10 s and waits 30 s, and for an impact trip 20 s at 40 km/h ending in a stop
     * (the only hard brake). Speeds are scaled so the car arrives as the trip ends.
     */
    private fun gpsText(t: TripPlan): String {
        val way = road(t.from, t.to)
        val cumulative = DoubleArray(way.size)
        for (k in 1 until way.size) cumulative[k] = cumulative[k - 1] + Trips.distanceM(way[k - 1].first, way[k - 1].second, way[k].first, way[k].second)
        val length = cumulative.last()

        val steps = t.minutes * 30
        val impactAt = t.impactAtMin?.let { it * 30 }
        val stops = setOf(steps / 4, steps / 2 + 37, (steps * 3) / 4)
        val raw = DoubleArray(steps + 1) { i -> 1.0 + 0.45 * sin(i * PI / 45) * sin(i * PI / 170) }
        for (s0 in stops) {
            for (k in 0 until 5) if (s0 - 5 + k in raw.indices) raw[s0 - 5 + k] *= (5 - k) / 6.0
            for (k in 0 until 15) if (s0 + k in raw.indices) raw[s0 + k] = 0.0
        }
        raw[0] = 0.0
        // Scale the varying part so the route ends on time; the run-up to an impact stays at 40 km/h.
        val boost = impactAt?.let { (it - 10) until it } ?: IntRange.EMPTY
        if (impactAt != null) for (k in 0 until 15) if (impactAt + k in raw.indices) raw[impactAt + k] = 0.0
        val boostM = boost.count { it in raw.indices } * 40.0 / 3.6 * 2
        val restM = (length - boostM).coerceAtLeast(0.0)
        val rawSum = raw.indices.filter { it !in boost }.sumOf { raw[it] } * 2
        val scale = if (rawSum > 0) restM / rawSum else 0.0 // m/s per unit

        val sb = StringBuilder("\$V02\n")
        val noisePhase = (t.start.epochSecond % 1000) / 159.0
        var travelled = 0.0
        var prev = way.first()
        for (i in 0..steps) {
            val mps = if (i in boost) 40.0 / 3.6 else raw[i] * scale
            travelled = (travelled + mps * 2).coerceAtMost(length)
            val (roadLat, roadLon) = if (i == steps) way.last() else along(way, cumulative, travelled)
            // GPS noise: an offset of 3–4 m at most (each axis ≤ 3.4 m) that drifts slowly, as a receiver's does.
            val northM = 2.6 * sin(i / 17.0 + noisePhase) + 0.8 * sin(i / 5.3)
            val eastM = 2.6 * cos(i / 23.0 + noisePhase) + 0.8 * cos(i / 6.1)
            val lat = roadLat + northM / 111_320.0
            val lon = roadLon + eastM / (111_320.0 * cos(Math.toRadians(roadLat)))
            val speed = if (i == impactAt) 0.0 else mps * 3.6
            val heading = if (lat == prev.first && lon == prev.second) 0.0
                else (Math.toDegrees(kotlin.math.atan2((lon - prev.second) * cos(Math.toRadians(lat)), lat - prev.first)) + 360) % 360
            val ts = t.start.epochSecond + i * 2L
            val local = LocalDateTime.ofInstant(Instant.ofEpochSecond(ts), zone)
            val clip = if (t.withClips) ClipNames.format("NO", local.withSecond(0), 101 + i / 30, CameraSide.FRONT, "mp4") else "x"
            // The A800S's columns: heading in 0.01°, speed in cm/s.
            val headingCdeg = Math.round(heading * 100) % 36_000
            val speedCms = Math.round(speed / 0.036)
            sb.append("%d,A,%.6f,%.6f,%d,%d,0.00,0.00,0.00,%s,0,0,0\n".fmt(ts, lat, lon, headingCdeg, speedCms, clip))
            prev = lat to lon
        }
        return sb.toString()
    }

    private fun loadRoads(): Map<Pair<String, String>, List<Pair<Double, Double>>> {
        val text = FakeData::class.java.getResourceAsStream("routes.polyline")?.bufferedReader()?.use { it.readText() } ?: return emptyMap()
        return text.lineSequence().filter { it.isNotBlank() && !it.startsWith("#") }.associate { line ->
            val (key, encoded) = line.split(' ', limit = 2)
            val (from, to) = key.split('>')
            (from to to) to decodePolyline(encoded.trim())
        }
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

    private val onOff = listOf(SettingOption("ON", "On"), SettingOption("OFF", "Off"))

    private val whenFull = listOf(SettingOption("overwrite", "Overwrite the oldest"), SettingOption("keep", "Keep the old ones"))
    private fun shares(none: String) = listOf(0, 5, 10, 15, 20, 30, 40, 50).map { SettingOption("$it", if (it == 0) none else "$it %") }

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
        SettingSpec(FakeSettingIds.SPEED_STAMP, "Watermark", "Speed watermark", null, SettingType.ENUM, onOff, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.GPS_STAMP, "Watermark", "GPS coordinates watermark", null, SettingType.ENUM, onOff, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.IMPACT_SENSITIVITY, "Events", "Impact sensitivity", "1 locks only hard impacts, 5 locks light bumps",
            SettingType.INT, min = 1, max = 5, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.EVENT_WINDOW, "Events", "Keep before / after impact", null, SettingType.ENUM,
            listOf(SettingOption("10/20", "10 s / 20 s"), SettingOption("15/30", "15 s / 30 s"), SettingOption("30/30", "30 s / 30 s")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.HOME_SYNC, "Connections", "Home Wi-Fi sync", "Events only → NAS (SMB)", SettingType.BOOL, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SSH, "Connections", "Remote login (SSH)", "Per-camera key", SettingType.BOOL, apply = ApplyMode.RESTART),
        SettingSpec(FakeSettingIds.HEAT_STEP_DOWN, "Heat", "Step down when hot", "Screen → live view → bitrate and frame rate. The rear camera never turns off", SettingType.BOOL, apply = ApplyMode.LIVE),
        // camweb's "Camera screen" group, as it sends it (v1/screen.rs); the timeout is the simulator's own.
        SettingSpec(FakeSettingIds.DRIVING_VIEW, "Camera screen", "Screen while driving",
            "What the camera's screen shows while the car moves: the road with the time and speed, a large speed, a large clock, or nothing. Any button still saves the moment.",
            SettingType.ENUM, listOf(SettingOption("live", "Live"), SettingOption("speed", "Speed"), SettingOption("clock", "Clock"), SettingOption("off", "Off")),
            apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.DRIVING_KEYS, "Camera screen", "Buttons while driving",
            "Show the button labels on the camera's screen while the car moves. While moving, every button saves the moment.",
            SettingType.ENUM, listOf(SettingOption("hidden", "Hidden"), SettingOption("shown", "Shown")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.LANGUAGE, "Camera screen", "Language of the camera's screen",
            "The menus and messages on the camera's own screen. Clips and photos do not change.",
            SettingType.ENUM, I18n.LANGUAGES.map { (code, name) -> SettingOption(code, name) }, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SCREEN_TIMEOUT, "Camera screen", "Camera screen timeout", "Any button wakes it", SettingType.ENUM,
            listOf(SettingOption("30", "30 s"), SettingOption("60", "1 min"), SettingOption("300", "5 min"), SettingOption("0", "Never")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.VOICE_MODE, "Voice", "Voice prompts", "Spoken by the camera's own speaker, never the phone or car", SettingType.ENUM,
            listOf(SettingOption("off", "Off"), SettingOption("important", "Important only"), SettingOption("all", "All")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.VOICE_VOLUME, "Voice", "Volume", null, SettingType.INT, min = 0, max = 10, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.VOICE_DETER, "Voice", "Warn when bumped while parked", "Says \"This vehicle is being recorded\"", SettingType.BOOL, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_ALERTS, "Speed cameras", "Speed camera alerts", "The camera says how far the next camera is, sooner at higher speed, then at 200, 100 and 10 m",
            SettingType.ENUM, onOff, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_VOLUME, "Speed cameras", "Alert volume", "Never louder than the camera's speaker volume. With the speaker off, alerts are on the screen only unless \"Speak alerts with the speaker off\" is on.", SettingType.ENUM,
            (0..100 step 10).map { SettingOption("$it", if (it == 0) "Screen only" else "$it %") }, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_SPEAK_WHEN_OFF, "Speed cameras", "Speak alerts with the speaker off",
            "When the camera's speaker is off, speed camera alerts are still spoken, quietly: at the Low speaker level, or the alert volume if that is lower. The speaker setting stays off.",
            SettingType.ENUM, onOff, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_TYPES, "Speed cameras", "Which cameras", null, SettingType.ENUM,
            listOf(SettingOption("ALL", "All cameras"), SettingOption("NO_MOBILE", "Not mobile or other"), SettingOption("SPEED_ONLY", "Speed cameras only")), apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_OVERSPEED, "Speed cameras", "Warn when too fast",
            "Near a camera whose speed limit is known, the camera warns on its screen and by voice while you drive over that limit.", SettingType.ENUM, onOff, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_OVERSPEED_TOLERANCE, "Speed cameras", "Too fast starts at", "How far over the camera's limit you can be before the warning.",
            SettingType.ENUM, (0..20 step 5).map { SettingOption("$it", if (it == 0) "At the limit" else "$it km/h over") }, apply = ApplyMode.LIVE),
        SettingSpec(FakeSettingIds.SPEEDCAM_REST, "Speed cameras", "Break reminder",
            "Reminds you to take a break after this much driving. A stop of 15 minutes starts the count again, and so does switching the camera off.", SettingType.ENUM,
            listOf(SettingOption("OFF", "Off")) + listOf(90, 120, 180).map { SettingOption("$it", "After $it minutes") }, apply = ApplyMode.LIVE),
        // recorderd's group "Card space" (API §10.1).
        SettingSpec("card_event_percent", "Card space", "Space for event clips", null, SettingType.ENUM, shares("No limit, never deleted"), apply = ApplyMode.LIVE, numericOptions = true),
        SettingSpec("card_event_full", "Card space", "When the space for event clips is full", null, SettingType.ENUM, whenFull, apply = ApplyMode.LIVE),
        SettingSpec("card_parking_percent", "Card space", "Space for parking clips", null, SettingType.ENUM, shares("Shared with normal recording"), apply = ApplyMode.LIVE, numericOptions = true),
        SettingSpec("card_parking_full", "Card space", "When the space for parking clips is full", null, SettingType.ENUM, whenFull, apply = ApplyMode.LIVE),
        // camweb adds the logo at the end of its schema, with apply restart (API §10.1).
        SettingSpec(FakeSettingIds.WATERMARK, "Watermark", "DTT OS logo on clips", "The DTT OS logo in the corner of every clip.", SettingType.ENUM, onOff,
            apply = ApplyMode.RESTART),
    )

    val initialValues: Map<String, String> = mapOf(
        "card_event_percent" to "0", "card_event_full" to "keep", "card_parking_percent" to "0", "card_parking_full" to "overwrite",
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
        FakeSettingIds.DRIVING_VIEW to "live",
        FakeSettingIds.DRIVING_KEYS to "hidden",
        FakeSettingIds.LANGUAGE to "en",
        FakeSettingIds.VOICE_MODE to "important",
        FakeSettingIds.VOICE_VOLUME to "7",
        FakeSettingIds.WATERMARK to "ON",
        FakeSettingIds.SPEED_STAMP to "ON",
        FakeSettingIds.GPS_STAMP to "OFF",
        FakeSettingIds.VOICE_DETER to "false",
        FakeSettingIds.SPEEDCAM_ALERTS to "ON",
        FakeSettingIds.SPEEDCAM_VOLUME to "70",
        FakeSettingIds.SPEEDCAM_SPEAK_WHEN_OFF to "OFF",
        FakeSettingIds.SPEEDCAM_TYPES to "ALL",
        FakeSettingIds.SPEEDCAM_OVERSPEED to "ON",
        FakeSettingIds.SPEEDCAM_OVERSPEED_TOLERANCE to "5",
        FakeSettingIds.SPEEDCAM_REST to "OFF",
    )

    companion object {
        /** Google's encoded polyline format, precision 5 → (lat, lon) pairs. */
        fun decodePolyline(encoded: String): List<Pair<Double, Double>> {
            val out = mutableListOf<Pair<Double, Double>>()
            var i = 0
            var lat = 0
            var lon = 0
            fun next(): Int {
                var result = 0
                var shift = 0
                var b: Int
                do {
                    b = encoded[i++].code - 63
                    result = result or ((b and 0x1f) shl shift)
                    shift += 5
                } while (b >= 0x20)
                return if (result and 1 != 0) (result shr 1).inv() else result shr 1
            }
            while (i < encoded.length) {
                lat += next()
                lon += next()
                out += lat / 1e5 to lon / 1e5
            }
            return out
        }

        val NEWEST_FIRST: Comparator<Clip> = compareByDescending<Clip> { it.localTime }.thenByDescending { it.index }
    }
}
