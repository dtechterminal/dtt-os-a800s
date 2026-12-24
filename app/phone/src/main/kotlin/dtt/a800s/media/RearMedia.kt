package dtt.a800s.media

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.logic.Trips
import dtt.a800s.car.Box
import dtt.a800s.car.CarInputs
import dtt.a800s.car.CarModel
import dtt.a800s.car.LinkView
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

/**
 * UI-11 variant A as plain rules (no Android types): the camera as a media app in Android Auto.
 *
 * Browse root (Android Auto shows up to four browsable root children as tabs):
 * - **Cameras** (grid): Rear camera and Front camera, each with its newest still as the tile.
 * - **Events** (list with thumbnails): recent impacts and locked clips, grouped Today / Earlier.
 * - **Camera** (list): storage, heat, GPS, mic and power, each with a coloured icon.
 *
 * Playing a camera puts its live picture in the media card beside Maps as the artwork, rear
 * camera first; playing an event shows its picture; playing a status line shows that line.
 */
object RearMedia {
    const val ROOT_ID = "dtt.root"
    const val TAB_CAMERAS = "dtt.tab.cameras"
    const val TAB_EVENTS = "dtt.tab.events"
    const val TAB_STATUS = "dtt.tab.status"
    const val REAR_ID = "dtt.camera.rear"
    const val FRONT_ID = "dtt.camera.front"
    private const val EVENT_PREFIX = "dtt.event/"
    private const val STATUS_PREFIX = "dtt.status/"

    /** Rear first: the card is a rear-view display. */
    val ORDER = listOf(CameraSide.REAR, CameraSide.FRONT)

    data class Tab(val id: String, val title: String, val grid: Boolean)

    /** At most the host's root-children limit (four in Android Auto), in this order. */
    fun tabs(limit: Int = 4): List<Tab> = listOf(
        Tab(TAB_CAMERAS, tr("Cameras"), grid = true),
        Tab(TAB_EVENTS, tr("Events"), grid = false),
        Tab(TAB_STATUS, tr("Camera"), grid = false),
    ).take(limit.coerceAtLeast(1))

    fun id(side: CameraSide): String = if (side == CameraSide.REAR) REAR_ID else FRONT_ID

    fun side(id: String?): CameraSide? = when (id) {
        REAR_ID -> CameraSide.REAR
        FRONT_ID -> CameraSide.FRONT
        else -> null
    }

    fun eventId(clipId: String): String = EVENT_PREFIX + clipId
    fun clipId(mediaId: String?): String? = mediaId?.takeIf { it.startsWith(EVENT_PREFIX) }?.removePrefix(EVENT_PREFIX)?.takeIf { it.isNotEmpty() }

    fun statusId(s: StatusLine): String = STATUS_PREFIX + s.name.lowercase(Locale.ROOT)
    fun status(mediaId: String?): StatusLine? =
        mediaId?.takeIf { it.startsWith(STATUS_PREFIX) }?.removePrefix(STATUS_PREFIX)?.let { n -> StatusLine.entries.firstOrNull { it.name.lowercase(Locale.ROOT) == n } }

    /**
     * Voice "play … on A800S rear" arrives as a search query: "front" picks the front camera,
     * anything else (including an empty query) the rear one.
     */
    fun sideForQuery(query: String?): CameraSide =
        if (query?.contains("front", ignoreCase = true) == true) CameraSide.FRONT else CameraSide.REAR

    fun title(side: CameraSide): String = if (side == CameraSide.REAR) tr("Rear camera") else tr("Front camera")

    // ---- Cameras ----

    /** Now playing / tile subtitle: "Recording · 4K + 1080p", or why there is no picture. */
    fun cameraSubtitle(c: ConnectionState, s: CameraState?, failure: String? = null): String {
        linkProblem(c)?.let { return it }
        if (failure != null) return failure
        return CarModel.statusText(CarInputs(c, s, emptySet(), null))
    }

    /** The grid tile's short line: "Live · Recording" (tiles truncate long text). */
    fun tileSubtitle(c: ConnectionState, s: CameraState?): String {
        linkProblem(c)?.let { return if (CarModel.linkView(c) == LinkView.CONNECTING) tr("Connecting…") else tr("Not connected") }
        return when (s?.recording?.state) {
            RecordingState.RECORDING -> tr("Live · Recording")
            RecordingState.STOPPED -> tr("Live · Not recording")
            RecordingState.STARTING -> tr("Live · Starting")
            RecordingState.ERROR -> tr("Live · Rec. error")
            RecordingState.UNKNOWN, null -> tr("Live · Connected")
        }
    }

