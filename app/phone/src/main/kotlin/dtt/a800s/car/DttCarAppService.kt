package dtt.a800s.car

import android.content.Intent
import android.content.pm.ApplicationInfo
import androidx.car.app.CarAppService
import androidx.car.app.CarContext
import androidx.car.app.CarToast
import androidx.car.app.Screen
import androidx.car.app.Session
import androidx.car.app.AppManager
import androidx.car.app.model.Action
import androidx.car.app.model.Alert
import androidx.car.app.model.CarColor
import androidx.car.app.model.CarIcon
import androidx.car.app.model.CarText
import androidx.car.app.model.GridItem
import androidx.car.app.model.GridTemplate
import androidx.car.app.model.Header
import androidx.car.app.model.ItemList
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.Template
import androidx.car.app.validation.HostValidator
import androidx.core.graphics.drawable.IconCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import dtt.a800s.DttApp
import dtt.a800s.R
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.RecordingState
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.home.KnownSettings
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Android Auto (UI-7): status, actions and alerts while driving; the camera view only when parked.
 * Templated IoT car app (Car App Library 1.8). Untested on a head unit: needs Android Auto with a
 * car or the Desktop Head Unit.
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

class DttCarSession : Session() {
    override fun onCreateScreen(intent: Intent): Screen {
        val container = (carContext.applicationContext as DttApp).container
        lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onCreate(owner: LifecycleOwner) = container.connection.want(Want.CAR)
            override fun onDestroy(owner: LifecycleOwner) = container.connection.release(Want.CAR)
        })
        lifecycleScope.launch {
            container.connection.events.collect { e -> alert(e) }
        }
        return StatusScreen(carContext)
    }

    /** Impacts and heat steps arrive as alerts (AutoAlert board). */
    private fun alert(e: CameraEvent) {
        val (title, text) = when (e) {
            is CameraEvent.GSensor -> "Impact saved · ${Format.g(e.gPeak)}" to "The ${Format.time(e.time)} clip is locked, front and rear. Review it on your phone once parked."
            is CameraEvent.MomentMarked -> {
                CarToast.makeText(carContext, "Clip locked", CarToast.LENGTH_SHORT).show()
                return
            }
            is CameraEvent.Heat -> if (e.step >= 2) "Camera is hot" to "Step ${e.step}: the camera is cutting back to protect itself." else return
            else -> return
        }
        if (carContext.carAppApiLevel >= 5) {
            val ok = Action.Builder().setTitle("OK").setOnClickListener { carContext.getCarService(AppManager::class.java).dismissAlert(ALERT_ID) }.build()
            val alert = Alert.Builder(ALERT_ID, CarText.create(title), 10_000).setSubtitle(CarText.create(text)).addAction(ok).build()
            carContext.getCarService(AppManager::class.java).showAlert(alert)
        } else {
            CarToast.makeText(carContext, title, CarToast.LENGTH_LONG).show()
        }
    }

    private companion object {
        const val ALERT_ID = 1
    }
}

/** AutoHome board: state, storage, heat, and large actions (Lock clip, Photo, Mic, Camera view when parked). */
class StatusScreen(carContext: CarContext) : Screen(carContext) {
    private val container = (carContext.applicationContext as DttApp).container
    private var mic = true

    init {
        lifecycleScope.launch {
            combine(container.connection.connection, container.connection.state) { c, s -> c to s }.collect {
                mic = it.second?.recording?.audio ?: mic
                invalidate()
            }
        }
    }

    private fun icon(res: Int) = CarIcon.Builder(IconCompat.createWithResource(carContext, res)).build()

    override fun onGetTemplate(): Template {
        val c = container.connection.connection.value
        val s: CameraState? = container.connection.state.value
        val connected = c is ConnectionState.Connected
        val header = when {
            connected && s?.recording?.state == RecordingState.RECORDING -> "A800S · Recording · connected"
            connected -> "A800S · Not recording · connected"
            c is ConnectionState.Connecting -> "A800S · Connecting…"
            c is ConnectionState.NotPaired -> "A800S · Pair on your phone first"
            else -> "A800S · Not connected"
        }
        val items = ItemList.Builder()
        items.addItem(
            GridItem.Builder().setTitle("Lock clip").setText("Mark this moment").setImage(icon(R.drawable.ic_lock))
                .setOnClickListener { act { container.repository.markMoment() } }.build(),
        )
        items.addItem(
            GridItem.Builder().setTitle("Photo").setImage(icon(R.drawable.ic_photo))
                .setOnClickListener { act { container.repository.action(CameraAction.PHOTO) } }.build(),
        )
        items.addItem(
            GridItem.Builder().setTitle("Mic").setText(if (mic) "On" else "Muted").setImage(icon(if (mic) R.drawable.ic_mic else R.drawable.ic_mic_off))
                .setOnClickListener { act { container.repository.updateSettings(mapOf(KnownSettings.AUDIO to (!mic).toString())) } }.build(),
        )
        items.addItem(
            GridItem.Builder().setTitle("Camera view").setText("When parked").setImage(icon(R.drawable.ic_videocam))
                .setOnClickListener { screenManager.push(ParkedCameraScreen(carContext)) }.build(),
        )
        s?.sd?.let { sd ->
            val used = 100 - (sd.freeBytes * 100 / sd.totalBytes.coerceAtLeast(1)).toInt()
            items.addItem(GridItem.Builder().setTitle("Storage $used%").setText(if (sd.loopOk) "Loop recording" else "Card full").setImage(icon(R.drawable.ic_storage)).build())
        }
        s?.thermal?.let { t ->
            items.addItem(GridItem.Builder().setTitle("Heat ${Format.degrees(t.batteryC)}").setText(t.stepName.replaceFirstChar(Char::uppercase)).setImage(icon(R.drawable.ic_heat)).build())
        }
        return GridTemplate.Builder()
            .setHeader(Header.Builder().setTitle(header).setStartHeaderAction(Action.APP_ICON).build())
            .setSingleList(items.build()).build()
    }

    private fun act(block: suspend () -> Unit) {
        lifecycleScope.launch {
            val ok = runCatching { block() }.isSuccess
            CarToast.makeText(carContext, if (ok) "Done" else "Not connected", CarToast.LENGTH_SHORT).show()
        }
    }
}

/**
 * STUB (UI-7): the camera view is parked-only. Templated IoT apps have no video surface, and this
 * build cannot read the car's parked state yet (`CarHardwareManager` speed/gear needs the car
 * permissions and a head unit to test). Until both exist, the screen refuses, which is the safe
 * default: no picture unless the car is known to be parked.
 */
class ParkedCameraScreen(carContext: CarContext) : Screen(carContext) {
    /** Null = unknown. A real implementation reads `CarHardwareManager` (speed 0, gear P). */
    private fun parked(): Boolean? = null

    override fun onGetTemplate(): Template {
        val text = when (parked()) {
            true -> "Camera view needs the car video template, which is not available to this app yet."
            else -> "The camera view opens only when the car is parked. This app can't confirm that yet, so it stays off."
        }
        return MessageTemplate.Builder(text)
            .setHeader(Header.Builder().setTitle("Camera view · parked only").setStartHeaderAction(Action.BACK).build())
            .setIcon(CarIcon.Builder(IconCompat.createWithResource(carContext, R.drawable.ic_videocam)).setTint(CarColor.DEFAULT).build())
            .build()
    }
}
