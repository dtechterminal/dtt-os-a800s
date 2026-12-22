package dtt.a800s.ui.common

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.haptics.toggle
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import dtt.a800s.ui.theme.LocalFixedColors

/*
 * Draft 3's recurring pieces (design/canvas/<Board>.dc.html), sized in the boards' CSS px (= dp/sp).
 * Colours are Material roles, so the wallpaper scheme (UI-1) and the light theme carry through:
 * #121318 surface, #1b1b21 surfaceContainerLow, #292a2f surfaceContainerHigh, #c7c5d0
 * onSurfaceVariant, #46464f outlineVariant, #91909a outline, #bac3ff primary, #43465a
 * secondaryContainer, #2a3da0 primaryContainer, #6e3357 tertiaryContainer.
 */

/** Board text styles used on several screens. */
object BoardText {
    val body = Dt.style(15f)
    val rowTitle = Dt.style(15f, 500)
    val rowSub = Dt.style(12.5f)
    val tileTitle = Dt.style(16f, 600)
    val section = Dt.style(14f, 600, tracking = 0.01f)
    val header = Dt.style(22f, 500, width = 112)
    val bigTitle = Dt.style(30f, 500, width = 112, lineHeight = 1.12f)
    val badge = Dt.style(11.5f, 700)
    val pill = Dt.style(13f, 600)
    val button = Dt.style(15f, 600)
    val figureLabel = Dt.style(12f)
}

/** A 40 dp icon on one of the board's blob shapes (`.sh-cookie`, `.sh-clover`, …). */
@Composable
fun BlobIcon(
    icon: ImageVector,
    shape: Shape,
    container: Color = MaterialTheme.colorScheme.primaryContainer,
    content: Color = MaterialTheme.colorScheme.onPrimaryContainer,
    size: Dp = 40.dp,
    iconSize: Dp = 20.dp,
) {
    Box(Modifier.size(size).clip(shape).background(container), contentAlignment = Alignment.Center) {
        Icon(icon, contentDescription = null, tint = content, modifier = Modifier.size(iconSize))
    }
}

/** Blob colour sets the boards use: indigo (recording, display), plum (events), grey (connections, device). */
enum class BlobTone { Primary, Tertiary, Secondary, Heat }

@Composable
fun BlobIcon(icon: ImageVector, shape: Shape, tone: BlobTone) {
    val s = MaterialTheme.colorScheme
    val f = LocalFixedColors.current
    when (tone) {
        BlobTone.Primary -> BlobIcon(icon, shape, s.primaryContainer, s.onPrimaryContainer)
        BlobTone.Tertiary -> BlobIcon(icon, shape, s.tertiaryContainer, s.onTertiaryContainer)
        BlobTone.Secondary -> BlobIcon(icon, shape, s.secondaryContainer, s.onSecondaryContainer)
        BlobTone.Heat -> BlobIcon(icon, shape, f.heatContainer, f.onHeatContainer)
    }
}

/** A small status badge ("Connected", "Normal", "Always on"): 11.5 sp bold on an 8 dp rounded tile. */
@Composable
fun Badge(text: String, container: Color, content: Color, modifier: Modifier = Modifier, style: androidx.compose.ui.text.TextStyle = BoardText.badge) {
    Txt(
        text, style = style, color = content, maxLines = 1,
        modifier = modifier.clip(RoundedCornerShape(8.dp)).background(container).padding(horizontal = 8.dp, vertical = 2.dp),
    )
}

@Composable
fun GoodBadge(text: String, modifier: Modifier = Modifier) {
    val f = LocalFixedColors.current
    Badge(text, f.goodContainer, f.onGoodContainer, modifier)
}

/** Section heading inside a screen: 14 sp, 600, primary, padding 6 4 0. */
@Composable
fun BoardSection(text: String, modifier: Modifier = Modifier) {
    Txt(
        text, style = BoardText.section, color = MaterialTheme.colorScheme.primary,
        modifier = modifier.padding(start = 4.dp, end = 4.dp, top = 6.dp).semantics { heading() },
    )
}

/** Corner shape for item [index] of [count] in a connected group (outer [outer], inner [inner]). */
fun groupShape(index: Int, count: Int, outer: Dp = 22.dp, inner: Dp = 6.dp, vertical: Boolean = true): Shape {
    val first = index == 0
    val last = index == count - 1
    return if (vertical) {
        RoundedCornerShape(
            topStart = if (first) outer else inner, topEnd = if (first) outer else inner,
            bottomStart = if (last) outer else inner, bottomEnd = if (last) outer else inner,
        )
    } else {
        RoundedCornerShape(
            topStart = if (first) outer else inner, bottomStart = if (first) outer else inner,
            topEnd = if (last) outer else inner, bottomEnd = if (last) outer else inner,
        )
    }
}