    private fun linkProblem(c: ConnectionState): String? = when (CarModel.linkView(c)) {
        LinkView.CONNECTED -> null
        LinkView.CONNECTING -> tr("Connecting to the camera…")
        LinkView.NOT_REACHABLE -> CarModel.NOT_CONNECTED
        LinkView.NOT_PAIRED -> tr("No camera paired · pair on your phone")
        LinkView.PAIR_AGAIN -> tr("Pair again on your phone")
    }

    // ---- Events ----

    data class EventItem(
        val clipId: String,
        val title: String,
        val subtitle: String,
        val group: String,
        /** Impacts only: a marked moment is the driver's own choice, nothing to undo. */
        val canNotEvent: Boolean,
        val thumbPath: String?,
    )

    val TODAY: String get() = tr("Today")
    val EARLIER: String get() = tr("Earlier")

    /**
     * Event and parking clips, newest first, as list items: "Impact · 0.9 g" or "Locked by you",
     * "18:42 · near Airport". Groups are contiguous (Android Auto starts a new group whenever the
     * title changes), so Today's come first and then Earlier.
     */
    fun events(clips: List<Clip>, trips: List<Trips.Trip>, zone: ZoneId, today: LocalDate, limit: Int = 20): List<EventItem> =
        clips.filter { it.category == ClipCategory.EVENT || it.category == ClipCategory.PARKING }
            .distinctBy { it.id }
            .sortedByDescending { it.localTime }
            .take(limit)
            .map { c ->
                val marked = c.reason == "marked" || c.reason == "manual" || c.type == "MK"
                val title = when {
                    marked -> tr("Locked by you")
                    c.category == ClipCategory.PARKING -> c.gPeak?.let { tr("Parking impact · {0}", CarModel.g(it)) } ?: tr("Parking impact")
                    else -> c.gPeak?.let { tr("Impact · {0}", CarModel.g(it)) } ?: tr("Impact")
                }
                val day = c.localTime.toLocalDate()
                val time = c.localTime.toLocalTime().format(DateTimeFormatter.ofPattern("HH:mm", Locale.getDefault()))
                val whenText = if (day == today) time else "${day.format(DateTimeFormatter.ofPattern("EEE d MMM", Locale.getDefault()))} $time"
                val place = place(c.localTime.atZone(zone).toInstant(), trips)
                EventItem(
                    clipId = c.id,
                    title = title,
                    subtitle = listOfNotNull(whenText, place).joinToString(" · "),
                    group = if (day == today) TODAY else EARLIER,
                    canNotEvent = !marked && c.category == ClipCategory.EVENT && c.protected,
                    thumbPath = c.files.firstOrNull { it.camera == CameraSide.FRONT && it.thumb }?.path ?: c.files.firstOrNull { it.thumb }?.path,
                )
            }

    /** "near Airport" while driving, "parked at Home" after a drive (same day rule as Trips). */
    fun place(t: Instant, trips: List<Trips.Trip>): String? {
        trips.firstOrNull { !t.isBefore(it.start) && !t.isAfter(it.end) }?.let { return tr("near {0}", it.to) }
        val before = trips.filter { !it.end.isAfter(t) }.maxByOrNull { it.end } ?: return null
        return if (t.epochSecond - before.end.epochSecond <= PARKED_MAX_S) tr("parked at {0}", before.to) else null
    }

    private const val PARKED_MAX_S = 24 * 3600L

    // ---- Camera status ----

    enum class Tone { RECORDING, HEAT, ACCENT }

    enum class StatusLine {
        STORAGE, HEAT, GPS, MIC, POWER;

        val title: String
            get() = when (this) {
                STORAGE -> tr("Storage")
                HEAT -> tr("Heat")
                GPS -> "GPS"
                MIC -> tr("Mic")
                POWER -> tr("Power")
            }
    }

    data class StatusItem(val line: StatusLine, val subtitle: String, val tone: Tone)

    fun statusItems(c: ConnectionState, s: CameraState?): List<StatusItem> {
        val st = if (c is ConnectionState.Connected) s else null
        val dash = "–"
        val mic = st?.recording?.audio
        val heatStep = st?.thermal?.step ?: 0
        return listOf(
            StatusItem(StatusLine.STORAGE, st?.let(CarModel::storageText) ?: dash, Tone.ACCENT),
            StatusItem(StatusLine.HEAT, st?.let(CarModel::heatText) ?: dash, if (heatStep > 0) Tone.HEAT else Tone.ACCENT),
            StatusItem(StatusLine.GPS, st?.let(CarModel::gpsText) ?: dash, Tone.ACCENT),
            StatusItem(StatusLine.MIC, if (mic == null) dash else if (mic) tr("On · sound is recorded") else tr("Muted"), if (mic == true) Tone.RECORDING else Tone.ACCENT),
            StatusItem(StatusLine.POWER, st?.let(CarModel::powerText) ?: dash, Tone.ACCENT),
        )
    }

