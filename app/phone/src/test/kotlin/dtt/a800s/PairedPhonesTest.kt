package dtt.a800s

import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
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
        assertTrue(vm.ui.value.message!!.contains("passphrase changed"))
        rig.manager.release(Want.UI)
    }
}
