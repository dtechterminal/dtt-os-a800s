package dtt.a800s.car

import android.content.Intent
import android.content.pm.ApplicationInfo
import android.util.Log
import androidx.car.app.AppManager
import androidx.car.app.CarAppService
import androidx.car.app.CarContext
import androidx.car.app.CarToast
import androidx.car.app.Screen
import androidx.car.app.ScreenManager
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
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.Feature
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import java.time.ZoneId

/**
 * Android Auto (UI-6, UI-8, UI-11): a templated car app in the POI category (Car App Library 1.8,
 * Car API 7+), so it may draw on the car's map surface while Google Maps keeps its own pane.
 * Status, Mark this moment, Photo, Mic and Not an event; alerts as heads-up notifications; the
 * live rear view (camera view) on the map surface, while parked or driving.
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
    val zone: ZoneId get() = ZoneId.systemDefault()

    fun toast(text: String) {
        if (text.isNotEmpty()) CarToast.makeText(carContext, text, CarToast.LENGTH_LONG).show()
    }
}

class DttCarSession : Session() {
    /**
     * The host sends the launch intent again when the app is opened from the car's launcher while
     * this session is alive. The session and its screen stack outlive leaving the app (switching
     * to Maps, the dashboard or the launcher), so without this the app reopened on whatever was
     * last shown, e.g. the camera view, with no tap on its tile (seen in the DHU). Back to Home.
     */
    override fun onNewIntent(intent: Intent) {
        Log.d("DttCar", "new intent ${intent.action} ${intent.component?.shortClassName}; back to Home")
        carContext.getCarService(ScreenManager::class.java).popToRoot()
    }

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

    /** UI-11: parked or driving. Not connected or no live feature: says why instead. */
    private fun openCameraView() {
        env.actions.blocker(CarCommand.CAMERA_VIEW)?.let { return env.toast(it) }
        screenManager.push(CarRearViewScreen(env))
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
 * UI-11 camera view (AutoLive): the live picture on the car's map surface, rear camera first,
 * while parked or driving. The stream runs only while this screen is started and the host's
 * Surface exists, and reconnects by itself ([RearViewFeed], [RearViewPolicy]).
 */
class CarRearViewScreen(private val env: CarEnv) : Screen(env.carContext) {
    private val video = CarVideoSurface(carContext)
    private val feed = RearViewFeed(env.session, env.app.repository, video.player)
    private val appManager = carContext.getCarService(AppManager::class.java)

    init {
        appManager.setSurfaceCallback(video)
        lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onDestroy(owner: LifecycleOwner) {
                appManager.setSurfaceCallback(null)
                video.release()
            }
        })
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) { feed.run(video.available) }
        }
        lifecycleScope.launch {
            feed.status.collect { s -> video.show(s.live, s.note, s.still) }
        }
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (true) {
                    delay(LATENCY_LOG_MS)
                    video.player.latency()?.let { Log.i(TAG, "rear view latency p50 ${it.p50Ms} ms, p95 ${it.p95Ms} ms, max ${it.maxMs} ms, ${it.frames} frames, ${it.dropped} dropped; ${feed.streamsStarted} streams") }
                }
            }
        }
        lifecycleScope.launch {
            // The host delays templates that refresh "too often" (seen in the DHU while driving), so
            // the card changes only with its words and at most every few seconds.
            combine(feed.status.map(RearViewFeed::describe), feed.side, env.session.connection, env.session.state) { a, b, c, d ->
                listOf(a, b, CarModel.rearCard(CarInputs(c, d, env.session.features.value, null, env.zone)))
            }
                .distinctUntilChanged()
                .conflate()
                .collect {
                    invalidate()
                    delay(MIN_REFRESH_MS)
                }
        }
    }

    override fun onGetTemplate(): Template {
        val s = env.session
        val card = CarModel.rearCard(CarInputs(s.connection.value, s.state.value, s.features.value, env.lastImpact.value, env.zone))
        return env.templates.rearView(
            RearViewFeed.describe(feed.status.value), card, feed.side.value,
            onSwitch = { feed.switchSide() },
            onMark = { lifecycleScope.launch { env.toast(env.actions.run(CarCommand.MARK)) } },
        )
    }

    private companion object {
        const val TAG = "DttLive"
        const val MIN_REFRESH_MS = 4_000L
        const val LATENCY_LOG_MS = 30_000L
    }
}
