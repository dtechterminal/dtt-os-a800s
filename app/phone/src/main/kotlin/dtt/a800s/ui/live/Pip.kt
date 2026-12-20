package dtt.a800s.ui.live

import android.app.PendingIntent
import android.app.PictureInPictureParams
import android.app.RemoteAction
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Rect
import android.graphics.drawable.Icon
import android.os.Build
import android.util.Rational
import androidx.activity.ComponentActivity
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.core.content.ContextCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import dtt.a800s.R
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** The live view's picture-in-picture buttons. */
enum class PipAction { LOCK_CLIP, SWITCH_CAMERA }

data class PipButton(val action: PipAction, val enabled: Boolean)

/**
 * Which buttons the picture-in-picture window gets, by Android version (pure; unit-tested).
 *
 * @param useNewApi Android 17 QPR2 (37.2): `setActions(list, primary)` and
 *   `setOverlayActions(list, primaryOverlay)`; before it, plain `setActions(list)` only.
 */
data class PipPlan(
    val actions: List<PipButton>,
    val primary: PipAction?,
    val overlay: List<PipButton>,
    val overlayPrimary: PipAction?,
    val useNewApi: Boolean,
)

object PipActions {
    /** `Build.VERSION_CODES_FULL.CINNAMON_BUN_2`: Android 17 QPR2. */
    const val SDK_FULL_37_2 = 3_700_002

    /**
     * @param sdkFull `Build.VERSION.SDK_INT_FULL` (major × 100000 + minor; `SDK_INT × 100000` before Android 16).
     * @param canLock the camera has `moments` (Lock clip); Phase 1 doesn't, so the button is left out (A44).
     * @param canSwitch the other camera is there (rear not `absent`); otherwise Switch camera shows disabled.
     * @param maxActions `Activity.getMaxNumPictureInPictureActions()`.
     * @param maxOverlay `Activity.getMaxNumPictureInPictureOverlayActions()` (37.2), 0 before.
     */
    fun plan(sdkFull: Int, canLock: Boolean, canSwitch: Boolean, maxActions: Int, maxOverlay: Int): PipPlan {
        val all = listOfNotNull(
            PipButton(PipAction.LOCK_CLIP, true).takeIf { canLock },
            PipButton(PipAction.SWITCH_CAMERA, canSwitch),
        )
        val actions = all.take(maxActions.coerceAtLeast(0))
        if (sdkFull < SDK_FULL_37_2) return PipPlan(actions, null, emptyList(), null, useNewApi = false)
        // Lock clip is what a driver reaches for; it is the primary action whenever it is offered.
        val primary = actions.firstOrNull { it.enabled }?.action
        val overlay = all.filter { it.enabled }.take(maxOverlay.coerceAtLeast(0))
        return PipPlan(actions, primary, overlay, overlay.firstOrNull()?.action, useNewApi = true)
    }

    /** The stream's aspect ratio, clamped to what PiP accepts (2.39:1 to 1:2.39); 16:9 when unknown. */
    fun aspect(width: Int, height: Int): Pair<Int, Int> {
        if (width <= 0 || height <= 0) return 16 to 9
        return when {
            width * 100L > height * 239L -> 239 to 100
            height * 100L > width * 239L -> 100 to 239
            else -> width to height
        }
    }
}

/** The screen's live view as the PiP window should show it. */
data class PipLive(val width: Int, val height: Int, val canLock: Boolean, val canSwitch: Boolean)

/** Lets the Live screen describe itself to the activity's [PipHost]; null where there is no PiP (previews, tests). */
val LocalPipHost = staticCompositionLocalOf<PipHost?> { null }

/**
 * Picture-in-picture for the Live screen. Only while Live is on screen: auto-enter when the owner
 * leaves the app (Android 12+, `setAutoEnterEnabled`), the stream's aspect ratio, seamless resize,
 * and Lock clip / Switch camera as [RemoteAction]s (see [PipActions.plan]). Android 10 and 11 get
 * no automatic PiP, as before. The buttons reach the app through a broadcast receiver that is
 * not exported; the PendingIntents are explicit and immutable.
 */
class PipHost(private val activity: ComponentActivity) : DefaultLifecycleObserver {
    private val _inPip = MutableStateFlow(false)
    val inPip: StateFlow<Boolean> = _inPip.asStateFlow()

