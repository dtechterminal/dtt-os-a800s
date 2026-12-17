package dtt.a800s.car

import android.content.Intent
import android.content.pm.ApplicationInfo
import androidx.car.app.CarAppService
import androidx.car.app.CarContext
import androidx.car.app.CarToast
import androidx.car.app.Screen
import androidx.car.app.Session
import androidx.car.app.constraints.ConstraintManager
import androidx.car.app.model.Template
import androidx.car.app.validation.HostValidator
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.AppContainer
import dtt.a800s.DttApp
import dtt.a800s.R
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flatMapLatest
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.onStart
import kotlinx.coroutines.launch
import java.time.ZoneId

/**
 * Android Auto (UI-6, UI-7, UI-8): a templated IoT car app (Car App Library 1.8, Car API 7+).
 * Status, Mark this moment, Photo, Mic and Not an event while driving; alerts as heads-up
 * notifications; a parked-only camera view that shows still pictures, never video.
 * See app/README.md "Android Auto" for the board mapping, the limits and the DHU steps.
 */
class DttCarAppService : CarAppService() {
    override fun createHostValidator(): HostValidator =
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            HostValidator.ALLOW_ALL_HOSTS_VALIDATOR
        } else {
            HostValidator.Builder(applicationContext).addAllowedHosts(R.array.car_hosts_allowlist).build()
        }

    override fun onCreateSession(): Session = DttCarSession()
}

/** What the session's screens share. */
class CarEnv(val carContext: CarContext, val app: AppContainer) {
    val session = app.connection
    val actions = CarActions(app.repository, session)
    val templates = CarTemplates(CarIcons.provider(carContext))
    val lastImpact = MutableStateFlow<LastImpact?>(null)
    val speed = CarSpeedSource(carContext)
    val zone: ZoneId get() = ZoneId.systemDefault()

    fun toast(text: String) {
        if (text.isNotEmpty()) CarToast.makeText(carContext, text, CarToast.LENGTH_LONG).show()
    }
}

class DttCarSession : Session() {
    override fun onCreateScreen(intent: Intent): Screen {
        val env = CarEnv(carContext, (carContext.applicationContext as DttApp).container)
        val session = env.session
        val poster = CarAlertPoster(carContext)
        fun alert(a: CarAlert) {
            if (!poster.post(a)) env.toast(a.title)
        }

        // PLAN §6 / UI-6: the car screen coming up is itself a connect trigger. The foreground
        // service is what lets WifiNetworkSpecifier requests through from the background; the
        // CAR reason keeps the link while the session lives even if the service start is refused.
        lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onCreate(owner: LifecycleOwner) {
                session.want(Want.CAR)
                if (session.paired.value != null) CameraConnectionService.start(carContext, "android_auto_session")
            }

            override fun onDestroy(owner: LifecycleOwner) = session.release(Want.CAR)
        })

        lifecycleScope.launch {
            session.events.collect { e ->
                if (e is CameraEvent.GSensor) env.lastImpact.value = LastImpact(e.time, e.gPeak, e.clipIds, e.historyId)
                if (e is CameraEvent.NotEvent && env.lastImpact.value?.clipIds?.any { it in e.moved } == true) env.lastImpact.value = null
                CarAlertPolicy.forEvent(e, env.zone)?.let(::alert)
                CarAlertPolicy.toastFor(e)?.let(env::toast)
            }
        }
        val disconnect = DisconnectAlerter(lifecycleScope, DISCONNECT_GRACE_MS, ::alert, poster::cancel)
        lifecycleScope.launch { session.connection.collect(disconnect::onConnection) }
        lifecycleScope.launch {
            var prev = session.state.value?.sd
            session.state.collect { s ->
                val now = s?.sd
                CarAlertPolicy.forStorageState(prev, now)?.let(::alert)
                if (now != null) prev = now
            }
        }
        // The newest impact from before this session (API §5.4), for Not an event.
        lifecycleScope.launch {
            session.connection.filter { it is ConnectionState.Connected }.collect {
                if (env.lastImpact.value != null || Feature.NOT_EVENT !in session.features.value) return@collect
                val last = runCatching { env.app.repository.eventHistory(limit = 50) }.getOrNull()
                    ?.filterIsInstance<CameraEvent.GSensor>()?.lastOrNull()
                if (last != null && env.lastImpact.value == null) {
                    env.lastImpact.value = LastImpact(last.time, last.gPeak, last.clipIds, last.historyId)
                }
            }
        }

        return if (session.paired.value == null) CarPairScreen(env) else CarHomeScreen(env)
    }

    private companion object {
        /** Past the connection manager's first backoff steps (1 + 2 + 4 + 8 s). */
        const val DISCONNECT_GRACE_MS = 20_000L
    }
}

/** AutoHome (and, re-laid by the host, AutoSplitStatus): one GridTemplate refreshed in place. */
class CarHomeScreen(private val env: CarEnv) : Screen(env.carContext) {
    private var gridLimit = 0

    init {
        lifecycleScope.launch {
            combine(env.session.connection, env.session.state, env.session.features, env.lastImpact) { c, s, f, l ->
                CarModel.home(CarInputs(c, s, f, l, env.zone))
            }.distinctUntilChanged().conflate().collect {
                invalidate()
                delay(MIN_REFRESH_MS)
            }
        }
    }

