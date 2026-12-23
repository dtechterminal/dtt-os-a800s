package dtt.a800s.ui.common

import android.app.KeyguardManager
import android.os.Build
import android.os.SystemClock
import androidx.biometric.AuthenticationRequest
import androidx.biometric.compose.rememberAuthenticationLauncher
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import java.util.concurrent.atomic.AtomicReference

/**
 * S9 (phone lost): format, factory reset, deleting clips, removing phones and changing camera
 * settings need the phone's biometric or screen lock first. Viewing never does, so the car and a
 * locked phone keep working. One check covers [graceMs] of further changes, so a run of settings
 * asks once.
 */
class GatePolicy(private val graceMs: Long = 60_000) {
    @Volatile private var passedAt: Long? = null

    /**
     * [deviceSecure]: the phone has a PIN, pattern, password or biometric. Without one there is
     * nothing to check, and the action goes ahead (the app can't be safer than the phone).
     */
    fun needsPrompt(nowMs: Long, deviceSecure: Boolean): Boolean {
        if (!deviceSecure) return false
        val p = passedAt ?: return true
        return nowMs < p || nowMs - p >= graceMs
    }

    fun passed(nowMs: Long) {
        passedAt = nowMs
    }

    companion object {
        /** One grace window for the whole app process. */
        val app = GatePolicy()
    }
}

/**
 * Which camera settings need the [UserGate] (S9). The one place to change it: the owner is
 * deciding whether harmless settings (speed-camera alerts, their volume and types) should stay
 * behind the check. [HARMLESS_GATED] true keeps S9 as written (every camera setting is checked).
 */
object SettingGate {
    const val HARMLESS_GATED = true

    /** Setting ids (or id prefixes ending in `_`) that change nothing about recording, evidence or access. */
    val HARMLESS = listOf("speedcam_")

    fun needsCheck(settingId: String, harmlessGated: Boolean = HARMLESS_GATED): Boolean =
        harmlessGated || HARMLESS.none { h -> if (h.endsWith("_")) settingId.startsWith(h) else settingId == h }
}

/** Runs an action once the phone's owner has proved it's them ([GatePolicy]). */
fun interface UserGate {
    /** [reason] is shown in the system prompt ("Format the card"). [action] runs on success only. */
    fun check(reason: String, action: () -> Unit)
}

/**
 * The [UserGate] of this screen: androidx.biometric's prompt, accepting a strong biometric or
 * the screen lock (Class 2 biometrics on Android 10, where Class 3 cannot be combined with the
 * screen lock). A refusal buzzes [HapticEvent.Error]; a pass is silent (the action gives feedback).
 */
@Composable
fun rememberUserGate(policy: GatePolicy = GatePolicy.app): UserGate {
    val context = LocalContext.current
    val haptics = rememberHaptics()
    val pending = remember { AtomicReference<(() -> Unit)?>(null) }
    val launcher = rememberAuthenticationLauncher { result ->
        val action = pending.getAndSet(null)
        if (result.isSuccess()) {
            policy.passed(SystemClock.elapsedRealtime())
            action?.invoke()
        } else if (result.isError()) {
            haptics.perform(HapticEvent.Error)
        }
    }
    return remember(context, launcher, policy) {
        UserGate { reason, action ->
            val secure = context.getSystemService(KeyguardManager::class.java)?.isDeviceSecure == true
            if (!policy.needsPrompt(SystemClock.elapsedRealtime(), secure)) {
                action()
            } else {
                pending.set(action)
                launcher.launch(request(reason))
            }
        }
    }
}

private fun request(reason: String): AuthenticationRequest =
    AuthenticationRequest.biometricRequest(tr("Confirm it's you"), AuthenticationRequest.Biometric.Fallback.DeviceCredential) {
        setMinStrength(
            if (Build.VERSION.SDK_INT >= 30) AuthenticationRequest.Biometric.Strength.Class3()
            else AuthenticationRequest.Biometric.Strength.Class2,
        )
        setSubtitle(reason)
    }
