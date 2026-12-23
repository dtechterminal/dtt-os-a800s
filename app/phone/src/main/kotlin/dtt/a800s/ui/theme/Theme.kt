package dtt.a800s.ui.theme

import android.os.Build
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MotionScheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import dtt.a800s.i18n.I18n

/**
 * UI-1: follow the wallpaper (dynamic colour, Android 12+), with the indigo #4355B9 scheme as the
 * fallback. Recording red and heat amber are fixed and never follow the wallpaper. UI-9: dark first.
 * Material 3 Expressive: MaterialExpressiveTheme + the expressive motion scheme (stable in 1.5.0).
 */
internal val IndigoDark = darkColorScheme(
    primary = Color(0xFFBAC3FF), onPrimary = Color(0xFF08218A),
    primaryContainer = Color(0xFF2A3DA0), onPrimaryContainer = Color(0xFFDEE0FF),
    inversePrimary = Color(0xFF4355B9),
    secondary = Color(0xFFC3C5DD), onSecondary = Color(0xFF2C2F42),
    secondaryContainer = Color(0xFF43465A), onSecondaryContainer = Color(0xFFE0E1F9),
    tertiary = Color(0xFFE5BAD8), onTertiary = Color(0xFF44263E),
    tertiaryContainer = Color(0xFF6E3357), onTertiaryContainer = Color(0xFFFFD8EE),
    background = Color(0xFF121318), onBackground = Color(0xFFE4E1E9),
    surface = Color(0xFF121318), onSurface = Color(0xFFE4E1E9),
    surfaceVariant = Color(0xFF46464F), onSurfaceVariant = Color(0xFFC7C5D0),
    surfaceTint = Color(0xFFBAC3FF),
    inverseSurface = Color(0xFFE4E1E9), inverseOnSurface = Color(0xFF303036),
    error = Color(0xFFFFB4AB), onError = Color(0xFF690005),
    errorContainer = Color(0xFF93000A), onErrorContainer = Color(0xFFFFDAD6),
    outline = Color(0xFF91909A), outlineVariant = Color(0xFF46464F),
    scrim = Color(0xFF000000),
    surfaceBright = Color(0xFF38393F), surfaceDim = Color(0xFF121318),
    surfaceContainerLowest = Color(0xFF0D0E13), surfaceContainerLow = Color(0xFF1B1B21),
    surfaceContainer = Color(0xFF1F1F25), surfaceContainerHigh = Color(0xFF292A2F),
    surfaceContainerHighest = Color(0xFF34343A),
)

/** The HomeLight board's roles (Draft 3 light theme). */
internal val IndigoLight = lightColorScheme(
    primary = Color(0xFF4355B9), onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFDEE0FF), onPrimaryContainer = Color(0xFF00105C),
    inversePrimary = Color(0xFFBAC3FF),
    secondary = Color(0xFF5B5D72), onSecondary = Color(0xFFFFFFFF),
    secondaryContainer = Color(0xFFE0E1F9), onSecondaryContainer = Color(0xFF181A2C),
    tertiary = Color(0xFF77536D), onTertiary = Color(0xFFFFFFFF),
    tertiaryContainer = Color(0xFFFFD8EE), onTertiaryContainer = Color(0xFF3A0A2A),
    background = Color(0xFFFBF8FF), onBackground = Color(0xFF1B1B21),
    surface = Color(0xFFFBF8FF), onSurface = Color(0xFF1B1B21),
    surfaceVariant = Color(0xFFE3E1EC), onSurfaceVariant = Color(0xFF46464F),
    surfaceTint = Color(0xFF4355B9),
    inverseSurface = Color(0xFF303036), inverseOnSurface = Color(0xFFF2EFF7),
    error = Color(0xFFBA1A1A), onError = Color(0xFFFFFFFF),
    errorContainer = Color(0xFFFFDAD6), onErrorContainer = Color(0xFF93000A),
    outline = Color(0xFF767680), outlineVariant = Color(0xFFC7C5D0),
    scrim = Color(0xFF000000),
    surfaceBright = Color(0xFFFBF8FF), surfaceDim = Color(0xFFDBD9E0),
    surfaceContainerLowest = Color(0xFFFFFFFF), surfaceContainerLow = Color(0xFFF5F2FA),
    surfaceContainer = Color(0xFFEFEDF4), surfaceContainerHigh = Color(0xFFEAE7EF),
    surfaceContainerHighest = Color(0xFFE4E1E9),
)

