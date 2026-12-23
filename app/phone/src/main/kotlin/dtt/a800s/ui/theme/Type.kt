package dtt.a800s.ui.theme

import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.Text
import androidx.compose.material3.Typography
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.FirstBaseline
import androidx.compose.ui.layout.LastBaseline
import androidx.compose.ui.layout.AlignmentLine
import androidx.compose.ui.layout.layout
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.text.ExperimentalTextApi
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontSynthesis
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import dtt.a800s.R
import dtt.a800s.i18n.I18n
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.roundToInt

/**
 * The Draft 3 type: Google Sans Flex (SIL OFL 1.1, from Google Fonts; licence in
 * assets/licenses/OFL-GoogleSansFlex.txt), one variable font with weight, width and optical size.
 * The boards set sizes in CSS px (= dp/sp here), weights such as 750 and widths such as `'wdth' 122`
 * for the big figures. A browser sets the optical size from the font size by itself; Android does
 * not, so [Dt.style] passes it as the `opsz` axis.
 */
@OptIn(ExperimentalTextApi::class)
object Dt {
    private val families = ConcurrentHashMap<Long, FontFamily>()

    /** One family per (weight, width, optical size), so each text style gets its own instance. */
    fun family(weight: Int, width: Int = 100, opsz: Int = 18): FontFamily {
        val w = weight.coerceIn(1, 1000)
        val wd = width.coerceIn(25, 151)
        val o = opsz.coerceIn(6, 144)
        return families.getOrPut(w * 1_000_000L + wd * 1_000L + o) {
            FontFamily(
                Font(
                    R.font.google_sans_flex,
                    weight = FontWeight(w),
                    variationSettings = FontVariation.Settings(
                        FontVariation.weight(w),
                        FontVariation.width(wd.toFloat()),
                        FontVariation.Setting("opsz", o.toFloat()),
                    ),
                ),
            )
        }
    }

    /**
     * A board text style: [size] in sp, [weight] 1–1000, [width] the `wdth` axis, [lineHeight] as
     * a multiple of the size (CSS `line-height`, 1.35 on every board's body), [tracking] in em.
     * Leading is split above and below the text as CSS does.
     */
    fun style(size: Float, weight: Int = 400, width: Int = 100, lineHeight: Float = 1.35f, tracking: Float = 0f, tabular: Boolean = false): TextStyle =
        TextStyle(
            fontFamily = family(weight, width, size.roundToInt()),
            fontWeight = FontWeight(weight.coerceIn(1, 1000)),
            fontSize = size.sp,
            lineHeight = (size * lineHeight).sp,
            letterSpacing = tracking.em,
            fontSynthesis = FontSynthesis.None,
            fontFeatureSettings = if (tabular) "tnum" else null,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
            lineHeightStyle = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.None),
        )

    /** Material's type scale in Google Sans Flex, for the Material components that set their own text. */
    fun typography(): Typography {
        val base = Typography()
        fun TextStyle.flex(): TextStyle {
            val w = fontWeight?.weight ?: 400
            return copy(fontFamily = family(w, 100, fontSize.value.roundToInt()), fontSynthesis = FontSynthesis.None)
        }
        return Typography(
            displayLarge = base.displayLarge.flex(), displayMedium = base.displayMedium.flex(), displaySmall = base.displaySmall.flex(),
            headlineLarge = base.headlineLarge.flex(), headlineMedium = base.headlineMedium.flex(), headlineSmall = base.headlineSmall.flex(),
            titleLarge = base.titleLarge.flex(), titleMedium = base.titleMedium.flex(), titleSmall = base.titleSmall.flex(),
            bodyLarge = base.bodyLarge.flex(), bodyMedium = base.bodyMedium.flex(), bodySmall = base.bodySmall.flex(),
            labelLarge = base.labelLarge.flex(), labelMedium = base.labelMedium.flex(), labelSmall = base.labelSmall.flex(),
        )
    }
}

/** Google Sans Flex's ascent and descent (hhea 1932 / −572 per 2000 units). */
private const val ASCENT = 0.966f
private const val DESCENT = 0.286f

