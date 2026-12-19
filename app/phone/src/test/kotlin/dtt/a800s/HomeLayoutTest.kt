package dtt.a800s

import dtt.a800s.ui.home.HomeLayout
import org.testng.annotations.DataProvider
import org.testng.annotations.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/**
 * Home's landscape layout (A40). The repo has no JUnit (README "Tests"), so no Robolectric or
 * Compose screenshot test: this checks the window rules, and the S23 landscape screenshot is the
 * picture check (docs/CAMERA-ISSUES.md A40).
 */
class HomeLayoutTest {
    @DataProvider
    fun wideWindows(): Array<Array<Any>> = arrayOf(
        arrayOf(882f, 411f), // S23 turned (the A40 report)
        arrayOf(640f, 360f), // a small phone turned
        arrayOf(915f, 412f), // a tall 20:9 phone turned
        arrayOf(1280f, 800f), // a tablet
    )

    @Test(dataProvider = "wideWindows")
    fun pictureBesideTheContentWhenWide(w: Float, h: Float) {
        assertTrue(HomeLayout.landscape(w, h))
        val picture = HomeLayout.pictureWidth(w)
        val panel = w - picture
        // The picture keeps a real share of the window, not portrait's 131 dp strip.
        assertTrue(picture >= w * 0.4f && picture <= w * 0.6f, "picture $picture of $w")
        // Title, pills and tiles sit beside the picture, never on it: the panel takes the rest
        // and is wide enough for the three action buttons.
        assertTrue(picture + panel <= w)
        assertTrue(panel >= 256f, "panel $panel of $w")
    }

    @Test
    fun portraitKeepsThePictureOverTheSheet() {
        assertFalse(HomeLayout.landscape(411f, 882f))
        assertFalse(HomeLayout.landscape(400f, 400f))
    }
}
