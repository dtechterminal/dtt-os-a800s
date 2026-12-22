package dtt.a800s

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import dtt.a800s.ui.settings.PairedPhonesViewModel
import dtt.a800s.ui.settings.PhonesOutcome
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

/** S9 Paired phones: list, remove one, Forget all (removes the others and changes the passphrase). */
@OptIn(ExperimentalCoroutinesApi::class)
class PairedPhonesTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private suspend fun TestScope.connected(): Pair<TestRig, PairedPhonesViewModel> {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this, otherClients = listOf("Old phone" to "phone", "Laptop" to "browser"))
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        val vm = PairedPhonesViewModel(rig.fake, rig.manager, rig.store)
        advanceTimeBy(100)
        return rig to vm
    }

    @Test
    fun listsAndRemovesAnotherClient() = runTest {
        val (rig, vm) = connected()
        val outcomes = mutableListOf<PhonesOutcome>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { vm.outcomes.toList(outcomes) }
        val list = vm.ui.value.clients!!
        assertEquals(setOf("Old phone", "Laptop", "Test phone"), list.map { it.name }.toSet())
        assertTrue(list.single { it.current }.name == "Test phone")
        vm.revoke(list.single { it.name == "Old phone" })
        advanceTimeBy(100)
        assertEquals(setOf("Laptop", "Test phone"), rig.fake.clientNames().toSet())
        assertEquals(listOf(PhonesOutcome.DONE), outcomes)
        vm.revoke(list.single { it.current })
        advanceTimeBy(100)
        assertTrue("Test phone" in rig.fake.clientNames(), "this phone is removed with Unpair, not here")
        rig.manager.release(Want.UI)
    }

    @Test
    fun forgetAllKeepsThisPhoneAndStoresTheNewPassphrase() = runTest {
        val (rig, vm) = connected()
        val before = rig.store.load()!!.passphrase
        vm.forgetAll()
        advanceTimeBy(100)
        assertEquals(listOf("Test phone"), rig.fake.clientNames())
        val stored = rig.store.load()!!.passphrase
        assertNotEquals(before, stored)
        assertEquals(rig.fake.passphrase, stored, "the next join uses the camera's new passphrase")
        assertEquals(rig.fake.passphrase, rig.manager.paired.value!!.passphrase)
        assertTrue(vm.ui.value.message!!.contains("Wi-Fi password changed"))
        rig.manager.release(Want.UI)
    }

    /** The camera already has the new password when the phone fails to store it: no crash, pair again. */
    @Test
    fun aPasswordThatCannotBeSavedSaysPairAgain() = runTest {
        val (rig, _) = connected()
        val before = rig.store.load()!!.passphrase
        val broken = object : PairingStore by rig.store {
            override fun save(camera: PairedCamera) = throw IllegalStateException("could not store the pairing")
        }
        val vm = PairedPhonesViewModel(rig.fake, rig.manager, broken)
        val outcomes = mutableListOf<PhonesOutcome>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { vm.outcomes.toList(outcomes) }
        advanceTimeBy(100)
        vm.forgetAll()
        advanceTimeBy(100)
        assertNotEquals(before, rig.fake.passphrase)
        val ui = vm.ui.value
        assertFalse(ui.forgettingAll)
        assertTrue("Wi-Fi password changed" in ui.message!! && "Phone, then Pair" in ui.message, ui.message)
        assertEquals(listOf(PhonesOutcome.FAILED), outcomes)
        rig.manager.release(Want.UI)
    }

    /** The camera refuses the change, or its answer is lost: never "changed". */
    @Test
    fun aRotationThatFailedIsNotCalledChanged() = runTest {
        val (rig, _) = connected()
        for ((status, words) in listOf(503 to "password did not change", 0 to "didn't say whether")) {
            val repo = object : CameraRepository by rig.fake {
                override suspend fun rotateHotspotPassphrase(): String = throw CameraApiException("unavailable", "no", status)
            }
            val vm = PairedPhonesViewModel(repo, rig.manager, rig.store)
            advanceTimeBy(100)
            vm.forgetAll()
            advanceTimeBy(100)
            assertTrue(words in vm.ui.value.message!!, vm.ui.value.message)
            assertEquals(rig.fake.passphrase, rig.store.load()!!.passphrase)
        }
        rig.manager.release(Want.UI)
    }
}
