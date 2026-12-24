package dtt.a800s.ui.settings

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.logic.OnTheVideo
import dtt.a800s.i18n.cameraText
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.haptics.toggle
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlin.math.roundToInt

/** One row of a section: a camera setting from the schema, or one of the app's own rows. */
internal sealed interface Item {
    data class Setting(val spec: SettingSpec) : Item
    data class Toggle(val icon: ImageVector, val title: String, val sub: String?, val checked: Boolean, val enabled: Boolean = true, val onChange: (Boolean) -> Unit) : Item
    data class Nav(val icon: ImageVector, val title: String, val sub: String?, val onClick: () -> Unit) : Item
    data class Badge(val icon: ImageVector, val title: String, val sub: String?, val badge: String, val onClick: () -> Unit) : Item
}

internal val SHAPES = listOf(BlobShapes.Cookie, BlobShapes.Clover, BlobShapes.Pent, BlobShapes.Burst, BlobShapes.Sunny)

/** The board's tone per section: events tertiary, heat amber, connections and the app's own rows neutral, the rest primary. */
internal fun toneFor(group: String): BlobTone = group.lowercase().let { g ->
    when {
        "event" in g -> BlobTone.Tertiary
        "heat" in g -> BlobTone.Heat
        "connect" in g || "wi-fi" in g || "web" in g || "phone" in g || "device" in g -> BlobTone.Secondary
        else -> BlobTone.Primary
    }
}

/** A decorative icon for a camera setting, from words in its English label (ids are opaque, API §10.1). */
private fun iconFor(spec: SettingSpec): ImageVector {
    val l = spec.label.lowercase()
    return when {
        spec.id == OnTheVideo.SPEED -> BoardIcons.Gauge
        spec.id == OnTheVideo.PLACE -> BoardIcons.Navigate
        "front" in l -> BoardIcons.Videocam
        "rear" in l -> BoardIcons.Photo
        "clip" in l || "loop" in l || "length" in l -> BoardIcons.Timer
        "before" in l || "after" in l -> BoardIcons.History
        "sensitiv" in l || "impact" in l || "g-sensor" in l -> BoardIcons.Bolt
        "sync" in l || "nas" in l -> BoardIcons.Nas
        "ssh" in l || "login" in l -> BoardIcons.Terminal
        "heat" in l || "hot" in l -> BoardIcons.Heat
        "minimal" in l -> BoardIcons.Eye
        "screen" in l || "display" in l -> BoardIcons.Monitor
        "sound" in l || "mic" in l || "audio" in l -> BoardIcons.Mic
        "speed" in l -> BoardIcons.Gauge
        "voice" in l || "volume" in l || "prompt" in l || "warn" in l -> DttIcons.Speaker
        "park" in l -> BoardIcons.Parking
        "wi-fi" in l || "wifi" in l -> BoardIcons.Wifi
        "gps" in l || "place" in l || "route" in l -> BoardIcons.Navigate
        "date" in l || "time" in l -> BoardIcons.Clock
        "timing" in l -> BoardIcons.Timer
        "picture" in l || "sharp" in l || "colour" in l -> BoardIcons.Photo
        else -> BoardIcons.Tiles
    }
}

@Composable
internal fun Section(title: String?, rows: List<Item>, tone: BlobTone, row: @Composable (Item, androidx.compose.ui.graphics.Shape, androidx.compose.ui.graphics.Shape) -> Unit) {
    if (rows.isEmpty()) return
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp)) {
        if (title != null) BoardSection(title, Modifier.padding(bottom = 12.dp))
        BoardGroup {
            rows.forEachIndexed { i, r -> row(r, groupShape(i, rows.size), SHAPES[i % SHAPES.size]) }
        }
    }
}

