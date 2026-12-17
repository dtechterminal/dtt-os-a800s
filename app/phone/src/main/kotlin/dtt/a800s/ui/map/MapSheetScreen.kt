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
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dtt.a800s.ui.common.DttIcons

/**
 * The Trips board's layout: a map across the top (about 54 % of the screen) with the back button
 * and title over it, and a rounded sheet below that overlaps the map's bottom edge and scrolls.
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
            Row(Modifier.statusBarsPadding().padding(horizontal = 8.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                // Solid pills over the map (PLAN §7: no see-through text backgrounds).
                val pill = MaterialTheme.colorScheme.surfaceContainerHigh
                IconButton(onClick = onBack, modifier = Modifier.clip(CircleShape).background(pill)) {
                    Icon(DttIcons.Back, contentDescription = "Back", tint = MaterialTheme.colorScheme.onSurface)
                }
                Text(
                    title,
                    style = MaterialTheme.typography.titleLarge,
                    color = MaterialTheme.colorScheme.onSurface,
                    modifier = Modifier.padding(start = 8.dp).clip(RoundedCornerShape(20.dp)).background(pill)
                        .padding(horizontal = 14.dp, vertical = 6.dp).semantics { heading() },
                )
            }
            Surface(
                color = MaterialTheme.colorScheme.surface,
                shape = RoundedCornerShape(topStart = overlap, topEnd = overlap),
                modifier = Modifier.fillMaxWidth().padding(top = mapHeight - overlap).fillMaxSize(),
            ) {
                Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(top = 12.dp)) {
                    content()
                    Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
                }
            }
        }
    }
}
