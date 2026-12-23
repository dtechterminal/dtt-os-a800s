package dtt.a800s.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.i18n.tr
import dtt.a800s.speedcam.NetbusRefresher
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.theme.Txt

/** Settings › Licences and data sources: the credits the data and font licences ask for. */
@Composable
fun LicencesScreen(speedcams: NetbusRefresher, onBack: () -> Unit) {
    val state by speedcams.state.collectAsStateWithLifecycle()
    val sources = state.sources.map { it.toSource() }.ifEmpty { SpeedcamText.DEFAULT_SOURCES }
    SubScreen(tr("Licences"), onBack) {
        Group(
            tr("Speed cameras"),
            tr("From netbus.in (netbus.in/drive), fetched by this phone and sent only to its own camera."),
            sources.map { it.name.removePrefix("netbus.in ").replaceFirstChar { c -> c.uppercase() } to credit(it) },
        )
        Group(
            tr("Speed cameras outside India"), null,
            listOf("OpenStreetMap" to tr("© OpenStreetMap contributors, available under the Open Database Licence (ODbL) 1.0, openstreetmap.org/copyright. The lists by country are a database made from it, under the same licence.")),
        )
        Group(
            tr("Maps"),
            null,
            listOf(
                tr("Map data") to tr("© OpenStreetMap contributors, available under the Open Database Licence (ODbL) 1.0, openstreetmap.org/copyright"),
                tr("Map styles") to "VersaTiles style (MIT); style metadata CC0",
                tr("Map library") to "MapLibre Native (BSD-2-Clause)",
            ),
        )
        VoiceCredits()
        Group(
            tr("App"),
            null,
            listOf(
                tr("Font") to "Google Sans Flex, SIL Open Font License 1.1",
                tr("Libraries") to "AndroidX, Kotlin, kotlinx, OkHttp, Media3, CameraX, ZXing: Apache-2.0; UniFFI runtime: MPL-2.0; JNA: Apache-2.0",
            ),
        )
        Spacer(Modifier.height(20.dp))
    }
}

/** The camera's voices (voice/README.md "Voices and licences"): their CC BY licences ask for these credits. */
@Composable
private fun VoiceCredits() = Group(
    tr("Camera voices"),
    tr("All of them are computer voices, not recordings of a person."),
    listOf(
        "English, हिन्दी, Español, Português" to "Kokoro-82M by hexgrad (Apache-2.0)",
        "Русский" to "Piper, voice natasha: SOVA Dataset by Virtual Assistant, LLC (CC BY 4.0) and Hi-Fi TTS by Bakhturina et al. (CC BY 4.0)",
        "Türkçe" to "Piper, voice antalia by ozgurguler: Antalia Turkish single-speaker scripted speech by Patientdesk.ai (CC BY 4.0)",
        "Polski" to "Piper, voice mc_speech: The MC Speech Dataset (CC0)",
        "فارسی" to "Ava-82M by Nimruz (Apache-2.0), made from Kokoro-82M and Mana-TTS (CC0)",
    ),
)

private fun credit(s: SpeedcamSource): String =
    listOfNotNull(
        s.attribution,
        if (s.licence.isNotBlank()) tr("Licence: {0}", s.licence) else null,
        s.updated?.let { tr("Data of {0}", it) },
    ).joinToString(". ")

@Composable
private fun Group(title: String, note: String?, rows: List<Pair<String, String>>) {
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp)) {
        BoardSection(title, Modifier.padding(bottom = 12.dp))
        BoardGroup {
            rows.forEachIndexed { i, (name, text) -> BoardRow(name, groupShape(i, rows.size), subtitle = text) }
        }
        note?.let { Txt(it, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(start = 4.dp, top = 6.dp)) }
    }
}