    private var live: PipLive? = null
    private var onLock: () -> Unit = {}
    private var onSwitch: () -> Unit = {}
    private var hint: Rect? = null
    private var applied: Pair<PipLive?, Rect?>? = null

    private val supported = activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.getStringExtra(EXTRA_ACTION)) {
                PipAction.LOCK_CLIP.name -> onLock()
                PipAction.SWITCH_CAMERA.name -> onSwitch()
            }
        }
    }

    init {
        activity.lifecycle.addObserver(this)
    }

    override fun onCreate(owner: LifecycleOwner) {
        ContextCompat.registerReceiver(activity, receiver, IntentFilter(ACTION_PIP), ContextCompat.RECEIVER_NOT_EXPORTED)
    }

    override fun onDestroy(owner: LifecycleOwner) {
        try {
            activity.unregisterReceiver(receiver)
        } catch (_: IllegalArgumentException) {
            // never registered
        }
    }

    /** From `onPictureInPictureModeChanged`. */
    fun onModeChanged(inPip: Boolean) {
        _inPip.value = inPip
    }

    /** The Live screen came, changed or went (null). */
    fun setLive(l: PipLive?, onLock: () -> Unit = {}, onSwitch: () -> Unit = {}) {
        this.onLock = onLock
        this.onSwitch = onSwitch
        live = l
        apply()
    }

    /**
     * Where the video sits in the window, so the PiP animation starts from the picture
     * (`setSourceRectHint`). Ignored while in PiP, where the layout follows the small window.
     */
    fun setSourceRect(r: Rect?) {
        if (_inPip.value || r == hint) return
        hint = r
        apply()
    }

    private fun apply() {
        if (!supported || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val l = live
        val now = l to hint.takeIf { l != null }
        if (now == applied) return
        applied = now
        try {
            activity.setPictureInPictureParams(params(l))
        } catch (e: IllegalArgumentException) {
            AppLog.w(TAG, "PiP parameters refused", e)
        } catch (e: IllegalStateException) {
            AppLog.w(TAG, "PiP parameters refused", e)
        }
    }

    private fun params(l: PipLive?): PictureInPictureParams {
        val b = PictureInPictureParams.Builder()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            b.setAutoEnterEnabled(l != null)
            b.setSeamlessResizeEnabled(true)
        }
        if (l == null) return b.setActions(emptyList()).build()
        val (n, d) = PipActions.aspect(l.width, l.height)
        b.setAspectRatio(Rational(n, d))
        hint?.takeIf { !it.isEmpty }?.let { b.setSourceRectHint(it) }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) b.setTitle(activity.getString(R.string.pip_title))
        val sdkFull = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) Build.VERSION.SDK_INT_FULL else Build.VERSION.SDK_INT * 100_000
        val maxOverlay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.CINNAMON_BUN_2) {
            activity.maxNumPictureInPictureOverlayActions
        } else {
            0
        }
        val plan = PipActions.plan(sdkFull, l.canLock, l.canSwitch, activity.maxNumPictureInPictureActions, maxOverlay)
        val made = HashMap<PipAction, RemoteAction>()
        fun remote(p: PipButton) = made.getOrPut(p.action) { remoteAction(p.action) }.also { it.isEnabled = p.enabled }
        val actions = plan.actions.map(::remote)
        if (plan.useNewApi && Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.CINNAMON_BUN_2) {
            b.setActions(actions, plan.primary?.let { made[it] })
            b.setOverlayActions(plan.overlay.map(::remote), plan.overlayPrimary?.let { made[it] })
        } else {
            b.setActions(actions)
        }
        return b.build()
    }

    private fun remoteAction(a: PipAction): RemoteAction {
        val (icon, title) = when (a) {
            PipAction.LOCK_CLIP -> R.drawable.ic_lock to R.string.pip_lock_clip
            PipAction.SWITCH_CAMERA -> R.drawable.ic_switch_camera to R.string.pip_switch_camera
        }
        val intent = Intent(ACTION_PIP).setPackage(activity.packageName).putExtra(EXTRA_ACTION, a.name)
        val pi = PendingIntent.getBroadcast(activity, a.ordinal + 1, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val text = activity.getString(title)
        return RemoteAction(Icon.createWithResource(activity, icon), text, text, pi)
    }

    private companion object {
        const val TAG = "DttPip"
        const val ACTION_PIP = "dtt.a800s.action.PIP"
        const val EXTRA_ACTION = "action"
    }
}