@Composable
internal fun PlainRow(row: Item, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, tone: BlobTone) {
    when (row) {
        is Item.Toggle -> BoardRow(
            row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) },
            toggled = row.checked, enabled = row.enabled,
            onToggle = row.onChange,
            trailing = { BoardSwitch(row.checked, null, enabled = row.enabled) },
        )
        is Item.Nav -> BoardRow(row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) }, onClick = row.onClick, trailing = { Chevron() })
        is Item.Badge -> {
            val s = MaterialTheme.colorScheme
            BoardRow(row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) }, onClick = row.onClick, trailing = { Badge(row.badge, s.secondaryContainer, s.onSecondaryContainer) })
        }
        is Item.Setting -> Unit
    }
}

/**
 * A camera setting drawn the board's way by its type: a switch; a connected segmented choice for an
 * enum of up to three short options (clip length); a stepped slider for a small whole-number range
 * (impact sensitivity); otherwise a row that opens the options.
 */
@Composable
internal fun SettingRow(
    spec: SettingSpec, value: String?, pending: Boolean, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, tone: BlobTone,
    onSet: (String) -> Unit, onChoose: () -> Unit,
) {
    val haptics = rememberHaptics()
    val icon: @Composable () -> Unit = { BlobIcon(iconFor(spec), blob, tone) }
    val label = cameraText(spec.label)
    val help = spec.help?.let(::cameraText)
    when (spec.type) {
        SettingType.BOOL -> {
            val on = value == "true"
            BoardRow(
                label, shape, subtitle = help, leading = icon, toggled = on, enabled = !pending,
                onToggle = { onSet(it.toString()) },
                trailing = { BoardSwitch(on, null, enabled = !pending) },
            )
        }
        SettingType.ENUM -> {
            val chosen = spec.options.firstOrNull { it.value == value }
            if (spec.options.size in 2..3 && spec.options.all { cameraText(it.label).length <= 8 }) {
                BoardRow(label, shape, subtitle = help, leading = icon, below = {
                    Segmented(spec.options, chosen, { cameraText(it.label) }, { o -> onSet(o.value) }, enabled = !pending)
                })
            } else {
                BoardRow(label, shape, subtitle = chosen?.let { cameraText(it.label) } ?: value, leading = icon, onClick = onChoose, trailing = { Chevron() })
            }
        }
        SettingType.INT -> {
            val v = value?.toIntOrNull()
            val min = spec.min
            val max = spec.max
            if (v != null && min != null && max != null && max > min && max - min <= 10) {
                var drag by remember(v) { mutableFloatStateOf(v.toFloat()) }
                val shown = drag.roundToInt()
                BoardRow(
                    label, shape, subtitle = listOfNotNull(tr("{0} of {1}", shown, max), help).joinToString(" · "), leading = icon,
                    below = {
                        Slider(
                            value = drag,
                            onValueChange = { n -> if (n.roundToInt() != drag.roundToInt()) haptics.perform(HapticEvent.Tick); drag = n },
                            onValueChangeFinished = {
                                val n = drag.roundToInt()
                                drag = v.toFloat()
                                if (n != v) onSet(n.toString())
                            },
                            valueRange = min.toFloat()..max.toFloat(),
                            steps = max - min - 1,
                            enabled = !pending,
                            modifier = Modifier.fillMaxWidth().semantics { contentDescription = label },
                        )
                    },
                )
            } else {
                BoardRow(label, shape, subtitle = help, leading = icon, trailing = {
                    Stepper(label, v, min, max, enabled = !pending, onSet = { onSet(it.toString()) })
                })
            }
        }
        // Strings (names, Wi-Fi credentials) and unknown types are shown, not edited.
        SettingType.STRING, SettingType.UNKNOWN -> BoardRow(label, shape, subtitle = value, leading = icon)
    }
}

