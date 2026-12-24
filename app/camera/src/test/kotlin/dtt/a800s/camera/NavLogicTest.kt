package dtt.a800s.camera

import dtt.a800s.camera.logic.GeoLink
import dtt.a800s.camera.logic.NavPlace
import dtt.a800s.camera.logic.NavPlaces
import dtt.a800s.camera.nav.NavPack
import dtt.a800s.camera.nav.NavStatus
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Places from other apps, and the phone's own list of places. The places are public squares. */
class NavLogicTest {
    @Test fun `geo links as maps apps write them`() {
        assertEquals(GeoLink(49.6117, 6.13, null, null), GeoLink.parse("geo:49.6117,6.13"))
        assertEquals(GeoLink(49.6117, 6.13, null, null), GeoLink.parse("geo:49.6117,6.13;u=35"))
        assertEquals(GeoLink(49.6117, 6.13, null, null), GeoLink.parse("GEO:49.6117,6.13?z=14"))
        assertEquals(GeoLink(-33.8568, 151.2153, "Opera House", null), GeoLink.parse("geo:0,0?q=-33.8568,151.2153(Opera+House)"))
        assertEquals(GeoLink(49.6117, 6.13, "Place d'Armes", null), GeoLink.parse("geo:49.6117,6.13?q=Place%20d%27Armes"))
        assertEquals(GeoLink(null, null, null, "Place d'Armes, Luxembourg"), GeoLink.parse("geo:0,0?q=Place+d%27Armes%2C+Luxembourg"))
        assertEquals(GeoLink(35.6586, 139.7454, null, null), GeoLink.parse("geo:1,1?z=3&q=35.6586,139.7454"))
    }

    @Test fun `what is not a place is nothing`() {
        for (bad in listOf(
            "", "geo:", "geo:0,0", "geo:91,0", "geo:10,181", "geo:abc", "http://example.org/?q=1,2", "geo:1", "geo:0,0?q=",
            "geo:0,0?q=%", "geo:" + "1".repeat(3000),
        )) assertNull(GeoLink.parse(bad), bad)
        // Control characters from a link never reach the screen.
        assertEquals("ab", GeoLink.parse("geo:0,0?q=a%0A%00b ")?.query)
    }

    private val tower = NavPlace("Tower", 48.8584, 2.2945)
    private val gate = NavPlace("Gate", 52.5163, 13.3777)

    @Test fun `recent places are the last ten, saved ones stay`() {
        var all = NavPlaces().used(tower, 10).save(gate, " The gate ")
        assertEquals(listOf("The gate"), all.saved.map { it.name })
        assertEquals(listOf("Tower"), all.recent.map { it.name })
        repeat(15) { i -> all = all.used(NavPlace("P$i", 10.0 + i, 20.0), 100L + i) }
        assertEquals(NavPlaces.MAX_RECENT, all.recent.size)
        assertEquals("P14", all.recent.first().name)
        assertTrue(all.recent.none { it.name == "Tower" })
        assertEquals(1, all.saved.size)
        // A saved place driven to again keeps its name and is not listed twice.
        all = all.used(NavPlace("Brandenburger Tor", 52.51631, 13.37771), 500)
        assertEquals(listOf("The gate"), all.saved.map { it.name })
        assertEquals(500, all.saved.single().usedS)
        assertTrue(all.recent.none { it.sameSpot(gate) })
        assertEquals(0, all.remove(gate).saved.size)
        assertEquals(0, all.clearRecent().recent.size)
    }

    @Test fun `the list survives its file and a damaged file is an empty list`() {
        val all = NavPlaces().used(tower, 10).save(gate, "Gate")
        assertEquals(all, NavPlaces.decode(all.encode()))
        assertEquals(NavPlaces(), NavPlaces.decode(null))
        assertEquals(NavPlaces(), NavPlaces.decode("{\"places\":[{\"name\":1}]}"))
        assertEquals(NavPlaces(), NavPlaces.decode("{\"places\":[{\"name\":\"x\",\"lat\":900.0,\"lon\":0.0}]}"))
        val long = NavPlaces.decode("{\"places\":[{\"name\":\"${"n".repeat(500)}\",\"lat\":1.0,\"lon\":2.0,\"other\":true}]}")
        assertEquals(NavPlaces.MAX_NAME, long.recent.single().name.length)
    }

    @Test fun `room on the camera counts the pack that is replaced`() {
        val st = NavStatus(packs = listOf(NavPack("a", "A", "", 100, 0, null)), maxBytes = 150, usedBytes = 100)
        assertTrue(st.roomFor("a", 150))
        assertTrue(!st.roomFor("b", 60))
        assertTrue(st.roomFor("b", 50))
    }
}
