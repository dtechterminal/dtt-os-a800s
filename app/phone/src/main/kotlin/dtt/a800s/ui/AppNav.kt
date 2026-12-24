package dtt.a800s.ui

import androidx.navigationevent.compose.LocalNavigationEventDispatcherOwner
import androidx.navigationevent.NavigationEventTransitionState
import androidx.compose.runtime.remember
import androidx.lifecycle.Lifecycle
import dtt.a800s.ui.haptics.HapticChanges
import dtt.a800s.ui.haptics.linkHaptic
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.haptics.HapticEvent
import android.os.Build
import android.os.SystemClock
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.material3.MaterialTheme
import androidx.compose.foundation.background
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavKey
import androidx.navigation3.runtime.entryProvider
import androidx.navigation3.runtime.rememberDecoratedNavEntries
import androidx.navigation3.runtime.rememberNavBackStack
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import dtt.a800s.AppContainer
import dtt.a800s.live.holdingWifiForLive
import dtt.a800s.camera.ClipCategory
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.ui.common.LocalOfflineActions
import dtt.a800s.ui.common.OfflineActions
import dtt.a800s.ui.health.HealthScreen
import dtt.a800s.ui.home.HomeNav
import dtt.a800s.ui.home.HomeScreen
import dtt.a800s.ui.home.HomeViewModel
import dtt.a800s.ui.library.LibraryScreen
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.PlacePickScreen
import dtt.a800s.ui.library.PlacePickViewModel
import dtt.a800s.ui.library.ViewerScreen
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.live.LiveScreen
import dtt.a800s.ui.live.LiveViewModel
import dtt.a800s.ui.pair.PairScreen
import dtt.a800s.ui.perf.GarageScreen
import dtt.a800s.ui.perf.GarageViewModel
import dtt.a800s.ui.perf.PerfHistoryScreen
import dtt.a800s.ui.perf.PerfHistoryViewModel
import dtt.a800s.ui.perf.PerfLapsScreen
import dtt.a800s.ui.perf.PerfLapsViewModel
import dtt.a800s.ui.perf.PerfNav
import dtt.a800s.ui.perf.PerfResultScreen
import dtt.a800s.ui.perf.PerfResultViewModel
import dtt.a800s.ui.perf.PerfTestsScreen
import dtt.a800s.ui.perf.PerfTestsViewModel
import dtt.a800s.ui.perf.PerformanceScreen
import dtt.a800s.ui.perf.PerformanceViewModel
import dtt.a800s.ui.pair.PairingViewModel
import dtt.a800s.ui.settings.CameraVoiceScreen
import dtt.a800s.ui.settings.CameraVoiceViewModel
import dtt.a800s.ui.settings.CardSpaceScreen
import dtt.a800s.ui.settings.CardSpaceViewModel
import dtt.a800s.ui.settings.LicencesScreen
import dtt.a800s.ui.settings.SpeedcamCountriesScreen
import dtt.a800s.ui.settings.SpeedcamCountriesViewModel
import dtt.a800s.ui.settings.RestoreOffer
import dtt.a800s.ui.settings.StartPictureScreen
import dtt.a800s.ui.settings.StartPictureViewModel
import dtt.a800s.ui.settings.SpeedcamsViewModel
import dtt.a800s.ui.settings.PairedPhonesScreen
import dtt.a800s.ui.settings.PairedPhonesViewModel
import dtt.a800s.ui.nav.MapPacksScreen
import dtt.a800s.ui.nav.MapPacksViewModel
import dtt.a800s.ui.nav.NavScreen
import dtt.a800s.ui.nav.NavViewModel
import dtt.a800s.ui.settings.SettingsNav
import dtt.a800s.ui.settings.SettingsPage
import dtt.a800s.ui.settings.SettingsPageScreen
import dtt.a800s.ui.settings.SettingsScreen
import dtt.a800s.ui.settings.SettingsViewModel
import dtt.a800s.ui.system.DiagnosticsSection
import dtt.a800s.ui.system.ReportScreen
import dtt.a800s.ui.system.ReportViewModel
import dtt.a800s.ui.system.SystemScreen
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.getAndUpdate
import dtt.a800s.ui.trips.TripScreen
import dtt.a800s.ui.trips.TripViewModel
import dtt.a800s.ui.trips.TripsScreen
import dtt.a800s.ui.trips.TripsViewModel
import dtt.a800s.ui.update.UpdateScreen
import dtt.a800s.ui.update.UpdateViewModel
import kotlinx.serialization.Serializable

