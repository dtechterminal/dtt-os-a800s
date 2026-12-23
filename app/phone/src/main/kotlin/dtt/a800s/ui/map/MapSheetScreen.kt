package dtt.a800s.ui.map

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.PictureIconButton
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt

/**
 * The Trips board's layout: a map across the top (about 54 % of the screen) under a shade with the
 * round back button and the white title, and a rounded sheet below that overlaps the map's bottom
 * edge and scrolls.
 */
@Composable
fun MapSheetScreen(
    title: String,
    onBack: () -> Unit,
    /** Draws the map into `modifier`; `fit` keeps the track clear of the title and sheet, `attribution` places the credit above the sheet. */
    map: @Composable (modifier: Modifier, fit: PaddingValues, attribution: PaddingValues) -> Unit,
    mapFraction: Float = 0.54f,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            val mapHeight = maxHeight * mapFraction
            val overlap = 28.dp
            val top = WindowInsets.statusBars.asPaddingValues().calculateTopPadding()
            map(
                Modifier.fillMaxWidth().height(mapHeight),
                // Keep the track clear of the title row and of the sheet's rounded edge.
                PaddingValues(start = 40.dp, end = 40.dp, top = top + 72.dp, bottom = overlap + 32.dp),
                PaddingValues(end = 8.dp, bottom = overlap + 6.dp),
            )
            // The board's shade behind the title, then the round back button and the white title.
            Box(
                Modifier.fillMaxWidth().height(top + 102.dp)
                    .background(Brush.verticalGradient(listOf(LocalFixedColors.current.pictureShade, Color.Transparent))),
            )
            Row(
                Modifier.fillMaxWidth().padding(start = 8.dp, end = 8.dp, top = top + 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                PictureIconButton(BoardIcons.Back, tr("Back"), onBack)
                Txt(
                    title, style = BoardText.header, color = Color.White, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f).semantics { heading() },
                )
            }
            Surface(
                color = MaterialTheme.colorScheme.surface,
                shape = RoundedCornerShape(topStart = overlap, topEnd = overlap),
                modifier = Modifier.fillMaxWidth().padding(top = mapHeight - overlap).fillMaxSize(),
            ) {
                Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(top = 20.dp)) {
                    content()
                    Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
                }
            }
        }
    }
}
