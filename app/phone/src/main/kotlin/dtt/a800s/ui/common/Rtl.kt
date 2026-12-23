package dtt.a800s.ui.common

import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.unit.LayoutDirection

/**
 * Drawing by hand counts x from the left, layouts from the start: [x] from the start edge, for
 * things that belong to the layout (a hairline before a column) in a right-to-left language.
 */
fun DrawScope.fromStart(x: Float): Float = if (layoutDirection == LayoutDirection.Rtl) size.width - x else x
