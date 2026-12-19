package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.speedcam.CameraSpeedcams
import dtt.a800s.speedcam.NetbusRefresher
import dtt.a800s.speedcam.NetbusState
import dtt.a800s.speedcam.RefreshOutcome
import dtt.a800s.speedcam.SpeedcamPush
import dtt.a800s.speedcam.SpeedcamVersion
import dtt.a800s.speedcam.Trigger
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import java.text.NumberFormat
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale

/** The Speed cameras section of Settings. */
data class SpeedcamsUi(
    val listTitle: String,
    /** "3,837 cameras · updated 15 Dec 2026 · checked today 01:15", or the last error and when it tries again. */
    val listSub: String,
    val listError: Boolean,
    val checking: Boolean,
    /** Under "On the camera": "3,837 cameras, synced today 01:16", "Not synced yet", … */
    val camera: String,
    val cameraError: Boolean,
    /** The camera's software can take a list (feature `speedcams`); else the camera rows are hidden. */
    val cameraSupported: Boolean,
    val sources: List<SpeedcamSource>,
    /** Send netbus's `other` cameras (OSM traffic surveillance) too; a phone setting, off by default. */
    val includeOther: Boolean = false,
    val otherSub: String = "",
)

/** Pure text for [SpeedcamsUi], so it is tested without Android. */
object SpeedcamText {
    /** Credits shown before the first download (as netbus.in gave them on 20 Dec 2026). */
    val DEFAULT_SOURCES = listOf(
        SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik"),
        SpeedcamSource("netbus.in government-verified layer", "Public Government / Verified Open Data", "Official State Traffic Police, Highway Authorities (RTI / Public Portals) & NetBus Verified"),
    )

    fun ui(s: NetbusState, checking: Boolean, cam: CameraSpeedcams, nowMs: Long, zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault()): SpeedcamsUi {
        val n = NumberFormat.getIntegerInstance(locale)
        val have = s.version != null
        val parts = buildList {
            add(if (have) "${n.format(s.count)} cameras" else "Not downloaded yet")
            SpeedcamVersion.date(s.updated)?.let { add("updated ${it.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(locale))}") }
            when {
                checking -> add("checking…")
                s.lastError != null -> {
                    add(s.lastError)
                    s.nextAttemptMs?.let { add("tries again ${moment(it, nowMs, zone, locale)}") }
                }
                s.lastCheckMs != null -> add("checked ${moment(s.lastCheckMs, nowMs, zone, locale)}")
                else -> add("checked once a day on any network")
            }
        }
        val camera = when {
            !cam.connected -> "Shows when the camera is connected"
            !cam.supported -> "This camera's software has no speed-camera alerts yet"
            cam.sending -> "Sending to the camera…"
            cam.error != null -> cam.error
            !cam.read -> "Reading the camera…"
            cam.status == null -> "Not synced yet"
            else -> buildString {
                append("${n.format(cam.status.count)} cameras")
                val fetched = cam.status.fetchedAt
                when {
                    cam.sentAtMs != null -> append(", synced ${moment(cam.sentAtMs, nowMs, zone, locale)}")
                    fetched != null -> append(", list fetched ${moment(fetched.toEpochMilli(), nowMs, zone, locale)}")
                }
                if (s.version != null && cam.status.version != s.version) append(" (an older list)")
            }
        }
        return SpeedcamsUi(
            listTitle = "netbus.in", listSub = parts.joinToString(" · "), listError = s.lastError != null && !checking, checking = checking,
            camera = camera, cameraError = cam.error != null, cameraSupported = cam.supported,
            sources = s.sources.map { it.toSource() }.ifEmpty { DEFAULT_SOURCES },
            includeOther = s.includeOther,
            otherSub = "OpenStreetMap traffic-surveillance cameras" +
                (if (have && s.otherCount > 0) " (${n.format(s.otherCount)})" else "") +
                if (s.includeOther) ". Sent to the camera; many don't enforce speed" else ". Not sent to the camera; many don't enforce speed",
        )
    }

    /** "today 01:15", "yesterday 22:10", "15 Dec 09:00". */
    fun moment(ms: Long, nowMs: Long, zone: ZoneId, locale: Locale): String {
        val t = LocalDateTime.ofInstant(Instant.ofEpochMilli(ms), zone)
        val today = Instant.ofEpochMilli(nowMs).atZone(zone).toLocalDate()
        val time = t.toLocalTime().format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withLocale(locale))
        return when (t.toLocalDate()) {
            today -> "today $time"
            today.minusDays(1) -> "yesterday $time"
            today.plusDays(1) -> "tomorrow $time"
            else -> "${t.format(DateTimeFormatter.ofPattern("d MMM", locale))} $time"
        }
    }

    /** One line per source: "OpenStreetMap layer: © OpenStreetMap contributors via Geofabrik (ODbL 1.0)". */
    fun credits(sources: List<SpeedcamSource>): String = sources.joinToString("\n") { s ->
        val name = s.name.removePrefix("netbus.in ").replaceFirstChar { it.uppercase() }
        "$name: ${s.attribution}" + if (s.licence.isNotBlank()) " (${s.licence})" else ""
    }
}

class SpeedcamsViewModel(
    private val refresher: NetbusRefresher,
    private val push: SpeedcamPush,
    private val clock: () -> Long = System::currentTimeMillis,
) : ViewModel() {
    private val tick = MutableStateFlow(0)

    val ui: StateFlow<SpeedcamsUi> = combine(refresher.state, refresher.checking, push.camera, tick) { s, c, cam, _ ->
        SpeedcamText.ui(s, c, cam, clock())
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), SpeedcamText.ui(refresher.state.value, false, push.camera.value, clock()))

    /** Send `other` cameras or not: the list is rebuilt on the phone (no download) and reaches the camera as any new list. */
    fun setIncludeOther(on: Boolean) {
        viewModelScope.launch { refresher.setIncludeOther(on) }
    }

    /** "Check now": netbus (at most once a minute), then the camera again. Never blocks the screen. */
    fun checkNow() {
        viewModelScope.launch {
            val r = refresher.refresh(Trigger.MANUAL)
            if (r !is RefreshOutcome.Updated) push.poke() // a new list reaches the camera by itself
            tick.value++
        }
    }
}
