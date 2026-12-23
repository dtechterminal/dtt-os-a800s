package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.speedcam.CameraSpeedcams
import dtt.a800s.speedcam.NetbusState
import dtt.a800s.speedcam.RefreshOutcome
import dtt.a800s.speedcam.SpeedcamPush
import dtt.a800s.speedcam.SpeedcamVersion
import dtt.a800s.speedcam.SpeedcamVoices
import dtt.a800s.speedcam.Trigger
import dtt.a800s.speedcam.WorldSpeedcams
import dtt.a800s.ui.haptics.HapticEvent
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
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
    /** The alert voice row; null when the app carries no voice (the camera chimes). */
    val voice: AlertVoiceUi? = null,
    /** Which countries the cameras are from; null draws India's rows alone. */
    val countries: CountriesUi? = null,
)

/** Settings › Speed cameras › Alert voice: the owner's pick and what the camera has. */
data class AlertVoiceUi(
    /** "हिन्दी · Kokoro Alpha\nOn the camera: English · Kokoro Heart". */
    val sub: String,
    val options: List<AlertVoiceOption>,
)

/** One choice: [label] is the pack's own ("हिन्दी · Kokoro Alpha"), [sub] the same in English ("Hindi · Kokoro Alpha"). */
data class AlertVoiceOption(val language: String, val label: String, val sub: String, val selected: Boolean)

/** Pure text for [SpeedcamsUi], so it is tested without Android. */
object SpeedcamText {
    /** Credits shown before the first download (as netbus.in gave them on 20 Dec 2026). */
    val DEFAULT_SOURCES = listOf(
        SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik"),
        SpeedcamSource("netbus.in government-verified layer", "Public Government / Verified Open Data", "Official State Traffic Police, Highway Authorities (RTI / Public Portals) & NetBus Verified"),
    )

    fun ui(
        s: NetbusState, checking: Boolean, cam: CameraSpeedcams, nowMs: Long, zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault(),
        carried: List<VoicePackRef> = emptyList(), voiceLanguage: String = SpeedcamVoices.DEFAULT,
        /** The list this phone sends: netbus.in's, or the one of the chosen countries. */
        version: String? = s.version,
    ): SpeedcamsUi {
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
                if (version != null && cam.status.version != version) append(" (an older list)")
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
            voice = voice(cam, carried, voiceLanguage),
        )
    }

    /** The alert voice row: the chosen voice, then what the camera has. */
    fun voice(cam: CameraSpeedcams, carried: List<VoicePackRef>, language: String): AlertVoiceUi? {
        val chosen = SpeedcamVoices.pick(carried, language) ?: return null
        val active = cam.voice?.active
        val onCamera = when {
            !cam.connected -> "The camera's voice shows when it is connected"
            !cam.supported -> "This camera's software has no speed-camera alerts yet"
            cam.voiceSending -> "Sending to the camera…"
            cam.voice == null -> "Reading the camera…"
            active == null -> "On the camera: none yet (it chimes)"
            else -> "On the camera: ${active.label}"
        }
        val options = SpeedcamVoices.ordered(carried).map {
            AlertVoiceOption(it.language, it.label, SpeedcamVoices.englishLabel(it), selected = it.id == chosen.id)
        }
        return AlertVoiceUi("${chosen.label}\n$onCamera", options)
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
    private val world: WorldSpeedcams,
    private val push: SpeedcamPush,
    private val clock: () -> Long = System::currentTimeMillis,
) : ViewModel() {
    private val tick = MutableStateFlow(0)
    private val carried = MutableStateFlow<List<VoicePackRef>>(emptyList())

    private val refresher = world.netbus

    private fun countries(checking: Boolean) = CountriesText.ui(world.chosen(), world.record.value, world.lists.state.value, checking, clock())

    /** With the countries, and the credits of what is sent. */
    private fun SpeedcamsUi.with(c: CountriesUi) = copy(countries = c, sources = c.sources.ifEmpty { if (c.india) sources else listOf(WorldSpeedcams.osmSource(null)) })

    private val lists = combine(world.record, world.lists.state, world.lists.checking, world.current) { _, _, c, _ -> c }

    val ui: StateFlow<SpeedcamsUi> = combine(
        combine(refresher.state, refresher.checking, push.camera, tick) { s, c, cam, _ -> Triple(s, c, cam) },
        carried,
        push.voiceLanguage,
        lists,
    ) { (s, c, cam), packs, language, checking ->
        SpeedcamText.ui(s, c, cam, clock(), carried = packs, voiceLanguage = language, version = world.current.value?.version).with(countries(checking))
    }.stateIn(
        viewModelScope, SharingStarted.WhileSubscribed(5_000),
        SpeedcamText.ui(refresher.state.value, false, push.camera.value, clock(), version = world.current.value?.version).with(countries(false)),
    )

    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 1)
    /** How "Check now" ended, to be felt; the checks in the background are silent. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    init {
        viewModelScope.launch { carried.value = push.carriedVoices() }
    }

    /** Alert voice: the carried pack in [language] goes to the camera now, or on the next connect. */
    fun chooseVoice(language: String) {
        viewModelScope.launch { push.chooseVoice(language) }
    }

    /** Send `other` cameras or not: the list is rebuilt on the phone (no download) and reaches the camera as any new list. */
    fun setIncludeOther(on: Boolean) {
        viewModelScope.launch { world.setIncludeOther(on) }
    }

    /** "Check now": the lists (at most once a minute), then the camera again. Never blocks the screen. */
    fun checkNow() {
        viewModelScope.launch {
            val r = world.refresh(Trigger.MANUAL)
            when (r) {
                is RefreshOutcome.Updated, RefreshOutcome.Unchanged -> _outcomes.tryEmit(HapticEvent.Success)
                is RefreshOutcome.Failed -> _outcomes.tryEmit(HapticEvent.Error)
                is RefreshOutcome.Skipped -> Unit
            }
            if (r !is RefreshOutcome.Updated) push.poke() // a new list reaches the camera by itself
            tick.value++
        }
    }
}
