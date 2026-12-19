package dtt.a800s

import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.HotspotDetect
import dtt.a800s.connection.WifiOffWords
import dtt.a800s.connection.WifiRadio
import dtt.a800s.connection.Want
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * A34: with the phone's Wi-Fi off the app says so and waits for it, instead of asking Android for
 * the camera's network every 15 s and saying the camera is out of range.
 */
class WifiOffTest {

    @Test
    fun wifiOffSaysSoAndNeverTriesToJoin() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.setRadio(WifiRadio(enabled = false))
        rig.manager.want(Want.UI)
        advanceTimeBy(10 * 60_000L)
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertTrue(c.wifiOff)
        assertFalse(c.hotspotOn)
        assertNull(c.problem, "not a camera problem")
        assertEquals(0, rig.link.joins, "no join attempts while Wi-Fi is off")
    }

    @Test
    fun theHotspotIsMentionedAndFollowed() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.setRadio(WifiRadio(enabled = false, hotspotOn = true))
        rig.manager.want(Want.UI)
        runCurrent()
        assertTrue(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).hotspotOn)
        rig.link.setRadio(WifiRadio(enabled = false, hotspotOn = false))
        runCurrent()
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertTrue(c.wifiOff)
        assertFalse(c.hotspotOn, "hotspot turned off, Wi-Fi still off")
        assertEquals(0, rig.link.joins)
    }

    @Test
    fun wifiComingBackConnectsAtOnce() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.setRadio(WifiRadio(enabled = false))
        rig.manager.want(Want.UI)
        advanceTimeBy(60_000)
        rig.link.setRadio(WifiRadio(enabled = true))
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        assertEquals(1, rig.link.joins)
    }

    @Test
    fun wifiSwitchedOffWhileConnectedWaitsInsteadOfRetrying() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        rig.link.setRadio(WifiRadio(enabled = false, hotspotOn = true)) // drops the link, as on a phone
        advanceTimeBy(5 * 60_000L)
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertTrue(c.wifiOff && c.hotspotOn)
        assertEquals(1, rig.link.joins, "only the first join")
        rig.link.setRadio(WifiRadio(enabled = true))
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        assertEquals(2, rig.link.joins)
    }

    @Test
    fun wifiSwitchedOffDuringTheBackoffWaitsAtOnce() = runTest {
        // Camera off: joins fail and the loop backs off; Wi-Fi goes off meanwhile.
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.store.save(rig.store.load()!!.withPassphrase("not-the-passphrase"))
        rig.manager.reloadPairing()
        rig.manager.want(Want.UI)
        advanceTimeBy(20_000)
        val tried = rig.link.joins
        assertTrue(tried >= 3)
        assertFalse(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).wifiOff)
        rig.link.setRadio(WifiRadio(enabled = false))
        runCurrent()
        assertTrue(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).wifiOff, "no need to sit out the 15 s")
        advanceTimeBy(5 * 60_000L)
        assertEquals(tried, rig.link.joins)
    }

    @Test
    fun hotspotFromInterfacesAndApStates() {
        assertTrue(HotspotDetect.fromInterfaces(false, listOf("lo", "rmnet_data0", "swlan0")), "Samsung")
        assertTrue(HotspotDetect.fromInterfaces(false, listOf("ap0")))
        assertTrue(HotspotDetect.fromInterfaces(false, listOf("wlan1")))
        assertFalse(HotspotDetect.fromInterfaces(false, listOf("lo", "rmnet_data0", "p2p-wlan0-0", "dummy0")))
        assertFalse(HotspotDetect.fromInterfaces(true, listOf("wlan0", "swlan0")), "no guess with the client on")
        assertEquals(true, HotspotDetect.fromApState(13))
        assertEquals(true, HotspotDetect.fromApState(12))
        assertEquals(false, HotspotDetect.fromApState(11))
        assertEquals(false, HotspotDetect.fromApState(14))
        assertNull(HotspotDetect.fromApState(-1))
    }

    @Test
    fun theWords() {
        assertTrue(WifiOffWords.detail(false).startsWith("Wi-Fi is off on this phone"))
        assertFalse("hotspot" in WifiOffWords.detail(false))
        assertTrue("hotspot is on" in WifiOffWords.detail(true))
    }
}