/**
 * Sizes a text to the CSS line box of [style] (lines × line-height) with its first baseline where
 * CSS puts it (half the leading above the ascent). Android's text layout keeps lines at least the
 * font's own height (1.25 em for this font) and adds a little more, so `line-height: 1` figures and
 * 1.1 titles came out 6–12 dp taller than on the boards.
 */
fun Modifier.cssLineBox(style: TextStyle): Modifier = layout { measurable, constraints ->
    val p = measurable.measure(constraints.copy(minHeight = 0, maxHeight = Constraints.Infinity))
    val first = p[FirstBaseline]
    val last = p[LastBaseline]
    if (first == AlignmentLine.Unspecified || !style.lineHeight.isSp || !style.fontSize.isSp) {
        return@layout layout(p.width, p.height.coerceIn(constraints.minHeight, constraints.maxHeight)) { p.place(0, 0) }
    }
    val size = style.fontSize.toPx()
    val lh = style.lineHeight.toPx()
    val cssFirst = (lh - (ASCENT + DESCENT) * size) / 2 + ASCENT * size
    val gap = if (last == AlignmentLine.Unspecified) 0 else last - first
    val lines = 1 + if (gap > 0) (gap / lh).roundToInt() else 0
    val h = (lines * lh).roundToInt().coerceIn(constraints.minHeight, constraints.maxHeight)
    layout(p.width, h) { p.place(0, (cssFirst - first).roundToInt()) }
}

/** [Text] in a board style, laid out in CSS line boxes ([cssLineBox]). */
@Composable
fun Txt(
    text: String,
    style: TextStyle,
    modifier: Modifier = Modifier,
    color: Color = Color.Unspecified,
    maxLines: Int = Int.MAX_VALUE,
    overflow: TextOverflow = TextOverflow.Clip,
    textAlign: TextAlign? = null,
) {
    val rtl = I18n.rightToLeft
    Text(
        text, modifier.cssLineBox(style), color = if (color == Color.Unspecified) LocalContentColor.current else color,
        style = if (rtl) style.rightToLeft(text) else style, maxLines = maxLines, overflow = overflow,
        // "Start" follows the text's own direction; in a right-to-left layout names and numbers stay with the rest.
        textAlign = if (rtl && (textAlign == null || textAlign == TextAlign.Start)) TextAlign.Right else textAlign,
    )
}

private fun hasRightToLeft(text: String) = text.any {
    when (Character.getDirectionality(it)) {
        Character.DIRECTIONALITY_RIGHT_TO_LEFT, Character.DIRECTIONALITY_RIGHT_TO_LEFT_ARABIC -> true
        else -> false
    }
}

/**
 * [text] in a right-to-left language. A sentence runs right to left also when it begins with a
 * Latin name; a text of only names, numbers or times ("12:30 – 12:45", "482 913") keeps its order.
 * No tracking on joined letters: it would pull them apart.
 */
private fun TextStyle.rightToLeft(text: String): TextStyle =
    if (hasRightToLeft(text)) copy(textDirection = TextDirection.Rtl, letterSpacing = 0.em) else copy(textDirection = TextDirection.Ltr)

/** The type scale for a right-to-left language, for the Material components that set their own text. */
internal fun Typography.rightToLeft(): Typography {
    fun TextStyle.rtl() = copy(textDirection = TextDirection.Rtl, letterSpacing = 0.em)
    return copy(
        displayLarge = displayLarge.rtl(), displayMedium = displayMedium.rtl(), displaySmall = displaySmall.rtl(),
        headlineLarge = headlineLarge.rtl(), headlineMedium = headlineMedium.rtl(), headlineSmall = headlineSmall.rtl(),
        titleLarge = titleLarge.rtl(), titleMedium = titleMedium.rtl(), titleSmall = titleSmall.rtl(),
        bodyLarge = bodyLarge.rtl(), bodyMedium = bodyMedium.rtl(), bodySmall = bodySmall.rtl(),
        labelLarge = labelLarge.rtl(), labelMedium = labelMedium.rtl(), labelSmall = labelSmall.rtl(),
    )
}

