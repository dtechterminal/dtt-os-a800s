package dtt.a800s.car

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ApplicationInfo
import androidx.car.app.AppManager
import androidx.car.app.CarAppService
import androidx.car.app.CarContext
import androidx.car.app.CarToast
import androidx.car.app.Screen
import androidx.car.app.Session
import androidx.car.app.model.Template
import androidx.car.app.validation.HostValidator
import androidx.core.content.ContextCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.R
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

/**
 * "A800S live" (package dtt.a800s.live, UI-11): a templated car app in the POI category (Car App
 * Library 1.8, Car API 7+) that opens straight into the live rear view on the car's map surface,
 * full screen with small overlay buttons, parked or driving. Google Maps keeps its own pane.
 * The picture comes from the full app (dtt.a800s) over [LiveWire]; "A800S rear", that app's
 * media source, is the other Android Auto entry. See app/README.md "Android Auto".
 */
class LiveCarAppService : CarAppService() {
    override fun createHostValidator(): HostValidator =
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            HostValidator.ALLOW_ALL_HOSTS_VALIDATOR
        } else {
            HostValidator.Builder(applicationContext).addAllowedHosts(R.array.car_hosts_allowlist).build()
        }

    override fun onCreateSession(): Session = LiveCarSession()
}

class LiveCarSession : Session() {
    override fun onNewIntent(intent: Intent) {
        AppLog.d(TAG, "new intent ${intent.action}")
    }

    override fun onCreateScreen(intent: Intent): Screen {
        val remote = RemoteLiveView(carContext)
        val poster = CarAlertPoster(carContext)
        fun toast(text: String) {
            if (text.isNotEmpty()) CarToast.makeText(carContext, text, CarToast.LENGTH_LONG).show()
        }
        lifecycleScope.launch { remote.language.collect { poster.createChannel() } }
        // The session pipe holds the camera link in the full app while this session lives (as
        // the in-process car app did) and brings its alerts.
        lifecycleScope.launch {
            remote.session { r ->
                when (r) {
                    is LiveWire.Rec.Alert -> if (!poster.post(r.alert)) toast(r.alert.title)
                    is LiveWire.Rec.Cancel -> poster.cancel(r.kind)
                    is LiveWire.Rec.Toast -> toast(r.text)
                    else -> Unit
                }
            }
        }
        return CarRearViewScreen(carContext, remote, CarTemplates(CarIcons.provider(carContext)), ::toast)
    }

    private companion object {
        const val TAG = "DttCar"
    }
}

/**
 * The live view (UI-11): video on the map surface, full screen by default with overlay buttons
 * (exit full screen, other camera, Lock clip); the normal view with the pane is one tap away.
 */
class CarRearViewScreen(
    carContext: CarContext,
    private val remote: RemoteLiveView,
    private val templates: CarTemplates,
    private val toast: (String) -> Unit,
) : Screen(carContext) {
    private val video = CarVideoSurface(carContext)
    private val appManager = carContext.getCarService(AppManager::class.java)
    private val fullScreen = FullScreenToggle(initial = true, clock = android.os.SystemClock::uptimeMillis)

    init {
        appManager.setSurfaceCallback(video)
        // Debug builds only: `adb shell am broadcast -a dtt.a800s.live.TEST_PATTERN --ei fps 60`
        // (fps 0 ends it) puts a frame-rate test pattern in place of the video. Never in release.
        val testReceiver = if (carContext.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    val fps = intent.getIntExtra("fps", 60).coerceIn(0, 120)
                    AppLog.i(TAG, "test pattern $fps fps")
                    video.testPattern(fps)
                }
            }.also {
                ContextCompat.registerReceiver(carContext, it, IntentFilter(ACTION_TEST_PATTERN), ContextCompat.RECEIVER_EXPORTED)
            }
        } else {
            null
        }
        lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onDestroy(owner: LifecycleOwner) {
                testReceiver?.let { carContext.unregisterReceiver(it) }
                appManager.setSurfaceCallback(null)
                video.release()
            }
        })
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) { remote.run(video.available, video.player) }
        }
        lifecycleScope.launch {
            remote.status.collect { s -> video.show(s.live, s.note, s.still) }
        }
        lifecycleScope.launch {
            // The overlay: the full app's camera state, and the clock once a minute (on the minute).
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                remote.overlay.collectLatest { o ->
                    while (true) {
                        video.overlay(CarOverlay.text(o, java.time.LocalDateTime.now()))
                        delay(60_000L - System.currentTimeMillis() % 60_000L)
                    }
                }
            }
        }
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (true) {
                    delay(LATENCY_LOG_MS)
                    video.player.latency()?.let { AppLog.i(TAG, "rear view latency p50 ${it.p50Ms} ms, p95 ${it.p95Ms} ms, max ${it.maxMs} ms, ${it.frames} frames, ${it.dropped} dropped") }
                }
            }
        }
        video.onTap = {
            if (fullScreen.onSurfaceTap()) invalidate()
        }
        lifecycleScope.launch {
            fullScreen.on.collect { video.fullScreen = it }
        }
        lifecycleScope.launch {
            // The host delays templates that refresh "too often" (seen in the DHU while driving), so
            // the card changes only with its words and at most every few seconds.
            combine(remote.status, remote.side, remote.line, remote.language) { a, b, c, d -> listOf(RearViewFeed.describe(a), b, c, d) }
                .distinctUntilChanged()
                .conflate()
                .collect {
                    invalidate()
                    delay(MIN_REFRESH_MS)
                }
        }
    }

    override fun onGetTemplate(): Template = templates.rearView(
        RearViewCard(RearViewFeed.describe(remote.status.value), remote.line.value, remote.side.value, fullScreen.on.value),
        onSwitch = {
            fullScreen.onButton()
            remote.switchSide()
        },
        onMark = {
            fullScreen.onButton()
            lifecycleScope.launch { toast(remote.mark()) }
        },
        onFullScreen = { on ->
            // A user action: refresh at once (same template type, so a refresh, not a step).
            fullScreen.set(on)
            invalidate()
        },
    )

    private companion object {
        const val TAG = "DttLive"
        const val ACTION_TEST_PATTERN = "dtt.a800s.live.TEST_PATTERN"
        const val MIN_REFRESH_MS = 4_000L
        const val LATENCY_LOG_MS = 30_000L
    }
}
