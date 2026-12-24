package dtt.a800s

import android.app.ActivityManager
import android.content.Context
import android.os.Build
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.connection.AndroidCameraLink
import dtt.a800s.connection.AndroidCarPresence
import dtt.a800s.connection.CarPresence
import dtt.a800s.connection.LinkProgress
import dtt.a800s.connection.NoCarPresence
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CdmAssociations
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionManager
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.connection.phoneCountry
import dtt.a800s.core.CoreCameraRepository
import dtt.a800s.data.AppPrefs
import dtt.a800s.data.AssetFrameSource
import dtt.a800s.data.KeystorePairingStore
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import dtt.a800s.data.ScreenLanguages
import dtt.a800s.data.SettingsKeeper
import dtt.a800s.diag.AndroidReportSource
import dtt.a800s.diag.ProfileStore
import dtt.a800s.diag.ReportSource
import dtt.a800s.live.AndroidWifiLocks
import dtt.a800s.live.LiveWifiLock
import dtt.a800s.live.PhoneHeatMonitor
import dtt.a800s.transfer.ClipDownloadService
import dtt.a800s.transfer.ClipTransferRunner
import dtt.a800s.transfer.ClipTransfers
import dtt.a800s.transfer.MediaStoreGallery
import dtt.a800s.transfer.linkReady
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.library.ClipListCache
import dtt.a800s.ui.library.LibraryStore
import dtt.a800s.ui.library.ThumbnailCache
import dtt.a800s.ui.map.InternetMonitor
import dtt.a800s.ui.perf.AndroidPerfStore
import dtt.a800s.ui.perf.PerfStore
import dtt.a800s.ui.trips.TripsRepository
import dtt.a800s.update.AndroidAppSide
import dtt.a800s.update.FakeReleases
import dtt.a800s.update.FileUpdateStore
import dtt.a800s.update.OkHttpUpdateHttp
import dtt.a800s.update.UpdateNotifications
import dtt.a800s.update.Updates
import dtt.a800s.speedcam.CountryLists
import dtt.a800s.speedcam.NetbusRefresher
import dtt.a800s.speedcam.OkHttpNetbus
import dtt.a800s.speedcam.SpeedcamPush
import dtt.a800s.speedcam.SpeedcamStore
import dtt.a800s.speedcam.WorldSpeedcams
import dtt.a800s.voice.CarriedVoices
import dtt.a800s.voice.VoiceSource
import dtt.a800s.voice.VoiceSync
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.launch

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
            config = FakeCameraRepository.Config(
                otherClients = listOf("Pixel 8" to "phone", "Laptop browser" to "browser"),
                // A 6 s synthetic clip (ffmpeg testsrc2 + a tone, fragmented like recorderd's), so the Viewer plays.
                sampleClip = { runCatching { app.assets.open("fake/clip.mp4").use { it.readBytes() } }.getOrNull() },
            ),
        ) else null

    val repository: CameraRepository = fakeCamera ?: CoreCameraRepository(scratchDir = app.cacheDir)

    /**
     * "Choose your car's Bluetooth" (UI-6): the real Companion Device Manager in both builds, as it
     * doesn't depend on the camera (the simulated build can be run in a car). Android 10–12: none.
     */
    val carPresence: CarPresence = AndroidCarPresence(app, prefs).let { if (it.supported) it else NoCarPresence(prefs) }

    val link: CameraLink = fakeCamera?.let { SimulatedCameraLink(it, associated = listOfNotNull(pairingStore.load()?.bssid)) }
        ?: AndroidCameraLink(app) { prefs.carDevice.value }

    /** Extra progress on the link notification (a file transfer, later): [LinkProgress]. */
    val linkProgress = LinkProgress()

    val connectionManager = ConnectionManager(repository, link, pairingStore, prefs, scope, country = { phoneCountry(app) })
    val connection: CameraSession get() = connectionManager

    /** What a factory reset did, for the pairing screen that opens after it; read once. */
    val pairNote = MutableStateFlow<String?>(null)

    /** The camera's settings as last read, for every page of Settings; in memory only. */
    val cameraSettings = MutableStateFlow<dtt.a800s.camera.SettingsDoc?>(null)

    /** The languages of the camera's screen, which this app carries. */
    val screenLanguages = ScreenLanguages(repository, connection, ScreenLanguages.carried(app.assets), scope)

    /** The copy of the camera's settings on this phone, offered back after a factory reset. */
    val settingsKeeper = SettingsKeeper(repository, connection, cameraSettings, java.io.File(app.filesDir, "camera-settings"), scope, languages = screenLanguages)

    /** Keeps in mind whether the camera has route guidance on: as read after connecting, and as changed in Settings. */
    fun followRouteGuidance() {
        scope.launch {
            merge(settingsKeeper.read, cameraSettings).filterNotNull().collect { d ->
                prefs.setRouteGuidance(d.values[dtt.a800s.camera.nav.NavStatus.SETTING] == "ON")
            }
        }
    }

    /** UI-13: the camera's voice, kept in the app's language unless the owner picked one. */
    val voices: VoiceSource = CarriedVoices(app.assets)
    val voice = VoiceSync(repository, connection, prefs, voices, scope) { VoiceSync.appLanguage(app) }

    /** Speed cameras: the lists of the owner's countries on the phone (daily check), and the camera kept in step with them. */
    private val speedcamDir = java.io.File(app.filesDir, "speedcams")
    private val speedcamStore = SpeedcamStore(speedcamDir)
    private val speedcamHttp = OkHttpNetbus("DTT-A800S-app/${BuildConfig.VERSION_NAME}")
    val speedcams = WorldSpeedcams(
        NetbusRefresher(speedcamHttp, speedcamStore),
        CountryLists(speedcamHttp, java.io.File(speedcamDir, "countries"), CountryLists.base(BuildConfig.UPDATE_REPO)),
        java.io.File(speedcamDir, "world"), region = { WorldSpeedcams.region(app) }, scope,
    )
    val speedcamPush = SpeedcamPush(repository, connection, speedcams, CarriedVoices(app.assets, CarriedVoices.SPEEDCAM), speedcamStore, scope, appLanguage = { VoiceSync.appLanguage(app) })

    /** GitHub for updates and the navigation add-on; the simulated build asks a simulated one ([FakeReleases]). */
    private val updateHttp = if (simulated) FakeReleases(BuildConfig.UPDATE_REPO) else OkHttpUpdateHttp("DTT-A800S-app/${BuildConfig.VERSION_NAME}")

    /**
     * Navigation: the map packs on this phone (searched and routed on by dtt-core), the one being
     * sent to the camera, and the owner's places, which stay in this phone's files that are never backed up.
     */
    val mapPacks: dtt.a800s.camera.nav.MapPacks = dtt.a800s.core.CoreMapPacks()
    val maps = dtt.a800s.nav.MapLibrary(
        java.io.File(app.filesDir, "maps"), mapPacks,
        // A map is a large file: an hour, where the lists have three minutes.
        OkHttpNetbus("DTT-A800S-app/${BuildConfig.VERSION_NAME}", callTimeoutMin = 60), dtt.a800s.nav.MapLibrary.base(BuildConfig.UPDATE_REPO),
    )
    val mapSender = dtt.a800s.nav.MapSender(repository, connection, scope)
    /** Navigation on the camera itself: an add-on this app installs on wish. */
    val navAddon: dtt.a800s.nav.NavAddon = dtt.a800s.nav.NavAddon(
        updateHttp, BuildConfig.UPDATE_REPO, java.io.File(app.filesDir, "nav-addon"), repository, connection, scope,
        updateUnderWay = { updates.sendingToCamera },
    )
    val places = dtt.a800s.nav.PlacesStore(java.io.File(app.noBackupFilesDir, "places.json"))

    /** A place another app handed over as a `geo:` link, until Navigation took it; in memory only. */
    val navAsked = MutableStateFlow<dtt.a800s.camera.logic.GeoLink?>(null)

    val trips = TripsRepository(repository, connection, scope, fakeCamera?.data?.places ?: emptyList())

    /** The place Library shows clips near to; in memory only, never kept. */
    val pickedPlace = MutableStateFlow<dtt.a800s.ui.library.PickedPlace?>(null)

    val files = DeviceFiles(app)
    /** The Viewer's clip copies to play. */
    val playCache = dtt.a800s.ui.library.PlayCache(repository, { files.playback })

    /** Settings › System › Report a problem (docs/DIAGNOSTICS.md). */
    val reports: ReportSource = AndroidReportSource(app, repository, connectionManager, prefs, files)

    /**
     * Clip downloads (Save, Save to gallery, Share). On Android 14+ a Save runs in
     * [ClipDownloadService] and survives leaving the app; see [dtt.a800s.transfer.TransferPolicy].
     */
    private val gallery = MediaStoreGallery(app)
    val transfers = ClipTransfers(
        ClipTransferRunner(repository, { files.downloads }, gallery, gallery.folder, linkReady = { connectionManager.linkReady() }),
        sdkInt = Build.VERSION.SDK_INT,
        startService = { ClipDownloadService.start(app) },
    )

    /**
     * App and camera updates from the GitHub Releases of [BuildConfig.UPDATE_REPO] (README
     * "Updates"). The simulated build asks a simulated GitHub ([FakeReleases]) instead.
     */
    val appSide = AndroidAppSide(app)
    val updateNotifications = UpdateNotifications(app)
    private val updateDir = java.io.File(app.filesDir, "updates")
    val updates: Updates = Updates(
        http = updateHttp,
        store = FileUpdateStore(java.io.File(updateDir, "state.json")),
        dir = updateDir,
        appSide = appSide,
        repo = repository,
        session = connectionManager,
        linkProgress = linkProgress,
        clipDownloads = transfers.runner.active,
        addonBusy = navAddon.state.map { it.step != null },
        notifier = updateNotifications,
        netInfo = { AndroidAppSide.netInfo(app) },
        scope = scope,
        clock = System::currentTimeMillis,
        slug = BuildConfig.UPDATE_REPO,
    )

    /**
     * The clip list and thumbnails kept on the phone, so that Library opens at once. The list is in
     * the app's files, which are never backed up; the pictures in its cache, which Android may clear.
     */
    val library = LibraryStore(
        ClipListCache(java.io.File(app.filesDir, "library"), scope),
        ThumbnailCache(
            repository, { connection.paired.value?.cameraId }, connection.connection,
            java.io.File(app.cacheDir, "thumbs"), scope,
            // A quarter of the memory class: 48 MB is about 50 pictures, two screens and a half.
            maxMemoryBytes = minOf(48L, (app.getSystemService(ActivityManager::class.java)?.memoryClass ?: 192) / 4L) shl 20,
        ),
        repository, connection, trips, scope,
    )

    /** Performance: the garage and settings kept on the phone. */
    val perf: PerfStore = AndroidPerfStore.open(app)

    /**
     * Wi-Fi lock while live video plays (app/README.md "Wi-Fi lock for live video"). Live
     * consumers get [repository] through [dtt.a800s.live.holdingWifiForLive].
     */
    val liveWifi = LiveWifiLock(AndroidWifiLocks(app))

    /** The phone's own heat, for the live view (never the camera's). */
    val phoneHeat = PhoneHeatMonitor(app)

    /** Android 17 profiling results, private and capped (System › Diagnostics exports them). */
    val profiles: ProfileStore = ProfileStore.open(app)

    /** The phone's default network (maps only; the camera link is never the default network). */
    val internet = InternetMonitor(app)

    /**
     * A31: removes this app's duplicate CDM associations for the paired camera (older builds made
     * one per pairing attempt), keeping the one the pairing uses. Once per start, off the main thread.
     */
    fun tidyAssociations() {
        val p = pairingStore.load() ?: return
        CdmAssociations.tidy(link, p)?.let {
            pairingStore.save(it)
            connectionManager.reloadPairing()
        }
    }

    init {
        // The simulated camera forgets everything when the process dies; the phone's stored
        // pairing would then be "unknown_key". Re-introduce it, as a real camera would remember it.
        fakeCamera?.let { fake -> pairingStore.load()?.let { fake.trustClient(it.credentials) } }
    }
}
