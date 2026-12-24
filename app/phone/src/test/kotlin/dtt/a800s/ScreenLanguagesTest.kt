package dtt.a800s

import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.fake.FakeSettingIds
import dtt.a800s.camera.logic.LanguagePack
import dtt.a800s.connection.Want
import dtt.a800s.data.ScreenLanguages
import dtt.a800s.data.SettingsKeeper
import dtt.a800s.ui.settings.SettingsViewModel
import java.io.File
import java.nio.file.Files
import java.util.zip.CRC32
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The camera's screen has English; its other languages come from the app. */
@OptIn(ExperimentalCoroutinesApi::class)
class ScreenLanguagesTest {
    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private val hindi = File("../../shell/packs/hi.dttlang").readBytes()
    private val russian = File("../../shell/packs/ru.dttlang").readBytes()
    private val styles = LanguagePack.read(hindi)!!.styles
    private var carried = mapOf("hi" to hindi, "ru" to russian)

    /** The pack as another version of the app has it: the same but for its last byte. */
    private fun other(pack: ByteArray) = pack.copyOf().also { b ->
        b[b.size - 1] = (b[b.size - 1] + 1).toByte()
        val crc = CRC32().apply { update(b, 0, 28); update(b, 32, b.size - 32) }.value
        for (i in 0..3) b[28 + i] = (crc shr (8 * i)).toByte()
    }

    private suspend fun TestScope.paired(): Pair<TestRig, ScreenLanguages> {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.fake.screenStyles = styles
        val languages = ScreenLanguages(rig.fake, rig.manager, { carried[it] }, backgroundScope)
        languages.start()
        return rig to languages
    }

    private fun TestScope.connect(rig: TestRig) {
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
    }

    private suspend fun language(rig: TestRig) = rig.fake.settings().values[FakeSettingIds.LANGUAGE]

    @Test
    fun choosingALanguageSendsItThenSetsIt() = runTest {
        val (rig, languages) = paired()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val slow = object : CameraRepository by rig.fake {
            override suspend fun updateSettings(values: Map<String, String>) = rig.fake.updateSettings(values).also { delay(50) }
        }
        val vm = SettingsViewModel(slow, rig.manager, rig.prefs, rig.store, rig.link, languages = languages)
        connect(rig)
        assertEquals(0, rig.fake.screenPacksSent, "English needs none")
        vm.set(FakeSettingIds.LANGUAGE, "hi")
        advanceTimeBy(20)
        assertEquals("Sending हिन्दी to the camera…", vm.ui.value.message)
        advanceTimeBy(200)
        assertEquals("hi", language(rig))
        assertEquals("hi", rig.fake.screenLanguage().language)
        assertNull(vm.ui.value.message)
        // English and back: the pack is there already.
        for (l in listOf("en", "hi")) { vm.set(FakeSettingIds.LANGUAGE, l); advanceTimeBy(200) }
        assertEquals("hi", language(rig))
        assertEquals(1, rig.fake.screenPacksSent)
        // Another one takes its place.
        vm.set(FakeSettingIds.LANGUAGE, "ru")
        advanceTimeBy(200)
        assertEquals("ru" to "ru", language(rig) to rig.fake.screenLanguage().language)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aPackForOtherSoftwareLeavesTheSettingAsItWas() = runTest {
        val (rig, languages) = paired()
        rig.fake.screenStyles = "00000001"
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link, languages = languages)
        connect(rig)
        vm.set(FakeSettingIds.LANGUAGE, "hi")
        advanceTimeBy(200)
        assertEquals("en", language(rig))
        assertEquals("en", vm.ui.value.doc!!.values[FakeSettingIds.LANGUAGE])
        assertEquals("This language needs newer software. Update this app and the camera, then try again.", vm.ui.value.message)
        assertTrue(vm.ui.value.pending.isEmpty())
        // An app without the pack says the same, and the camera refuses the setting by itself.
        assertEquals(ErrorCodes.LANGUAGE_PACK_VERSION, assertFailsWith<CameraApiException> { languages.prepare("pl") }.code)
        assertEquals(ErrorCodes.LANGUAGE_PACK_MISSING, assertFailsWith<CameraApiException> { rig.fake.updateSettings(mapOf(FakeSettingIds.LANGUAGE to "pl")) }.code)
        rig.manager.release(Want.UI)
    }

    /** After an update of the camera its texts are newer than the pack it has. */
    @Test
    fun aNewerPackGoesByItselfOnceConnected() = runTest {
        val (rig, _) = paired()
        connect(rig)
        rig.fake.setScreenLanguage(other(hindi))
        rig.fake.updateSettings(mapOf(FakeSettingIds.LANGUAGE to "hi"))
        val mine = LanguagePack.read(hindi)!!.id
        suspend fun reconnect() {
            rig.manager.release(Want.UI)
            advanceTimeBy(20_000)
            connect(rig)
        }
        // Complete, though not this app's: left alone, or two phones would take turns.
        reconnect()
        assertTrue(rig.fake.screenLanguage().id != mine)
        rig.fake.screenMissing = 2
        reconnect()
        assertEquals(mine, rig.fake.screenLanguage().id)
        val sent = rig.fake.screenPacksSent
        reconnect()
        assertEquals(sent, rig.fake.screenPacksSent, "the same pack is not sent again")
        rig.manager.release(Want.UI)
    }

    @Test
    fun aCameraWithoutTheFeatureIsJustSet() = runTest {
        val (rig, languages) = paired()
        rig.fake.features = Feature.entries.toSet() - Feature.SCREEN_LANGUAGE
        connect(rig)
        languages.prepare("hi")
        rig.fake.updateSettings(mapOf(FakeSettingIds.LANGUAGE to "hi"))
        assertEquals(0, rig.fake.screenPacksSent)
        rig.manager.release(Want.UI)
    }

    /** After a factory reset the kept settings come back, the language with its pack. */
    @Test
    fun settingsBroughtBackBringTheLanguage() = runTest {
        val (rig, languages) = paired()
        val dir = Files.createTempDirectory("keeper").toFile()
        val keeper = SettingsKeeper(rig.fake, rig.manager, MutableStateFlow(null), dir, backgroundScope, rig.clock, StandardTestDispatcher(testScheduler), languages)
        connect(rig)
        languages.prepare("ru")
        rig.fake.updateSettings(mapOf(FakeSettingIds.LANGUAGE to "ru", FakeSettingIds.CLIP_LENGTH to "3"))
        keeper.look()
        rig.fake.action(CameraAction.FACTORY_RESET)
        rig.store.clear()
        rig.manager.reloadPairing()
        advanceTimeBy(1_000)
        rig.fake.openPairingWindow()
        rig.pairDirectly()
        advanceTimeBy(20_000)
        assertNull(rig.fake.screenLanguage().language)
        assertEquals(SettingsKeeper.Restored(2, false, emptyList()), keeper.restore())
        assertEquals("ru" to "ru", language(rig) to rig.fake.screenLanguage().language)
        rig.manager.release(Want.UI)
    }
}