/** Hub navigation (no tab bar): Home is the root; every other screen sits one or two levels below. */
object Routes {
    @Serializable data object Home : NavKey
    @Serializable data object Live : NavKey
    @Serializable data class Library(val category: String? = null) : NavKey
    /** Picks a place on the map; Library then shows the clips recorded near it. */
    @Serializable data object PlacePick : NavKey
    /** One clip; [atS]: open it playing from this point (a Performance result's run, the Library timeline's line; seconds into the clip). */
    @Serializable data class Viewer(val clipId: String, val atS: Double? = null) : NavKey
    @Serializable data object Trips : NavKey
    /** One trip, by its start in Unix seconds (trips are recomputed from the GPS logs). */
    @Serializable data class Trip(val startS: Long) : NavKey
    @Serializable data object Health : NavKey
    @Serializable data object Settings : NavKey
    /** One page of Settings. */
    @Serializable data class SettingsPart(val page: SettingsPage) : NavKey
    @Serializable data object System : NavKey
    @Serializable data object Report : NavKey
    @Serializable data object Update : NavKey
    @Serializable data object Pair : NavKey
    @Serializable data object PairedPhones : NavKey
    @Serializable data object CameraVoice : NavKey
    @Serializable data object Licences : NavKey
    @Serializable data object SpeedcamCountries : NavKey
    @Serializable data object CardSpace : NavKey
    @Serializable data object StartPicture : NavKey
    @Serializable data object Navigate : NavKey
    @Serializable data object MapPacks : NavKey
    @Serializable data object Performance : NavKey
    @Serializable data object PerfTests : NavKey
    @Serializable data object PerfLaps : NavKey
    @Serializable data object PerfHistory : NavKey
    @Serializable data class PerfResult(val id: String) : NavKey
    @Serializable data object Garage : NavKey
}

/**
 * @param onTop the screen on top changed (the activity turns Handoff on for Live and the Viewer).
 * @param handoff a screen handed off from another device (Android 17), consumed once opened.
 */
