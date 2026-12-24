package dtt.a800s.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.speedcam.CountryListsState
import dtt.a800s.speedcam.ListError
import dtt.a800s.speedcam.NetbusState
import dtt.a800s.speedcam.SpeedcamVersion
import dtt.a800s.speedcam.WorldRecord
import dtt.a800s.speedcam.WorldSpeedcams
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.Haptics
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import java.text.Collator
import java.text.NumberFormat
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale

/** The countries part of Settings › Speed cameras. */
data class CountriesUi(
    /** "Slovenia, Croatia". */
    val names: String,
    /** India is chosen: netbus.in's rows show. */
    val india: Boolean,
    /** The other countries' lists, a line each, then the last check; null when India is the only one. */
    val osm: String?,
    val osmError: Boolean,
    val checking: Boolean,
    /** What does not fit on the camera; null when everything does. */
    val partial: String?,
    /** The credits of the list for the camera; empty: netbus.in's, or none made yet. */
    val sources: List<SpeedcamSource>,
)

/** One line of the country page. */
data class CountryChoice(val code: String, val name: String, val sub: String, val chosen: Boolean)

/** Pure text for the countries, so it is tested without Android. */
object CountriesText {
    fun name(code: String, locale: Locale): String =
        runCatching { Locale.Builder().setRegion(code).build().getDisplayCountry(locale) }.getOrNull()?.takeIf { it.isNotBlank() } ?: code

    private fun number(n: Int, locale: Locale) = NumberFormat.getIntegerInstance(locale).format(n)

    private fun day(date: String, locale: Locale): String =
        SpeedcamVersion.date(date)?.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(locale)) ?: date

    private fun counted(cameras: Int, date: String, locale: Locale): String =
        trn(cameras, "{1} camera, {2}", "{1} cameras, {2}", number(cameras, locale), day(date, locale))

    fun ui(
        chosen: List<String>, record: WorldRecord, lists: CountryListsState, checking: Boolean, nowMs: Long,
        zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault(),
    ): CountriesUi {
        val others = chosen - WorldSpeedcams.INDIA
        val lines = others.map { c ->
            val held = lists.held[c]
            val what = when {
                held != null -> counted(held.cameras, held.updated, locale)
                lists.index != null && lists.index.of(c) == null -> tr("no list for this country")
                else -> tr("not downloaded yet")
            }
            tr("{0}: {1}", name(c, locale), what)
        }
        val checked = lists.lastSuccessMs?.let { SpeedcamText.moment(it, nowMs, zone, locale) }
        val last = when {
            checking -> tr("Checking…")
            lists.error == ListError.NONE_YET -> tr("The lists for other countries are not published yet")
            lists.error == ListError.OFFLINE -> tr("Couldn't download: no connection. It tries again by itself")
            lists.error != null -> tr("Couldn't download the lists. It tries again by itself")
            checked != null -> tr("Checked {0}", checked)
            else -> tr("Checked once a day on any network")
        }
        // A choice made a moment ago is not in the list yet.
        val short = record.parts.filter { it.sent < it.total && it.code in chosen }
        val partial = short.takeIf { it.isNotEmpty() }?.let { parts ->
            val each = parts.joinToString("\n") { p ->
                if (p.sent == 0) tr("{0}: left out", name(p.code, locale))
                else tr("{0}: {1} of {2}", name(p.code, locale), number(p.sent, locale), number(p.total, locale))
            }
            tr("The camera holds {0} cameras. Your own country goes first, then the nearest ones.", number(SpeedcamLimits.MAX_CAMERAS, locale)) + "\n" + each
        }
        return CountriesUi(
            names = chosen.joinToString(", ") { name(it, locale) }.ifEmpty { tr("None chosen. The camera keeps its last list") },
            india = WorldSpeedcams.INDIA in chosen,
            osm = others.takeIf { it.isNotEmpty() }?.let { (lines + last).joinToString("\n") },
            osmError = lists.error != null && !checking, checking = checking, partial = partial,
            sources = if (others.isEmpty()) emptyList() else record.sources.map { it.toSource() },
        )
    }

    /** The chosen countries first, then the rest, each by name; [search] in names and codes. */
    fun choices(chosen: List<String>, netbus: NetbusState, lists: CountryListsState, search: String, locale: Locale = Locale.getDefault()): List<CountryChoice> {
        val listed = lists.index?.countries.orEmpty().associateBy { it.code }
        val order = Collator.getInstance(locale)
        val q = search.trim().lowercase(locale)
        return (listed.keys + chosen + WorldSpeedcams.INDIA).map { c ->
            val e = listed[c]
            val sub = when {
                c == WorldSpeedcams.INDIA && netbus.version != null -> trn(netbus.count, "{1} camera, from netbus.in", "{1} cameras, from netbus.in", number(netbus.count, locale))
                c == WorldSpeedcams.INDIA -> tr("From netbus.in")
                e != null -> counted(e.cameras, e.updated, locale)
                lists.index != null -> tr("no list for this country")
                else -> tr("not downloaded yet")
            }
            CountryChoice(c, name(c, locale), sub, c in chosen)
        }.filter { q.isEmpty() || q in it.name.lowercase(locale) || q == it.code.lowercase(locale) }
            .sortedWith(compareByDescending<CountryChoice> { it.chosen }.then { a, b -> order.compare(a.name, b.name) })
    }
}

