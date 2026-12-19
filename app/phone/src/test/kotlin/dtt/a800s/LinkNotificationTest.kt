package dtt.a800s

import dtt.a800s.camera.Feature
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Notifications
import org.testng.annotations.Test
import java.time.Instant
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The link notification's Lock clip button (A44). */
class LinkNotificationTest {
    private val connected = ConnectionState.Connected(1L, Instant.EPOCH)

    @Test
    fun lockClipOnlyWhenTheCameraCanMarkAMoment() {
        assertTrue(Notifications.showsLockClip(connected, setOf(Feature.MOMENTS, Feature.ACTIONS)))
        // Phase 1 (stock cardv) has no `moments`: the button did nothing on the A800S.
        assertFalse(Notifications.showsLockClip(connected, setOf(Feature.ACTIONS, Feature.SETTINGS)))
        assertFalse(Notifications.showsLockClip(ConnectionState.Connecting(1), setOf(Feature.MOMENTS)))
        assertFalse(Notifications.showsLockClip(ConnectionState.Disconnected(null), setOf(Feature.MOMENTS)))
    }
}