@Composable
fun AppNav(
    c: AppContainer,
    onTop: (NavKey?) -> Unit = {},
    handoff: MutableStateFlow<HandoffTarget?> = remember { MutableStateFlow(null) },
    openUpdate: MutableStateFlow<Boolean> = remember { MutableStateFlow(false) },
) {
    val session = c.connection
    val connection by session.connection.collectAsStateWithLifecycle()
    val backStack = rememberNavBackStack(if (connection is ConnectionState.NotPaired) Routes.Pair else Routes.Home)
    LaunchedEffect(backStack.lastOrNull()) { onTop(backStack.lastOrNull()) }
    val handed by handoff.collectAsStateWithLifecycle()
    LaunchedEffect(handed) {
        val t = handed ?: return@LaunchedEffect
        handoff.value = null
        when (Handoff.screen(t, session.paired.value != null)) {
            // Not paired: the pairing screen is already there (the effect below keeps it).
            Handoff.Screen.PAIR -> Unit
            Handoff.Screen.LIVE -> { backStack.clear(); backStack.add(Routes.Home); backStack.add(Routes.Live) }
            Handoff.Screen.VIEWER -> {
                backStack.clear()
                backStack.add(Routes.Home)
                backStack.add(Routes.Viewer((t as HandoffTarget.Clip).clipId))
            }
        }
    }

    // An update notification: Settings › Software update on top of what is there.
    val updateAsked by openUpdate.collectAsStateWithLifecycle()
    LaunchedEffect(updateAsked) {
        if (!updateAsked) return@LaunchedEffect
        openUpdate.value = false
        if (backStack.lastOrNull() != Routes.Update) backStack.add(Routes.Update)
    }

    // A place from another app: Navigation on top; the screen takes the place itself.
    val navAsked by c.navAsked.collectAsStateWithLifecycle()
    LaunchedEffect(navAsked, connection is ConnectionState.NotPaired) {
        if (navAsked == null) return@LaunchedEffect
        if (connection is ConnectionState.NotPaired) c.navAsked.value = null
        else if (backStack.lastOrNull() != Routes.Navigate) {
            backStack.removeAll { it == Routes.Navigate }
            backStack.add(Routes.Navigate)
        }
    }

    // Forgetting the camera returns to pairing from anywhere.
    LaunchedEffect(connection is ConnectionState.NotPaired) {
        // The next camera's settings are its own.
        if (connection is ConnectionState.NotPaired) c.cameraSettings.value = null
        if (connection is ConnectionState.NotPaired && backStack.lastOrNull() != Routes.Pair) {
            backStack.clear()
            backStack.add(Routes.Pair)
        }
    }
    val haptics = rememberHaptics()
    val backHaptics = remember { BackGestureHaptics() }
    val backOwner = LocalNavigationEventDispatcherOwner.current
    val dispatcher = backOwner?.navigationEventDispatcher
    LaunchedEffect(dispatcher) {
        dispatcher?.transitionState?.collect { s ->
            when (s) {
                is NavigationEventTransitionState.InProgress ->
                    backHaptics.onProgress(s.latestEvent.progress, SystemClock.uptimeMillis())?.let(haptics::perform)
                NavigationEventTransitionState.Idle -> backHaptics.onIdle()
            }
        }
    }
    fun pop() { if (backStack.size > 1) backStack.removeAt(backStack.lastIndex) }
    // The link came or went while the user looks at the app. Pairing has its own outcome.
    HapticChanges(session.connection, during = Lifecycle.State.RESUMED) { before, now ->
        linkHaptic(before, now).takeIf { backStack.lastOrNull() != Routes.Pair }
    }
    // Taps that navigate buzz here, once for every screen, also when the tapped component already
    // did ([Haptics]); the back gesture has its own haptics ([BackGestureHaptics]), so it
    // pops without one, and so does a screen that closes by itself.
    fun go(k: NavKey) {
        // The second tap of a double tap: the screen is open already.
        if (backStack.lastOrNull() == k) return
        haptics.perform(HapticEvent.Press)
        backStack.add(k)
    }
    fun back() { haptics.perform(HapticEvent.Press); pop() }

    fun settingsVm() =
        SettingsViewModel(c.repository, session, c.prefs, c.pairingStore, c.link, c.carPresence, c.pairNote, c.library::forget, c.cameraSettings, c.screenLanguages)
    val settingsNav = SettingsNav(
        back = ::back, page = { go(Routes.SettingsPart(it)) }, system = { go(Routes.System) }, update = { go(Routes.Update) }, health = { go(Routes.Health) },
        phones = { go(Routes.PairedPhones) }, voice = { go(Routes.CameraVoice) }, licences = { go(Routes.Licences) },
        speedcamCountries = { go(Routes.SpeedcamCountries) },
        cardSpace = { go(Routes.CardSpace) }, startPicture = { go(Routes.StartPicture) }, maps = { go(Routes.MapPacks) }, addon = c.navAddon,
    )

    val screens = entryProvider<NavKey> {
        entry<Routes.Home> {
            val vm = viewModel { HomeViewModel(session, c.repository.holdingWifiForLive(c.liveWifi, "home picture"), c.updates, c.trips, SystemClock::elapsedRealtime, thumbs = c.library.thumbs, quiet = c.library::quiet, routeGuidance = c.prefs.routeGuidance) }
            HomeScreen(
                vm,
                HomeNav(
                    live = { go(Routes.Live) },
                    library = { cat -> go(Routes.Library(cat?.wire)) },
                    viewer = { go(Routes.Viewer(it)) },
                    trips = { go(Routes.Trips) },
                    performance = { go(Routes.Performance) },
                    navigate = { go(Routes.Navigate) },
                    health = { go(Routes.Health) },
                    settings = { go(Routes.Settings) },
                    update = { go(Routes.Update) },
                    pair = { go(Routes.Pair) },
                ),
            )
        }
        entry<Routes.Live> {
            LiveScreen(viewModel { LiveViewModel(session, c.repository.holdingWifiForLive(c.liveWifi, "phone live"), c.phoneHeat.readings(), c.library.thumbs::trimMemory) }, ::back)
        }
        entry<Routes.Library> { k ->
            val vm = viewModel { LibraryViewModel(k.category?.let(ClipCategory::fromWire), c.repository, session, c.trips, c.files, c.library.clips, transfers = c.transfers, thumbs = c.library.thumbs, prefs = c.prefs, picked = c.pickedPlace) }
            LibraryScreen(vm, c.files, ::back, onPlace = { go(Routes.PlacePick) }) { id, atS -> go(Routes.Viewer(id, atS)) }
        }
        entry<Routes.PlacePick> {
            PlacePickScreen(viewModel { PlacePickViewModel(c.trips, session, c.library.clips, c.pickedPlace) }, ::back)
        }
        entry<Routes.Viewer> { k ->
            val vm = viewModel {
                ViewerViewModel(k.clipId, c.repository, session, c.files, c.trips, transfers = c.transfers, player = c.playCache, atS = k.atS, library = c.library)
            }
            ViewerScreen(vm, c.files, ::back) { go(Routes.Trip(it)) }
        }
        entry<Routes.Trips> {
            TripsScreen(viewModel { TripsViewModel(c.trips, session) }, ::back) { go(Routes.Trip(it.start.epochSecond)) }
        }
        entry<Routes.Trip> { k ->
            TripScreen(viewModel { TripViewModel(k.startS, c.trips, session) }, ::back)
        }
        entry<Routes.Health> { HealthScreen(session, ::back) }
        entry<Routes.Navigate> {
            NavScreen(viewModel { NavViewModel(c.repository, session, c.maps, c.mapPacks, c.places) }, c.navAddon, c.navAsked, ::back, onSwitch = { go(Routes.SettingsPart(SettingsPage.NAVIGATION)) }) { go(Routes.MapPacks) }
        }
        entry<Routes.MapPacks> { MapPacksScreen(viewModel { MapPacksViewModel(c.repository, session, c.maps, c.mapSender) }, c.navAddon, ::back) }
        entry<Routes.Performance> {
            PerformanceScreen(
                viewModel { PerformanceViewModel(session, c.repository, c.perf) },
                PerfNav(
                    back = ::back, tests = { go(Routes.PerfTests) }, laps = { go(Routes.PerfLaps) },
                    history = { go(Routes.PerfHistory) }, garage = { go(Routes.Garage) }, result = { go(Routes.PerfResult(it)) },
                ),
            )
        }
        entry<Routes.PerfTests> { PerfTestsScreen(viewModel { PerfTestsViewModel(session, c.repository, c.perf) }, ::back, onChosen = ::pop) }
        entry<Routes.PerfLaps> { PerfLapsScreen(viewModel { PerfLapsViewModel(session, c.repository, c.perf) }, ::back) }
        entry<Routes.PerfHistory> {
            PerfHistoryScreen(viewModel { PerfHistoryViewModel(c.repository, session, c.perf) }, ::back) { go(Routes.PerfResult(it)) }
        }
        entry<Routes.PerfResult> { k ->
            val vm = viewModel { PerfResultViewModel(k.id, c.repository, session, c.perf, c.files.perf) }
            PerfResultScreen(vm, c.files, ::back, onDeleted = ::pop) { id, atS -> go(Routes.Viewer(id, atS)) }
        }
        entry<Routes.Garage> { GarageScreen(viewModel { GarageViewModel(c.perf) }, ::back) }
        entry<Routes.Settings> {
            SettingsScreen(viewModel { settingsVm() }, settingsNav)
        }
        entry<Routes.SettingsPart> { k ->
            val cams = if (k.page == SettingsPage.SPEEDCAMS) viewModel { SpeedcamsViewModel(c.speedcams, c.speedcamPush) } else null
            SettingsPageScreen(k.page, viewModel { settingsVm() }, cams, settingsNav)
        }
        entry<Routes.Licences> { LicencesScreen(c.speedcams.netbus, ::back) }
        entry<Routes.SpeedcamCountries> { SpeedcamCountriesScreen(viewModel { SpeedcamCountriesViewModel(c.speedcams) }, ::back) }
        entry<Routes.CameraVoice> {
            CameraVoiceScreen(viewModel { CameraVoiceViewModel(c.voice, c.voices, c.prefs, session) }, ::back)
        }
        entry<Routes.CardSpace> {
            CardSpaceScreen(viewModel { settingsVm() }, viewModel { CardSpaceViewModel(c.repository, session) }, ::back)
        }
        entry<Routes.StartPicture> {
            StartPictureScreen(viewModel { StartPictureViewModel(c.repository, session, c.settingsKeeper) }, ::back)
        }
        entry<Routes.PairedPhones> {
            PairedPhonesScreen(viewModel { PairedPhonesViewModel(c.repository, session, c.pairingStore) }, ::back)
        }
        entry<Routes.System> {
            SystemScreen(c.fakeCamera, c.link as? SimulatedCameraLink, c.link.keepsOtherWifi, ::back) {
                DiagnosticsSection(c.profiles, c.files) { go(Routes.Report) }
            }
        }
        entry<Routes.Report> {
            ReportScreen(viewModel { ReportViewModel(c.reports) }, ::back)
        }
        entry<Routes.Update> {
            UpdateScreen(viewModel { UpdateViewModel(c.updates, session, c.appSide.targets()) }, ::back)
        }
        entry<Routes.Pair> {
            val vm = viewModel { PairingViewModel(c.repository, c.link, c.pairingStore, session, clientName(), startNote = c.pairNote.getAndUpdate { null }) }
            PairScreen(vm, vm.associationUi, c.fakeCamera) {
                backStack.clear()
                backStack.add(Routes.Home)
            }
        }
    }
    val scope = rememberCoroutineScope()
    val motion = remember { ScreenMotion<NavKey>(scope) }
    val screenOf by rememberUpdatedState(screens)
    val backHandling = remember {
        BackHandling(
            motion,
            close = { key ->
                val top = backStack.size > 1 && screenOf(backStack.last()).contentKey == key
                if (top) pop()
                top
            },
            onButton = ::pop,
            onLetGo = { backHaptics.onPop(SystemClock.uptimeMillis())?.let(haptics::perform) },
        )
    }
    DisposableEffect(dispatcher) {
        dispatcher?.addHandler(backHandling)
        onDispose { backHandling.remove() }
    }
    val canGoBack = backStack.size > 1
    SideEffect { backHandling.isBackEnabled = canGoBack }
    val offline = remember(session) { OfflineActions(pair = { go(Routes.Pair) }, reconnect = session::reconnect) }
    val entries = rememberDecoratedNavEntries(
        backStack = backStack,
        entryDecorators = listOf(rememberSaveableStateHolderNavEntryDecorator(), rememberViewModelStoreNavEntryDecorator()),
        entryProvider = screens,
    )
    CompositionLocalProvider(LocalOfflineActions provides offline) {
        // The background: what shows beside the screens while they are smaller.
        ScreenStack(entries, motion, Modifier.background(MaterialTheme.colorScheme.surfaceContainerLowest))
        if (backStack.lastOrNull() != Routes.Pair) RestoreOffer(c.settingsKeeper)
    }
}

/** Shown in the camera's client list (API §3.3, 1–64 bytes). */
private fun clientName(): String = "${Build.MANUFACTURER} ${Build.MODEL}".trim().take(48).ifEmpty { "Android phone" }
