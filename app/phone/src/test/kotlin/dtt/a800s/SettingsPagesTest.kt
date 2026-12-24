package dtt.a800s

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.fake.FakeSettingIds
import dtt.a800s.connection.Want
import dtt.a800s.ui.settings.SettingsPage
import dtt.a800s.ui.settings.SettingsPages
import dtt.a800s.ui.settings.SettingsUi
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

/** Settings' pages: every setting of the camera is on exactly one, and the pages share what was read. */
@OptIn(ExperimentalCoroutinesApi::class)
class SettingsPagesTest {
    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun ui(vararg specs: Pair<String, String>, features: Set<Feature> = emptySet()) = SettingsUi(
        doc = SettingsDoc(schema = specs.map { (group, id) -> SettingSpec(id, group, id, null, SettingType.BOOL, apply = ApplyMode.LIVE) }, values = emptyMap()),
        features = features,
    )

    private fun on(page: SettingsPage, ui: SettingsUi) = SettingsPages.on(page, ui.groups).map { g -> g.title to g.specs.map { it.id } }

    /** recorderd's and camweb's groups, as the owner's camera sends them. */
    private val camera = ui(
        "Recording" to "clip_length_s", "Events" to "event_pre_s", "Privacy" to "gps_log_days", "Sound" to "speaker_volume",
        "Video" to "front_mode", "Video" to "front_bitrate_mbps", "Video" to "rear_mirror", "Picture" to "picture_preset", "Picture" to "sharpness",
        "Burn-in" to "burnin_logo", "Burn-in" to "burnin_speed", "Camera screen" to "driving_view", "Speed cameras" to "speedcam_alerts",
        "Web UI" to "web_on_home_wifi",
        features = setOf(Feature.SPEEDCAMS),
    )

    @Test
    fun eachSettingIsOnExactlyOnePage() {
        val all = SettingsPage.entries.flatMap { p -> SettingsPages.on(p, camera.groups).flatMap { it.specs } }.map { it.id }
        assertEquals(camera.doc!!.schema.map { it.id }.sorted(), all.sorted())
    }

    @Test
    fun everydayVideoSettingsAreApartFromTheTuning() {
        assertEquals(
            listOf("Video" to listOf("front_mode", "rear_mirror"), "Picture" to listOf("picture_preset"), "On the video" to listOf("burnin_logo", "burnin_speed")),
            on(SettingsPage.VIDEO, camera),
        )
        assertEquals(listOf("Video" to listOf("front_bitrate_mbps"), "Picture" to listOf("sharpness")), on(SettingsPage.VIDEO_ADVANCED, camera))
    }

    @Test
    fun aPageWithNothingOnItHasNoRow() {
        assertEquals(
            listOf(SettingsPage.RECORDING, SettingsPage.VIDEO, SettingsPage.SOUND, SettingsPage.SCREEN, SettingsPage.SPEEDCAMS), SettingsPages.ofCamera(camera),
        )
        assertEquals(listOf(SettingsPage.RECORDING), SettingsPages.ofCamera(ui("Recording" to "x")))
    }

    @Test
    fun navigationHasItsPageOnlyWithACameraThatHasIt() {
        val nav = ui("Navigation" to "route_guidance", features = setOf(Feature.NAV))
        assertEquals(listOf(SettingsPage.NAVIGATION), SettingsPages.ofCamera(nav))
        assertEquals(listOf("Navigation" to listOf("route_guidance")), on(SettingsPage.NAVIGATION, nav))
        assertFalse(SettingsPage.NAVIGATION in SettingsPages.ofCamera(SettingsUi()))
    }

    @Test
    fun aGroupTheAppDoesNotKnowIsStillShown() {
        val new = ui("Recording" to "x", "Dashboard lamp" to "lamp", "Device" to "TimeZone")
        assertTrue(SettingsPage.MORE in SettingsPages.ofCamera(new))
        assertEquals(listOf("Dashboard lamp" to listOf("lamp"), "Device" to listOf("TimeZone")), on(SettingsPage.MORE, new))
    }

    @Test
    fun beforeTheCameraIsReadThePagesEveryCameraHasAreThere() {
        val pages = SettingsPages.ofCamera(SettingsUi())
        assertTrue(SettingsPage.RECORDING in pages)
        assertFalse(SettingsPage.MORE in pages)
    }

    @Test
    fun aPageOpensWithTheSettingsAnotherReadAndSeesItsChanges() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val shared = MutableStateFlow<SettingsDoc?>(null)
        fun open() = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link, docs = shared)
        val first = open()
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        val page = open()
        val before = page.ui.value.doc?.values?.get(FakeSettingIds.SPEED_STAMP)
        assertEquals(first.ui.value.doc?.values, page.ui.value.doc?.values, "at once, before anything is read")
        val other = if (before == "ON") "OFF" else "ON"
        page.set(FakeSettingIds.SPEED_STAMP, other)
        advanceTimeBy(100)
        assertNotEquals(before, first.ui.value.doc?.values?.get(FakeSettingIds.SPEED_STAMP))
        assertEquals(other, first.ui.value.doc?.values?.get(FakeSettingIds.SPEED_STAMP))
    }

    /** Seen on the camera, 24 Dec 2026: one unanswered read left an error over settings that were there. */
    @Test
    fun aReadTheCameraDidNotAnswerIsTriedAgainBeforeItIsAnError() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        var fail = 1
        val busy = object : CameraRepository by rig.fake {
            override suspend fun settings(): SettingsDoc =
                if (fail-- > 0) throw CameraApiException(ErrorCodes.NOT_CONNECTED, "no answer") else rig.fake.settings()
        }
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        val page = SettingsViewModel(busy, rig.manager, rig.prefs, rig.store, rig.link)
        advanceTimeBy(5_000)
        assertEquals(null, page.ui.value.message)
        assertTrue(page.ui.value.doc != null)
        fail = 2
        val second = SettingsViewModel(busy, rig.manager, rig.prefs, rig.store, rig.link)
        advanceTimeBy(5_000)
        assertTrue(second.ui.value.message != null, "twice is an error")
    }
}