/** Rows that touch with 2 dp gaps (Settings, Health, Trips, Pair). */
@Composable
fun BoardGroup(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(2.dp), content = content)
}

/**
 * The board list row: surfaceContainerLow, padding 12 14, 14 dp gap, min height 64, blob icon,
 * 15 sp title, 12.5 sp subtitle, and a trailing chevron, switch or badge.
 */
@Composable
fun BoardRow(
    title: String,
    shape: Shape,
    modifier: Modifier = Modifier,
    subtitle: String? = null,
    leading: (@Composable () -> Unit)? = null,
    onClick: (() -> Unit)? = null,
    onClickLabel: String? = null,
    container: Color = MaterialTheme.colorScheme.surfaceContainerLow,
    titleStyle: androidx.compose.ui.text.TextStyle = BoardText.rowTitle,
    trailing: (@Composable RowScope.() -> Unit)? = null,
    below: (@Composable ColumnScope.() -> Unit)? = null,
    /** A switch row: the whole row toggles (role Switch); draw the switch with [trailing]. */
    toggled: Boolean? = null,
    onToggle: ((Boolean) -> Unit)? = null,
    enabled: Boolean = true,
) {
    val haptics = rememberHaptics()
    val click = when {
        toggled != null && onToggle != null -> Modifier.toggleable(toggled, enabled = enabled, role = Role.Switch) { haptics.toggle(it); onToggle(it) }
        onClick != null -> Modifier.clickable(enabled = enabled, onClickLabel = onClickLabel, role = Role.Button, onClick = haptics.onClick(action = onClick))
        else -> Modifier
    }
    Column(
        modifier.fillMaxWidth().clip(shape).background(container).then(click)
            .heightIn(min = 64.dp).padding(horizontal = 14.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
            leading?.invoke()
            Column(Modifier.weight(1f)) {
                Txt(title, style = titleStyle, color = MaterialTheme.colorScheme.onSurface)
                if (subtitle != null) Txt(subtitle, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            trailing?.invoke(this)
        }
        below?.invoke(this)
    }
}

@Composable
fun Chevron() {
    Icon(DttIcons.ChevronRight, contentDescription = null, tint = MaterialTheme.colorScheme.outline, modifier = Modifier.size(20.dp))
}

/** The board switch: 52 × 32, a tick in the thumb when on. */
@Composable
fun BoardSwitch(checked: Boolean, onCheckedChange: ((Boolean) -> Unit)?, enabled: Boolean = true) {
    Switch(
        checked = checked, onCheckedChange = onCheckedChange, enabled = enabled,
        thumbContent = if (checked) {
            { Icon(DttIcons.Check, contentDescription = null, modifier = Modifier.size(16.dp)) }
        } else null,
        colors = SwitchDefaults.colors(
            checkedIconColor = MaterialTheme.colorScheme.primary,
            uncheckedTrackColor = MaterialTheme.colorScheme.surfaceContainerHighest,
        ),
    )
}

/**
 * A connected segmented choice (Settings' clip length, Trips' Week/Month/Year): 2 dp gaps; the
 * chosen one is primary and fully round, the others secondaryContainer with [inner] inner corners.
 */
@Composable
fun <T> Segmented(
    options: List<T>,
    selected: T?,
    label: (T) -> String,
    onSelect: (T) -> Unit,
    modifier: Modifier = Modifier,
    height: Dp = 44.dp,
    outer: Dp = 22.dp,
    inner: Dp = 6.dp,
    style: androidx.compose.ui.text.TextStyle = Dt.style(13.5f, 600),
    enabled: Boolean = true,
) {
    val haptics = rememberHaptics()
    Row(modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
        options.forEachIndexed { i, o ->
            val on = o == selected
            val s = MaterialTheme.colorScheme
            val first = i == 0
            val last = i == options.lastIndex
            val spec = spring<Dp>(dampingRatio = 0.6f, stiffness = 500f)
            val ts by animateDpAsState(if (on || first) outer else inner, spec, label = "ts")
            val te by animateDpAsState(if (on || last) outer else inner, spec, label = "te")
            val bg by animateColorAsState(if (on) s.primary else s.secondaryContainer, label = "bg")
            val fg by animateColorAsState(if (on) s.onPrimary else s.onSecondaryContainer, label = "fg")
            Box(
                Modifier.weight(1f).height(height)
                    .clip(RoundedCornerShape(topStart = ts, bottomStart = ts, topEnd = te, bottomEnd = te))
                    .background(bg)
                    .selectable(selected = on, enabled = enabled, role = Role.RadioButton) { if (!on) haptics.perform(HapticEvent.Tick); onSelect(o) },
                contentAlignment = Alignment.Center,
            ) { Txt(label(o), style = style, color = fg, maxLines = 1) }
        }
    }
}

/** One button of a connected button row; its corners close to 16 dp while pressed (board `.bg>*:active`). */
@Composable
fun RowScope.GroupButton(
    text: String,
    icon: ImageVector?,
    onClick: () -> Unit,
    index: Int,
    count: Int,
    modifier: Modifier = Modifier,
    weight: Float = 1f,
    primary: Boolean = false,
    enabled: Boolean = true,
    height: Dp = 56.dp,
    outer: Dp = 28.dp,
    inner: Dp = 8.dp,
    style: androidx.compose.ui.text.TextStyle = BoardText.button,
    iconSize: Dp = 22.dp,
    checked: Boolean? = null,
    contentDescription: String? = null,
    /** What a touch feels like; a [checked] button feels like a switch. */
    haptic: HapticEvent = HapticEvent.Press,
) {
    val haptics = rememberHaptics()
    val interaction = remember { MutableInteractionSource() }
    val pressed by interaction.collectIsPressedAsState()
    val spec = spring<Dp>(dampingRatio = 0.5f, stiffness = 600f)
    val first = index == 0
    val last = index == count - 1
    val ts by animateDpAsState(if (pressed) 16.dp else if (first) outer else inner, spec, label = "ts")
    val te by animateDpAsState(if (pressed) 16.dp else if (last) outer else inner, spec, label = "te")
    val s = MaterialTheme.colorScheme
    val bg = if (primary) s.primary else s.secondaryContainer
    val fg = if (primary) s.onPrimary else s.onSecondaryContainer
    val clickMod = if (checked != null) {
        Modifier.toggleable(checked, interaction, null, enabled, Role.Switch) { haptics.toggle(it); onClick() }
    } else {
        Modifier.clickable(interaction, null, enabled, role = Role.Button, onClick = haptics.onClick(haptic, onClick))
    }
    Row(
        modifier.weight(weight).height(height)
            .clip(RoundedCornerShape(topStart = ts, bottomStart = ts, topEnd = te, bottomEnd = te))
            .background(if (enabled) bg else bg.copy(alpha = 0.5f))
            .then(clickMod)
            .then(if (contentDescription != null) Modifier.semantics { this.contentDescription = contentDescription } else Modifier)
            .padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
    ) {
        val c = if (enabled) fg else fg.copy(alpha = 0.6f)
        if (icon != null) Icon(icon, contentDescription = null, tint = c, modifier = Modifier.size(iconSize))
        Txt(text, style = style, color = c, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/** A round 48 dp icon button over a picture (rgba(13,14,19,.62), white glyph). */
@Composable
fun PictureIconButton(icon: ImageVector, contentDescription: String, onClick: () -> Unit, modifier: Modifier = Modifier, iconSize: Dp = 22.dp) {
    val f = LocalFixedColors.current
    Box(
        modifier.size(48.dp).clip(CircleShape).background(f.pictureButton)
            .clickable(onClickLabel = null, role = Role.Button, onClick = rememberHaptics().onClick(action = onClick))
            .semantics { this.contentDescription = contentDescription },
        contentAlignment = Alignment.Center,
    ) { Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(iconSize)) }
}

/** The big primary button at the foot of the pairing screens: 56 dp, fully round, 16 sp 600. */
@Composable
fun BigButton(text: String, onClick: () -> Unit, modifier: Modifier = Modifier, icon: ImageVector? = null, enabled: Boolean = true, tonal: Boolean = false) {
    val s = MaterialTheme.colorScheme
    val bg = if (tonal) s.secondaryContainer else s.primary
    val fg = if (tonal) s.onSecondaryContainer else s.onPrimary
    Row(
        modifier.fillMaxWidth().height(56.dp).clip(RoundedCornerShape(28.dp))
            .background(if (enabled) bg else s.onSurface.copy(alpha = 0.12f))
            .clickable(enabled = enabled, role = Role.Button, onClick = rememberHaptics().onClick(action = onClick)),
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val c = if (enabled) fg else s.onSurface.copy(alpha = 0.38f)
        if (icon != null) Icon(icon, contentDescription = null, tint = c, modifier = Modifier.size(20.dp))
        Txt(text, style = Dt.style(16f, 600), color = c)
    }
}

val BoardPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 20.dp)
