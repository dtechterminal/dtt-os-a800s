package dtt.a800s.camera

import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.camera.logic.PhoneCountry
import dtt.a800s.camera.logic.TimeSyncPolicy
import org.testng.annotations.Test
import java.time.Duration
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class PairingRulesTest {
    @Test
    fun cdmFilterIsAnchored() {
        assertTrue(PairingRules.cdmMatches("DTT-A800S-7F2C"))
        // CDM uses find(): without anchors these would all match.
        assertFalse(PairingRules.cdmMatches("XDTT-A800S-7F2C"))
        assertFalse(PairingRules.cdmMatches("DTT-A800S-7F2C-guest"))
        assertFalse(PairingRules.cdmMatches("DTT-A800S-7f2c"))
        assertFalse(PairingRules.cdmMatches("DTT-A800S-7F2"))
    }

    @Test
    fun exactPatternMatchesOnlyThatSsid() {
        val stock = "70mai_A800S_3f9a"
        val p = Regex(PairingRules.exactSsidPattern(stock))
        assertTrue(p.containsMatchIn(stock))
        assertFalse(p.containsMatchIn("x$stock"))
        assertFalse(p.containsMatchIn("${stock}x"))
        // Regex characters in an SSID are literal.
        val odd = Regex(PairingRules.exactSsidPattern("cam.(1)"))
        assertTrue(odd.containsMatchIn("cam.(1)"))
        assertFalse(odd.containsMatchIn("camX(1)"))
        assertEquals("3F9A", PairingRules.suffix("DTT-A800S-3F9A"))
    }

    @Test
    fun passphrases() {
        assertTrue(PairingRules.isPassphrase("k7m2p-xq4rt-9hnwe-c3vja"))
        assertFalse(PairingRules.isPassphrase("short"))
        assertFalse(PairingRules.isPassphrase("x".repeat(64)))
        assertFalse(PairingRules.isPassphrase("tab\there!!"))
    }

    @Test
    fun codes() {
        assertEquals("482913", PairingRules.normalizeCode("482 913"))
        assertEquals("123456", PairingRules.normalizeCode("12-34-56-78"))
        assertTrue(PairingRules.isCompleteCode("482913"))
        assertFalse(PairingRules.isCompleteCode("48291"))
    }

    @Test
    fun bssids() {
        assertEquals("02:3c:7a:91:7f:2c", PairingRules.normalizeBssid("02-3C-7A-91-7F-2C"))
        assertNull(PairingRules.normalizeBssid("02:3c:7a:91:7f"))
        assertTrue(PairingRules.isPinnableBssid("02:3c:7a:91:7f:2c"))
        assertFalse(PairingRules.isPinnableBssid("00:00:00:00:00:00"))
        assertFalse(PairingRules.isPinnableBssid("ff:ff:ff:ff:ff:ff"))
        assertFalse(PairingRules.isPinnableBssid("01:00:5e:00:00:01"))
        assertTrue(PairingRules.bssidMatches("02:3C:7A:91:7F:2C", "02:3c:7a:91:7f:2c"))
        assertFalse(PairingRules.bssidMatches("02:3c:7a:91:7f:2d", "02:3c:7a:91:7f:2c"))
        assertFalse(PairingRules.bssidMatches(null, "02:3c:7a:91:7f:2c"))
    }

    @Test
    fun associationCoversOnlyThePairedHotspot() {
        val camera = "02:3c:7a:91:7f:2c"
        // MacAddress.toString() is lower case; getAssociations() on API 29–32 may be upper case.
        assertTrue(PairingRules.associationCovers(camera, listOf("02:3C:7A:91:7F:2C")))
        assertTrue(PairingRules.associationCovers("02-3C-7A-91-7F-2C", listOf(null, "aa:bb:cc:dd:ee:ff", camera)))
        assertFalse(PairingRules.associationCovers(camera, emptyList()), "no association")
        assertFalse(PairingRules.associationCovers(camera, listOf("02:3c:7a:91:7f:2d")), "another device")
        assertFalse(PairingRules.associationCovers(camera, listOf(null, "", "not a mac")), "malformed entries")
        assertFalse(PairingRules.associationCovers(null, listOf(camera)), "no paired BSSID")
    }

    @Test
    fun exactCdmFilterMatchesOnlyThePairedSsid() {
        // The filter the Settings row asks with is the same exact pattern as the QR path.
        val p = java.util.regex.Pattern.compile(PairingRules.exactSsidPattern("DTT-A800S-7F2C"))
        assertTrue(p.matcher("DTT-A800S-7F2C").find())
        assertFalse(p.matcher("DTT-A800S-7F2C-guest").find(), "CDM uses find(): anchored")
        assertFalse(p.matcher("xDTT-A800S-7F2C").find())
        assertFalse(p.matcher("DTT-A800S-7F2D").find())
    }

    @Test
    fun timeSyncPolicy() {
        val now = Instant.parse("2026-12-18T09:00:00Z")
        val dev = DeviceInfo("c", "A800S", "0.2.4", "1.0", 1, now, true, TimeSource.PHONE, 0, "e")
        assertFalse(TimeSyncPolicy.shouldSet(dev, null, now))
        assertTrue(TimeSyncPolicy.shouldSet(dev.copy(timeValid = false), null, now))
        assertTrue(TimeSyncPolicy.shouldSet(dev.copy(time = now - Duration.ofSeconds(5)), Gps(GpsFix.NONE, 0), now))
        assertFalse(TimeSyncPolicy.shouldSet(dev.copy(time = now - Duration.ofSeconds(5)), Gps(GpsFix.FIX_3D, 9), now))
        assertFalse(TimeSyncPolicy.shouldSet(null, null, now))
        // Right clock, wrong zone (a camera never set by a phone names clips in UTC).
        assertTrue(TimeSyncPolicy.shouldSet(dev, Gps(GpsFix.FIX_3D, 9), now, phoneOffsetS = 19800))
        assertFalse(TimeSyncPolicy.shouldSet(dev, null, now, phoneOffsetS = 0))
        // The country: only a camera that takes one (`country` present) and holds another.
        assertFalse(TimeSyncPolicy.shouldSet(dev, null, now, 0, phoneCountry = "IN"))
        assertTrue(TimeSyncPolicy.shouldSet(dev.copy(country = ""), null, now, 0, phoneCountry = "IN"))
        assertTrue(TimeSyncPolicy.shouldSet(dev.copy(country = "US"), null, now, 0, phoneCountry = "IN"))
        assertFalse(TimeSyncPolicy.shouldSet(dev.copy(country = "IN"), null, now, 0, phoneCountry = "in"))
        assertFalse(TimeSyncPolicy.shouldSet(dev.copy(country = ""), null, now, 0, phoneCountry = null))
    }

    @Test
    fun phoneCountry() {
        assertEquals("IN", PhoneCountry.pick("in", "us", "GB"))
        assertEquals("US", PhoneCountry.pick("", " us ", "GB"))
        assertEquals("GB", PhoneCountry.pick(null, "", "GB"))
        assertEquals(null, PhoneCountry.pick(null, "", ""))
        assertEquals(null, PhoneCountry.pick("419"))
    }
}