    override fun onGetTemplate(): Template {
        if (gridLimit == 0) {
            // Fixed for the screen's life: the item count must not change between refreshes.
            gridLimit = runCatching {
                carContext.getCarService(ConstraintManager::class.java).getContentLimit(ConstraintManager.CONTENT_LIMIT_TYPE_GRID)
            }.getOrDefault(DEFAULT_GRID_LIMIT).coerceAtLeast(1)
        }
        val s = env.session
        val home = CarModel.home(CarInputs(s.connection.value, s.state.value, s.features.value, env.lastImpact.value, env.zone))
        return env.templates.home(home, gridLimit, ::onCommand)
    }

    private fun onCommand(cmd: CarCommand) {
        when (cmd) {
            CarCommand.CAMERA_VIEW -> openCameraView()
            CarCommand.NOT_EVENT -> {
                env.actions.blocker(cmd)?.let { return env.toast(it) }
                val last = env.lastImpact.value ?: return env.toast("No recent impact")
                screenManager.push(CarNotEventScreen(env, last))
            }
            CarCommand.NONE -> Unit
            else -> lifecycleScope.launch { env.toast(env.actions.run(cmd)) }
        }
    }

    /** Runs only via ParkedOnlyOnClickListener, i.e. the host says the car is parked. */
    private fun openCameraView() {
        env.actions.blocker(CarCommand.CAMERA_VIEW)?.let { return env.toast(it) }
        val screen = CarCameraViewScreen(env)
        screenManager.push(screen)
        if (!env.speed.permitted()) {
            // Opens the permission dialog on the phone; the host only allows it while parked.
            carContext.requestPermissions(listOf(CarSpeedSource.CAR_SPEED)) { _, _ -> screen.restartSpeed() }
        }
    }

    private companion object {
        const val DEFAULT_GRID_LIMIT = 6
        const val MIN_REFRESH_MS = 1_000L
    }
}

/** No camera paired: say so and point to the phone. Moves on to Home once pairing is done there. */
class CarPairScreen(private val env: CarEnv) : Screen(env.carContext) {
    init {
        lifecycleScope.launch {
            env.session.paired.first { it != null }
            val home = CarHomeScreen(env)
            screenManager.push(home)
            screenManager.remove(this@CarPairScreen)
            CameraConnectionService.start(carContext, "android_auto_session")
        }
    }

    override fun onGetTemplate(): Template = env.templates.pairOnPhone(again = false) { env.session.reloadPairing() }
}

/** UI-8 Not an event, with a confirmation. */
class CarNotEventScreen(private val env: CarEnv, private val last: LastImpact) : Screen(env.carContext) {
    override fun onGetTemplate(): Template = env.templates.notEventConfirm(
        last, env.zone,
        onConfirm = {
            lifecycleScope.launch {
                env.toast(env.actions.notAnEvent(last))
                screenManager.pop()
            }
        },
        onKeep = { screenManager.pop() },
    )
}

/**
 * UI-7 camera view (AutoLive): opened only while parked (host-enforced), shows a still picture
 * only while [ParkedGate] is OPEN, and closes itself when the car moves. Stills follow API §6:
 * every `Dtt-Refresh-S` (2–5 s), only while this screen is visible.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class CarCameraViewScreen(private val env: CarEnv) : Screen(env.carContext) {
    private val gate = ParkedGate()
    private val speedEpoch = MutableStateFlow(0)
    private val side = MutableStateFlow(CameraSide.FRONT)
    private var state = GateState.WAITING
    private var image: androidx.car.app.model.CarIcon? = null
    private var detail: String? = null

    init {
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                val speed = speedEpoch.flatMapLatest { env.speed.readings().map<SpeedReading, SpeedReading?> { it }.onStart { emit(null) } }
                combine(speed, env.session.state) { r, s -> gate.evaluate(r, s) }
                    .distinctUntilChanged()
                    .combine(side) { g, sd -> g to sd }
                    .collectLatest { (g, sd) ->
                        state = g
                        if (g != GateState.OPEN) {
                            image = null // fail closed: drop the picture before anything else
                            detail = null
                            invalidate()
                            if (g == GateState.MOVING) close()
                            return@collectLatest
                        }
                        stills(sd)
                    }
            }
        }
    }

    fun restartSpeed() {
        speedEpoch.value++
    }

    private fun close() {
        env.toast("Camera view closed: the car is moving")
        if (screenManager.top === this) screenManager.pop() else screenManager.remove(this)
    }

    private suspend fun stills(sd: CameraSide) {
        var etag: String? = null
        while (true) {
            val wait = try {
                when (val st = env.app.repository.still(sd, StillSize.SMALL, etag)) {
                    is Still.Frame -> {
                        etag = st.etag
                        image = CarIcons.still(st.jpeg)
                        detail = null
                        invalidate()
                        st.refreshS
                    }
                    is Still.NotModified -> st.refreshS
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: CameraApiException) {
                image = null
                detail = when (e.code) {
                    ErrorCodes.CAMERA_UNAVAILABLE -> "No signal from this camera"
                    ErrorCodes.HEAT -> "Too hot for pictures"
                    ErrorCodes.NOT_SUPPORTED -> CarModel.NOT_AVAILABLE
                    else -> CarModel.NOT_CONNECTED
                }
                invalidate()
                5
            } catch (_: Exception) {
                image = null
                detail = CarModel.NOT_CONNECTED
                invalidate()
                5
            }
            delay(wait.coerceIn(2, 5) * 1_000L)
        }
    }

    override fun onGetTemplate(): Template {
        val g = state
        return env.templates.cameraView(
            g, side.value, if (g == GateState.OPEN) image else null, detail,
            onSwitch = { side.value = if (side.value == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT },
            onMark = { lifecycleScope.launch { env.toast(env.actions.run(CarCommand.MARK)) } },
        )
    }
}