    /** Subtitle of a paused camera (its last picture stays, dimmed). */
    val PAUSED: String get() = tr("Paused")

    // ---- Artwork shape ----

    /**
     * How a 16:9 camera frame fills Android Auto's square artwork (phone setting "Media card
     * picture"). The full width stays available in the live view (variant B).
     */
    enum class Picture {
        FIT,
        CROP_4_3,
        SQUARE;

        val label: String
            get() = when (this) {
                FIT -> tr("Fit 16:9")
                CROP_4_3 -> tr("4:3 crop")
                SQUARE -> tr("Square fill")
            }

        companion object {
            val DEFAULT = CROP_4_3
            fun parse(s: String?): Picture = entries.firstOrNull { it.name == s } ?: DEFAULT
        }
    }

    /** Which part of the frame ([src]) goes where in the square ([dst]); [backdrop]: blurred fill around it. */
    data class ArtLayout(val src: Box, val dst: Box, val backdrop: Boolean)

    fun artLayout(p: Picture, frameW: Int, frameH: Int, side: Int): ArtLayout {
        val full = Box(0, 0, frameW, frameH)
        return when (p) {
            Picture.FIT -> {
                val m = side / 24
                val w = side - 2 * m
                val h = (w.toLong() * frameH / frameW).toInt()
                ArtLayout(full, Box(m, (side - h) / 2, w, h), backdrop = true)
            }
            Picture.CROP_4_3 -> {
                val src = centreCrop(frameW, frameH, 4, 3)
                val h = side * 3 / 4
                ArtLayout(src, Box(0, (side - h) / 2, side, h), backdrop = true)
            }
            Picture.SQUARE -> ArtLayout(centreCrop(frameW, frameH, 1, 1), Box(0, 0, side, side), backdrop = false)
        }
    }

    /** The largest centred [aw]:[ah] part of a [w]×[h] frame. */
    fun centreCrop(w: Int, h: Int, aw: Int, ah: Int): Box =
        if (w.toLong() * ah > h.toLong() * aw) {
            val cw = (h.toLong() * aw / ah).toInt()
            Box((w - cw) / 2, 0, cw, h)
        } else {
            val ch = (w.toLong() * ah / aw).toInt()
            Box(0, (h - ch) / 2, w, ch)
        }

    // ---- Artwork cadence ----

    /**
     * How often the playing camera's artwork is replaced. The picture comes from the live stream
     * (frames arrive many times a second), so this is only Android Auto's redraw rate, measured in
     * the DHU (README "Android Auto"). [DEFAULT_ART_MS] is the best sustained rate found.
     */
    const val DEFAULT_ART_MS = 200L

    /** Stills when live is unavailable (heat, too many viewers): the camera's rule (API §6, 2–5 s). */
    fun refreshMs(serverHintS: Int?): Long = dtt.a800s.camera.logic.PictureRules.refreshIntervalS(serverHintS) * 1_000L

    /**
     * Debug builds only: `files/media_debug.properties` (`art_ms`, `counter`, `picture` overriding
     * the phone setting), absent by default.
     */
    data class Tuning(val artMs: Long = DEFAULT_ART_MS, val counter: Boolean = false, val picture: Picture? = null) {
        companion object {
            fun parse(text: String?): Tuning {
                if (text.isNullOrBlank()) return Tuning()
                val kv = text.lines().mapNotNull { l -> l.split('=', limit = 2).takeIf { it.size == 2 }?.let { it[0].trim() to it[1].trim() } }.toMap()
                return Tuning(
                    artMs = kv["art_ms"]?.toLongOrNull()?.coerceIn(MIN_ART_MS, 10_000L) ?: DEFAULT_ART_MS,
                    counter = kv["counter"] == "true",
                    picture = kv["picture"]?.let { v -> Picture.entries.firstOrNull { it.name == v } },
                )
            }

            const val MIN_ART_MS = 50L
        }
    }

    fun clock(t: Instant, zone: ZoneId): String =
        LocalDateTime.ofInstant(t, zone).toLocalTime().format(DateTimeFormatter.ofPattern("HH:mm:ss", Locale.ROOT))
}