/** The group *Countries* under the camera's alert settings. */
@Composable
internal fun SpeedcamCountryGroup(ui: CountriesUi, haptics: Haptics, onChoose: () -> Unit, onCheckNow: () -> Unit) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val note = Modifier.padding(start = 4.dp, top = 6.dp)
    val count = if (ui.osm != null) 2 else 1
    Column(Modifier.padding(top = 12.dp)) {
        BoardGroup {
            BoardRow(
                tr("Countries"), groupShape(0, count), subtitle = ui.names,
                leading = { BlobIcon(DttIcons.Info, SHAPES[0], BlobTone.Primary) },
                onClick = onChoose, onClickLabel = tr("Choose countries"), trailing = { Chevron() },
            )
            ui.osm?.let {
                BoardRow(
                    "OpenStreetMap", groupShape(1, count), subtitle = it,
                    leading = { BlobIcon(BoardIcons.Download, SHAPES[1], BlobTone.Primary) },
                    trailing = if (ui.india) null else {
                        {
                            FilledTonalButton(onClick = { haptics.perform(HapticEvent.Press); onCheckNow() }, enabled = !ui.checking) {
                                Text(if (ui.checking) tr("Checking") else tr("Check now"))
                            }
                        }
                    },
                )
            }
        }
        ui.partial?.let { Txt(it, style = BoardText.rowSub, color = muted, modifier = note) }
        Txt(
            tr("Some countries, such as Germany, France and Switzerland, do not allow camera warnings while driving, so there are no lists for them. Check the rules where you drive."),
            style = BoardText.rowSub, color = muted, modifier = note,
        )
    }
}

class SpeedcamCountriesViewModel(private val world: WorldSpeedcams) : ViewModel() {
    data class State(val chosen: List<String>, val netbus: NetbusState, val lists: CountryListsState, val checking: Boolean)

    private fun state(checking: Boolean) = State(world.chosen(), world.netbus.state.value, world.lists.state.value, checking)

    val state: StateFlow<State> = combine(world.record, world.netbus.state, world.lists.state, world.checking) { _, _, _, c -> state(c) }
        .stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), state(false))

    fun load() {
        viewModelScope.launch { world.loadIndex() }
    }

    fun choose(code: String, on: Boolean) = world.choose(code, on)
}

/** Settings › Speed cameras › Countries: whose cameras this phone sends to the camera. */
@Composable
fun SpeedcamCountriesScreen(vm: SpeedcamCountriesViewModel, onBack: () -> Unit) {
    val state by vm.state.collectAsStateWithLifecycle()
    LaunchedEffect(vm) { vm.load() }
    var search by rememberSaveable { mutableStateOf("") }
    // Ticked rows stay where they are until the page opens again: they do not run from the finger.
    val top = remember { state.chosen }
    val rows = remember(state, search) {
        val now = state.chosen.toSet()
        CountriesText.choices(top, state.netbus, state.lists, search).map { it.copy(chosen = it.code in now) }
    }
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    LazySubScreen(tr("Countries"), onBack) {
        item(key = "about") {
            Column(Modifier.padding(horizontal = 20.dp)) {
                Txt(
                    tr("Choose the countries you drive in. This phone downloads their speed cameras and sends them to the camera. Your position is never sent."),
                    style = BoardText.rowSub, color = muted,
                )
                OutlinedTextField(
                    search, { search = it }, label = { Txt(tr("Find a country"), BoardText.rowSub) }, singleLine = true,
                    modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                )
                if (state.lists.index == null) {
                    val why = if (state.checking) tr("Checking…") else when (state.lists.error) {
                        ListError.NONE_YET -> tr("The lists for other countries are not published yet")
                        null -> null
                        else -> tr("Couldn't download the list of countries. Check the phone's internet connection.")
                    }
                    why?.let { Txt(it, style = BoardText.rowSub, color = muted, modifier = Modifier.padding(bottom = 12.dp)) }
                }
            }
        }
        itemsIndexed(rows, key = { _, r -> r.code }) { i, r ->
            BoardRow(
                r.name, groupShape(i, rows.size), modifier = Modifier.padding(start = 16.dp, end = 16.dp, bottom = 2.dp), subtitle = r.sub,
                toggled = r.chosen, onToggle = { vm.choose(r.code, it) }, trailing = { BoardSwitch(r.chosen, null) },
            )
        }
        item(key = "credit") {
            Txt(
                tr("Cameras outside India: © OpenStreetMap contributors, Open Database Licence (ODbL) 1.0. How complete they are differs by country."),
                style = BoardText.rowSub, color = muted, modifier = Modifier.padding(horizontal = 20.dp, vertical = 12.dp),
            )
        }
    }
}
