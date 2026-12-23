package dtt.a800s

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.connection.Want
import dtt.a800s.data.SettingsKeeper
import dtt.a800s.ui.settings.CardSpaceViewModel
import dtt.a800s.ui.settings.StartPictureViewModel
import java.nio.file.Files
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

@OptIn(ExperimentalCoroutinesApi::class)
class StartPictureViewModelTest {
    private val open = mutableListOf<ViewModel>()

    private fun onMain(features: Set<Feature> = Feature.entries.toSet(), body: suspend TestScope.(TestRig) -> Unit) = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val rig = TestRig(this)
            rig.fake.features = features
            rig.pairDirectly()
            rig.manager.want(Want.UI)
            advanceTimeBy(1_000)
            body(rig)
            rig.manager.release(Want.UI)
        } finally {
            open.onEach { it.viewModelScope.cancel() }.clear()
            Dispatchers.resetMain()
        }
    }

    private fun TestScope.vm(rig: TestRig): StartPictureViewModel {
        val io = StandardTestDispatcher(testScheduler)
        val keeper = SettingsKeeper(rig.fake, rig.manager, MutableStateFlow(null), Files.createTempDirectory("pic").toFile(), backgroundScope, rig.clock, io)
        return StartPictureViewModel(rig.fake, rig.manager, keeper, io).also(open::add)
    }

    @Test
    fun sendsThePictureAndGoesBackToTheDefault() = onMain { rig ->
        val vm = vm(rig)
        advanceTimeBy(1_000)
        assertTrue(vm.ui.value.known && vm.ui.value.supported)
        assertNull(vm.ui.value.id)
        var closed = false
        vm.use({ IntArray(StartPictureFile.WIDTH * StartPictureFile.HEIGHT) { 0x336699 } }) { closed = true }
        advanceTimeBy(1_000)
        assertTrue(closed)
        val id = assertNotNull(rig.fake.startPicture().id)
        assertEquals(id, vm.ui.value.id)
        assertEquals(id, StartPictureFile.id(assertNotNull(vm.ui.value.file)))
        vm.reset()
        advanceTimeBy(1_000)
        assertNull(rig.fake.startPicture().id)
        assertNull(vm.ui.value.file)
        assertFalse(vm.ui.value.busy)
    }

    @Test
    fun anOlderCameraIsNotAsked() = onMain(Feature.entries.toSet() - Feature.START_PICTURE) { rig ->
        val vm = vm(rig)
        advanceTimeBy(1_000)
        assertFalse(vm.ui.value.supported)
        assertNull(vm.ui.value.message)
    }

    @Test
    fun theCardsUseIsRead() = onMain { rig ->
        val vm = CardSpaceViewModel(rig.fake, rig.manager).also(open::add)
        advanceTimeBy(1_000)
        assertTrue(assertNotNull(vm.ui.value.files).isNotEmpty())
        assertTrue(vm.ui.value.totalBytes > vm.ui.value.freeBytes)
    }
}