/** Colours that never follow the wallpaper (UI-1), with the board's dark and light values. */
@Immutable
data class FixedColors(
    val recording: Color = Color(0xFFE5484D),
    val onRecording: Color = Color(0xFFFFFFFF),
    val heatContainer: Color = Color(0xFFFFDCBD),
    val onHeatContainer: Color = Color(0xFF4A2800),
    /** The "Normal" / "Healthy" / "Connected" badges. */
    val goodContainer: Color = Color(0xFF173F2B),
    val onGoodContainer: Color = Color(0xFFB4F1CF),
    /** Solid pills drawn over camera pictures (the boards' #121318 in both themes). */
    val scrim: Color = Color(0xFF121318),
    val onScrim: Color = Color(0xFFFFFFFF),
    /** Round buttons over pictures: rgba(13,14,19,.62). */
    val pictureButton: Color = Color(0x9E0D0E13),
    /** The gradient behind text at the top of a picture, rgba(8,9,14,.76) to clear. */
    val pictureShade: Color = Color(0xC208090E),
    /** The picture dimmed under a raised sheet, rgba(8,9,14,.5). */
    val pictureDim: Color = Color(0x8008090E),
    /** The bolt on event thumbnails. */
    val eventIcon: Color = Color(0xFFFF8A8D),
) {
    companion object {
        val Dark = FixedColors()
        val Light = FixedColors(goodContainer = Color(0xFFC9F2DC), onGoodContainer = Color(0xFF0A3D25))
    }
}

val LocalFixedColors = staticCompositionLocalOf { FixedColors.Dark }

private val DttTypography by lazy { Dt.typography() }

/**
 * UI-1 with a guard for neutral wallpapers. A black, white or grey wallpaper gives a dynamic scheme
 * whose accent roles are greys too, so primary buttons, selected chips and the route on the maps look
 * like the surfaces around them. Then the accent roles (primary, secondary container, tertiary)
 * take the indigo fallback's tones while every neutral role (surfaces, text, outlines) still comes
 * from the wallpaper. A colourful wallpaper's scheme is used as it is.
 */
object Accents {
    /** Below this chroma (max − min of the RGB channels, 0–1) a colour reads as grey. */
    const val FLAT_CHROMA = 0.12f

    fun chroma(c: Color): Float = maxOf(c.red, c.green, c.blue) - minOf(c.red, c.green, c.blue)

    /** The wallpaper gave no usable accent: primary and its container are both near-grey. */
    fun flat(s: ColorScheme): Boolean = chroma(s.primary) < FLAT_CHROMA && chroma(s.primaryContainer) < FLAT_CHROMA

    fun ensure(dynamic: ColorScheme, fallback: ColorScheme): ColorScheme =
        if (!flat(dynamic)) dynamic else dynamic.copy(
            primary = fallback.primary, onPrimary = fallback.onPrimary,
            primaryContainer = fallback.primaryContainer, onPrimaryContainer = fallback.onPrimaryContainer,
            inversePrimary = fallback.inversePrimary, surfaceTint = fallback.surfaceTint,
            secondaryContainer = fallback.secondaryContainer, onSecondaryContainer = fallback.onSecondaryContainer,
            tertiary = fallback.tertiary, onTertiary = fallback.onTertiary,
            tertiaryContainer = fallback.tertiaryContainer, onTertiaryContainer = fallback.onTertiaryContainer,
        )
}

@Composable
fun DttTheme(dark: Boolean, dynamic: Boolean = true, content: @Composable () -> Unit) {
    val context = LocalContext.current
    val scheme: ColorScheme = when {
        dynamic && Build.VERSION.SDK_INT >= 31 ->
            if (dark) Accents.ensure(dynamicDarkColorScheme(context), IndigoDark) else Accents.ensure(dynamicLightColorScheme(context), IndigoLight)
        dark -> IndigoDark
        else -> IndigoLight
    }
    val typography = if (I18n.rightToLeft) remember { DttTypography.rightToLeft() } else DttTypography
    CompositionLocalProvider(LocalFixedColors provides if (dark) FixedColors.Dark else FixedColors.Light) {
        MaterialExpressiveTheme(colorScheme = scheme, motionScheme = MotionScheme.expressive(), typography = typography, content = content)
    }
}