/** − value + for whole-number settings with a wide range: tonal round buttons with the value between them. */
@Composable
internal fun Stepper(label: String, value: Int?, min: Int?, max: Int?, enabled: Boolean, onSet: (Int) -> Unit) {
    val lo = min ?: Int.MIN_VALUE
    val hi = max ?: Int.MAX_VALUE
    val haptics = rememberHaptics()
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.semantics(mergeDescendants = false) {
            stateDescription = value?.let { v -> if (min != null && max != null) tr("{0} of {1} to {2}", v, min, max) else "$v" } ?: tr("Unknown")
        },
    ) {
        FilledTonalIconButton(onClick = haptics.onClick(HapticEvent.Tick) { value?.let { onSet((it - 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value > lo) {
            Icon(DttIcons.Minus, contentDescription = tr("Lower {0}", label))
        }
        Txt(
            value?.toString() ?: "–", style = Dt.style(20f, 600), textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(min = 40.dp).padding(horizontal = 4.dp),
        )
        FilledTonalIconButton(onClick = haptics.onClick(HapticEvent.Tick) { value?.let { onSet((it + 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value < hi) {
            Icon(DttIcons.Plus, contentDescription = tr("Raise {0}", label))
        }
    }
}

@Composable
internal fun ToggleRow(
    icon: androidx.compose.ui.graphics.vector.ImageVector?,
    title: String,
    sub: String?,
    checked: Boolean,
    enabled: Boolean = true,
    onChange: (Boolean) -> Unit,
) {
    val haptics = rememberHaptics()
    val change: (Boolean) -> Unit = { haptics.toggle(it); onChange(it) }
    InfoRow(icon, title, sub, modifier = Modifier.toggleable(value = checked, enabled = enabled, role = Role.Switch, onValueChange = change)) {
        Switch(checked = checked, onCheckedChange = null, enabled = enabled)
    }
}

@Composable
internal fun NavRow(icon: androidx.compose.ui.graphics.vector.ImageVector?, title: String, sub: String?, onClick: () -> Unit) {
    InfoRow(icon, title, sub, modifier = Modifier.clickable(onClick = onClick)) { Icon(DttIcons.ChevronRight, contentDescription = null) }
}

/** The camera's speed-camera settings: ids `speedcam_*` (contract `dtt-speedcams`, group "Speed cameras"). */
internal object SpeedcamSettings {
    fun owns(id: String) = id.startsWith("speedcam_")

    /** An enum of whole numbers in rising order (`speedcam_volume`: "0", "10", … "100"): drawn as a stepped slider. */
    fun isLevel(spec: SettingSpec): Boolean {
        if (spec.type != SettingType.ENUM || spec.options.size < 4) return false
        val n = spec.options.map { it.value.toIntOrNull() ?: return false }
        return n.zipWithNext().all { (a, b) -> b > a }
    }
}

/** A stepped slider over an enum's options ([SpeedcamSettings.isLevel]); the label of the option shows as the value. */
@Composable
internal fun LevelRow(spec: SettingSpec, value: String?, pending: Boolean, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, onSet: (String) -> Unit) {
    val haptics = rememberHaptics()
    val at = spec.options.indexOfFirst { it.value == value }.coerceAtLeast(0)
    var drag by remember(at) { mutableFloatStateOf(at.toFloat()) }
    val label = cameraText(spec.label)
    val shown = cameraText(spec.options[drag.roundToInt().coerceIn(0, spec.options.lastIndex)].label)
    BoardRow(
        label, shape, subtitle = listOfNotNull(shown, spec.help?.let(::cameraText)).joinToString(" · "), leading = { BlobIcon(iconFor(spec), blob, BlobTone.Primary) },
        below = {
            Slider(
                value = drag,
                onValueChange = { n -> if (n.roundToInt() != drag.roundToInt()) haptics.perform(HapticEvent.Tick); drag = n },
                onValueChangeFinished = {
                    val n = drag.roundToInt().coerceIn(0, spec.options.lastIndex)
                    drag = at.toFloat()
                    if (n != at) onSet(spec.options[n].value)
                },
                valueRange = 0f..spec.options.lastIndex.toFloat(),
                steps = (spec.options.size - 2).coerceAtLeast(0),
                enabled = !pending,
                modifier = Modifier.fillMaxWidth().semantics { contentDescription = label; stateDescription = shown },
            )
        },
    )
}
