package dtt.a800s.ui.common

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.TextButton
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Txt
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dtt.a800s.i18n.tr
import dtt.a800s.ui.theme.LocalFixedColors
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.WeakHashMap

/** The pictures decoded from bytes that something still holds. Main thread only. */
private val decodedJpegs = WeakHashMap<ByteArray, ImageBitmap>()

/**
 * Decodes JPEG bytes off the main thread; keeps showing the previous frame while the next decodes.
 * Bytes shown before show at once: a screen the user comes back to has its picture from its first frame.
 */
@Composable
fun JpegImage(
    bytes: ByteArray?,
    contentDescription: String?,
    modifier: Modifier = Modifier,
    contentScale: ContentScale = ContentScale.Crop,
    alignment: Alignment = Alignment.Center,
) {
    val bitmap by produceState(initialValue = bytes?.let(decodedJpegs::get), bytes) {
        if (bytes != null) {
            val decoded = decodedJpegs[bytes] ?: withContext(Dispatchers.Default) {
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
            }
            if (decoded != null) {
                decodedJpegs[bytes] = decoded
                value = decoded
            }
        }
    }
    val b = bitmap
    if (b != null) {
        Image(b, contentDescription, modifier, alignment = alignment, contentScale = contentScale)
    } else {
        Box(modifier.background(Color.Black))
    }
}

/** A screen below Home: back button, title, optional actions, scrolling content. */
@Composable
fun SubScreen(
    title: String,
    onBack: () -> Unit,
    actions: @Composable RowScope.() -> Unit = {},
    scroll: Boolean = true,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            // Board header: 48 dp round back button, 22 sp title (wdth 112), padding 0 8, gap 4.
            Row(
                Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                IconButton(onClick = rememberHaptics().onClick(action = onBack), modifier = Modifier.size(48.dp)) { Icon(DttIcons.Back, contentDescription = tr("Back"), modifier = Modifier.size(22.dp)) }
                Txt(
                    title,
                    style = BoardText.header,
                    maxLines = 1,
                    overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f).semantics { heading() },
                )
                androidx.compose.runtime.CompositionLocalProvider(androidx.compose.material3.LocalContentColor provides MaterialTheme.colorScheme.onSurfaceVariant) {
                    actions()
                }
            }
            val body = Modifier.fillMaxWidth().weight(1f)
            Column(if (scroll) body.verticalScroll(rememberScrollState()) else body) {
                content()
                Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
            }
        }
    }
}

/**
 * [SubScreen] for long screens: a lazy list, so only the rows on screen are composed. That matters
 * most during predictive back, when the screen underneath is composed in the gesture's first
 * frame; its scroll position is saved, so only the rows the owner left in view are built.
 */
@Composable
fun LazySubScreen(
    title: String,
    onBack: () -> Unit,
    actions: @Composable RowScope.() -> Unit = {},
    content: LazyListScope.() -> Unit,
) {
    SubScreen(title, onBack, actions, scroll = false) {
        LazyColumn(Modifier.fillMaxWidth().weight(1f)) {
            content()
            item(key = "bottom-inset") { Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars)) }
        }
    }
}

@Composable
fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Txt(
        text,
        style = BoardText.section,
        color = MaterialTheme.colorScheme.primary,
        modifier = modifier.padding(start = 20.dp, end = 20.dp, top = 18.dp, bottom = 8.dp).semantics { heading() },
    )
}

/** A label/value row in a tonal card group. */
@Composable
fun InfoRow(icon: ImageVector?, title: String, value: String?, modifier: Modifier = Modifier, trailing: @Composable (() -> Unit)? = null) {
    Row(
        modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 16.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        if (icon != null) Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Column(Modifier.weight(1f)) {
            Txt(title, style = BoardText.rowTitle)
            if (value != null) Txt(value, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        trailing?.invoke()
    }
}

/** Grouped rows on a rounded tonal surface (expressive connected list look). */
@Composable
fun CardGroup(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = RoundedCornerShape(22.dp),
        modifier = modifier.fillMaxWidth().padding(horizontal = 16.dp),
    ) { Column(Modifier.padding(vertical = 4.dp), content = content) }
}

/** A [TextButton] that can be felt: the answers of a dialog, and OK beside a message. */
@Composable
fun PressTextButton(onClick: () -> Unit, modifier: Modifier = Modifier, enabled: Boolean = true, content: @Composable RowScope.() -> Unit) {
    TextButton(onClick = rememberHaptics().onClick(action = onClick), modifier = modifier, enabled = enabled, content = content)
}

/** A solid pill drawn over camera pictures (board: 30 dp high, 10 dp corners, 13 sp 600, #121318). */
@Composable
fun PicturePill(text: String, modifier: Modifier = Modifier, dot: Color? = null, icon: ImageVector? = null) {
    val fixed = LocalFixedColors.current
    Row(
        modifier.heightIn(min = 30.dp).clip(RoundedCornerShape(10.dp)).background(fixed.scrim).padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (dot != null) Box(Modifier.size(9.dp).clip(CircleShape).background(dot))
        if (icon != null) Icon(icon, contentDescription = null, tint = fixed.onScrim, modifier = Modifier.size(14.dp))
        Txt(text, color = fixed.onScrim, style = BoardText.pill, maxLines = 1)
    }
}

@Composable
fun BigNumber(value: String, label: String, modifier: Modifier = Modifier, color: Color = MaterialTheme.colorScheme.onSurface) {
    Column(modifier) {
        Txt(value, style = dtt.a800s.ui.theme.Dt.style(26f, 750, width = 122, lineHeight = 1f), color = color)
        Txt(label, style = BoardText.figureLabel, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

val ScreenPadding = PaddingValues(horizontal = 20.dp)

fun Modifier.minTouch(size: Dp = 48.dp) = this.heightIn(min = size)
