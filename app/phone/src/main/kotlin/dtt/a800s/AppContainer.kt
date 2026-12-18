package dtt.a800s

import android.content.Context
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.UpdateSource
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.fake.FakeUpdateSource
import dtt.a800s.connection.AndroidCameraLink
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionManager
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.core.CoreCameraRepository
import dtt.a800s.data.AppPrefs
import dtt.a800s.data.AssetFrameSource
import dtt.a800s.data.KeystorePairingStore
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.map.InternetMonitor
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob

/**
 * Manual dependency wiring. `-Pdtt.camera=fake` (default) runs the simulated camera with the
 * simulated link; `-Pdtt.camera=core` uses dtt-core with the
 * real CDM + `WifiNetworkSpecifier` link.
 */
class AppContainer(context: Context) {
    private val app = context.applicationContext
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    val simulated: Boolean = BuildConfig.CAMERA_BACKEND == "fake"

    val prefs: Prefs = AppPrefs(app)
    val pairingStore: PairingStore = KeystorePairingStore(app)

    /** Non-null only in the simulated build: the emulator controls (impact, heat, pairing window). */
    val fakeCamera: FakeCameraRepository? =
        if (simulated) FakeCameraRepository(
            AssetFrameSource(app.assets), scope,
            // Two more clients for the Paired phones screen.
            config = FakeCameraRepository.Config(otherClients = listOf("Pixel 8" to "phone", "Laptop browser" to "browser")),
        ) else null

    val repository: CameraRepository = fakeCamera ?: CoreCameraRepository(scratchDir = app.cacheDir)

    val link: CameraLink = fakeCamera?.let { SimulatedCameraLink(it) } ?: AndroidCameraLink(app)

    val updates: UpdateSource = if (simulated) FakeUpdateSource() else UpdateSource { null }

    val connectionManager = ConnectionManager(repository, link, pairingStore, prefs, scope)
    val connection: CameraSession get() = connectionManager

    val trips = TripsRepository(repository, connection, scope, fakeCamera?.data?.places ?: emptyList())

    val files = DeviceFiles(app)

    /** The phone's default network (maps only; the camera link is never the default network). */
    val internet = InternetMonitor(app)

    init {
        // The simulated camera forgets everything when the process dies; the phone's stored
        // pairing would then be "unknown_key". Re-introduce it, as a real camera would remember it.
        fakeCamera?.let { fake -> pairingStore.load()?.let { fake.trustClient(it.credentials) } }
    }
}
