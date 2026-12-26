package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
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
import java.io.InputStream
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
            add(if (have) trn(s.count, "{1} camera", "{1} cameras", n.format(s.count)) else tr("Not downloaded yet"))
            SpeedcamVersion.date(s.updated)?.let { add(tr("updated {0}", it.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(locale)))) }
            when {
                checking -> add(tr("checking…"))
                s.lastError != null -> {
                    add(s.lastError)
                    s.nextAttemptMs?.let { add(tr("tries again {0}", moment(it, nowMs, zone, locale))) }
                }
                s.lastCheckMs != null -> add(tr("checked {0}", moment(s.lastCheckMs, nowMs, zone, locale)))
                else -> add(tr("checked once a day on any network"))
            }
        }
        val camera = when {
            !cam.connected -> tr("Shows when the camera is connected")
            !cam.supported -> tr("This camera's software has no speed-camera alerts yet")
            cam.sending -> tr("Sending to the camera…")
            cam.error != null -> cam.error
            !cam.read -> tr("Reading the camera…")
            cam.status == null -> tr("Not synced yet")
            else -> {
                val count = trn(cam.status.count, "{1} camera", "{1} cameras", n.format(cam.status.count))
                val fetched = cam.status.fetchedAt
                val text = when {
                    cam.sentAtMs != null -> tr("{0}, synced {1}", count, moment(cam.sentAtMs, nowMs, zone, locale))
                    fetched != null -> tr("{0}, list fetched {1}", count, moment(fetched.toEpochMilli(), nowMs, zone, locale))
                    else -> count
                }
                if (version != null && cam.status.version != version) tr("{0} (an older list)", text) else text
            }
        }
        return SpeedcamsUi(
            listTitle = "netbus.in", listSub = parts.joinToString(" · "), listError = s.lastError != null && !checking, checking = checking,
            camera = camera, cameraError = cam.error != null, cameraSupported = cam.supported,
            sources = s.sources.map { it.toSource() }.ifEmpty { DEFAULT_SOURCES },
            includeOther = s.includeOther,
            otherSub = when {
                have && s.otherCount > 0 && s.includeOther -> tr("OpenStreetMap traffic-surveillance cameras ({0}). Sent to the camera; many don't enforce speed", n.format(s.otherCount))
                have && s.otherCount > 0 -> tr("OpenStreetMap traffic-surveillance cameras ({0}). Not sent to the camera; many don't enforce speed", n.format(s.otherCount))
                s.includeOther -> tr("OpenStreetMap traffic-surveillance cameras. Sent to the camera; many don't enforce speed")
                else -> tr("OpenStreetMap traffic-surveillance cameras. Not sent to the camera; many don't enforce speed")
            },
            voice = voice(cam, carried, voiceLanguage),
        )
    }

    /** The alert voice row: the chosen voice, then what the camera has. */
    fun voice(cam: CameraSpeedcams, carried: List<VoicePackRef>, language: String): AlertVoiceUi? {
        val chosen = SpeedcamVoices.pick(carried, language) ?: return null
        val active = cam.voice?.active
        val onCamera = when {
            !cam.connected -> tr("The camera's voice shows when it is connected")
            !cam.supported -> tr("This camera's software has no speed-camera alerts yet")
            cam.voiceSending -> tr("Sending to the camera…")
            cam.voice == null -> tr("Reading the camera…")
            active == null -> tr("On the camera: none yet (it chimes)")
            else -> tr("On the camera: {0}", active.label)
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
            today -> tr("today {0}", time)
            today.minusDays(1) -> tr("yesterday {0}", time)
            today.plusDays(1) -> tr("tomorrow {0}", time)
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

    private fun countries(checking: Boolean) = CountriesText.ui(world.chosen(), world.record.value, world.lists.state.value, checking, clock(), own = world.own.state.value)

    /** With the countries, and the credits of what is sent. */
    private fun SpeedcamsUi.with(c: CountriesUi) = copy(countries = c, sources = c.sources.ifEmpty { if (c.india) sources else listOf(WorldSpeedcams.osmSource(null)) })

    private val lists = combine(world.record, world.lists.state, world.lists.checking, world.current, world.own.state) { _, _, c, _, _ -> c }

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

    /** The owner's own camera file; the list made with it reaches the camera as any new list. */
    fun importFile(name: String, open: () -> InputStream?) {
        viewModelScope.launch { _outcomes.tryEmit(if (world.importFile(name, open)) HapticEvent.Success else HapticEvent.Error) }
    }

    fun removeFile() {
        viewModelScope.launch { world.removeFile() }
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
