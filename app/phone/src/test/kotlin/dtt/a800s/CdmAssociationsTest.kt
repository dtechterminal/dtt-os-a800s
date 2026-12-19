package dtt.a800s

import dtt.a800s.connection.Association
import dtt.a800s.connection.AssociationTarget
import dtt.a800s.connection.CdmAssociations
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A31: which CDM associations the app reuses and removes (pure rules). */
class CdmAssociationsTest {
    private val cam = "02:11:22:33:44:55"
    private val other = "02:aa:bb:cc:dd:ee"
    private fun a(id: Int?, bssid: String = cam, ssid: String = "DTT-A800S-7F2C") = Association(id, ssid, bssid)

    @Test
    fun reusesTheNewestForTheSameCamera() {
        val held = listOf(a(4), a(9, other), a(7), a(5))
        assertEquals(7, CdmAssociations.reusable(held, AssociationTarget.Exact("DTT-A800S-7F2C", cam.uppercase()))?.id)
        assertNull(CdmAssociations.reusable(held, AssociationTarget.Exact("DTT-A800S-7F2C", "02:00:00:00:00:01")))
        assertNull(CdmAssociations.reusable(listOf(a(4)), AssociationTarget.Exact("70mai_A800S_x", cam)), "another SSID on that BSSID")
        val legacy = a(null, ssid = "")
        assertEquals(legacy, CdmAssociations.reusable(listOf(legacy), AssociationTarget.Exact("DTT-A800S-7F2C", cam)), "API 29–32 entries have no SSID")
    }

    @Test
    fun theOwnersSevenBecomeOne() {
        // The owner's phone on 19 Dec: ids 4–10, one camera; the pairing holds 10.
        val held = (4..10).map { a(it) }
        assertEquals((4..9).toList(), CdmAssociations.stale(held, 10, cam).map { it.id })
        assertEquals((5..10).toList(), CdmAssociations.stale(held, 4, cam).map { it.id })
    }

    @Test
    fun withoutTheStoredIdTheNewestForTheCameraStays() {
        val held = listOf(a(4), a(6), a(5, other))
        assertEquals(listOf(4, 5), CdmAssociations.stale(held, 99, cam).map { it.id })
        assertEquals(listOf(4, 5), CdmAssociations.stale(held, null, cam).map { it.id })
        assertEquals(listOf(4, 6, 5), CdmAssociations.stale(held, null, "02:00:00:00:00:01").map { it.id }, "nothing held for it")
    }

    @Test
    fun entriesWithoutIdForTheCameraAreNeverStale() {
        val held = listOf(a(null, ssid = ""), a(null, other, ""), a(null, ssid = ""))
        assertEquals(listOf(other), CdmAssociations.stale(held, null, cam).map { it.bssid })
    }

    @Test
    fun startupNeverRemovesTheAssociationInUse() {
        // Every possible stored id among the owner's 7, plus other cameras and id-less entries.
        val held = (4..10).map { a(it) } + listOf(a(2, other), a(null, other, ""), a(null, ssid = ""))
        for (stored in 4..10) {
            val keep = CdmAssociations.inUse(held, stored, cam)!!
            assertEquals(stored, keep.id)
            val gone = CdmAssociations.duplicates(held, keep, cam)
            assertFalse(gone.any { it.id == stored }, "in use: $stored")
            assertEquals((4..10).filter { it != stored }, gone.map { it.id }, "only this camera's other ids")
        }
    }

    @Test
    fun startupKeepsTheNewestWhenTheStoredIdIsGone() {
        val held = listOf(a(4), a(6), a(5, other))
        assertEquals(6, CdmAssociations.inUse(held, 99, cam)?.id)
        assertEquals(6, CdmAssociations.inUse(held, null, cam)?.id)
        assertNull(CdmAssociations.inUse(listOf(a(5, other)), 5, cam), "id 5 is another camera's")
        val mixed = listOf(a(5, other), a(6), a(7))
        val keep = CdmAssociations.inUse(mixed, 5, cam)!!
        assertEquals(7, keep.id)
        assertEquals(listOf(6), CdmAssociations.duplicates(mixed, keep, cam).map { it.id }, "a stored id of another network never empties this camera")
        assertNull(CdmAssociations.inUse(listOf(a(5, other)), null, cam), "nothing held for this camera")
    }

    @Test
    fun aFailedAttemptRemovesOnlyWhatItMade() {
        assertTrue(CdmAssociations.discardable(a(11), cam), "a new id never belongs to the pairing")
        assertTrue(CdmAssociations.discardable(a(11), null))
        assertFalse(CdmAssociations.discardable(a(10).copy(reused = true), null), "reused: not this attempt's")
        assertFalse(CdmAssociations.discardable(a(null), cam.uppercase()), "by MAC it would take the pairing's too")
        assertTrue(CdmAssociations.discardable(a(null, other), cam))
    }
}
