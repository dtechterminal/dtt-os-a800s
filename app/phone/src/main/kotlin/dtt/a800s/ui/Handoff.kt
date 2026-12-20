package dtt.a800s.ui

import android.app.Activity
import android.app.HandoffActivityData
import android.app.HandoffActivityParams
import android.content.ComponentName
import android.content.Intent
import android.os.Build
import android.os.PersistableBundle
import androidx.annotation.RequiresApi
import androidx.navigation3.runtime.NavKey
import dtt.a800s.diag.AppLog

/** What another of the owner's Android 17 devices opens when the owner hands this screen off. */
sealed interface HandoffTarget {
    data object Live : HandoffTarget
    data class Clip(val clipId: String) : HandoffTarget
}

/**
 * Handoff (Android 17) for the Live screen and a clip's Viewer, kept small (pure parts unit-tested).
 * The other device gets a launch intent for [dtt.a800s.MainActivity] with two string extras. It
 * opens the same screen only if that phone is paired with the camera itself; otherwise it opens
 * pairing. Nothing about the camera (keys, addresses, passphrases) travels; viewing is never gated
 * (S9), so a crafted launch intent can at most open a screen the app would show anyway.
 */
object Handoff {
    const val KEY_ROUTE = "dtt.handoff.route"
    const val KEY_CLIP = "dtt.handoff.clip"
    private const val ROUTE_LIVE = "live"
    private const val ROUTE_CLIP = "clip"

    /** `<Category>/<name>` (API §8.1), e.g. `Normal/NO20261217-101500-000101`. */
    private val CLIP_ID = Regex("^[A-Za-z]{1,16}/[A-Za-z0-9_.-]{1,96}$")

    enum class Screen { LIVE, VIEWER, PAIR }

    /** The screen on top that can be handed off; null for every other screen. */
    fun forRoute(key: NavKey?): HandoffTarget? = when (key) {
        Routes.Live -> HandoffTarget.Live
        is Routes.Viewer -> key.clipId.takeIf { CLIP_ID.matches(it) && ".." !in it }?.let(HandoffTarget::Clip)
        else -> null
    }

    fun extras(t: HandoffTarget): Map<String, String> = when (t) {
        HandoffTarget.Live -> mapOf(KEY_ROUTE to ROUTE_LIVE)
        is HandoffTarget.Clip -> mapOf(KEY_ROUTE to ROUTE_CLIP, KEY_CLIP to t.clipId)
    }

    /** Reads the extras of an incoming launch; anything unexpected is ignored (null). */
    fun parse(route: String?, clip: String?): HandoffTarget? = when (route) {
        ROUTE_LIVE -> HandoffTarget.Live
        ROUTE_CLIP -> clip?.takeIf { CLIP_ID.matches(it) && ".." !in it }?.let(HandoffTarget::Clip)
        else -> null
    }

    /** Where the receiving phone goes: the screen itself only when it is paired with a camera. */
    fun screen(t: HandoffTarget, paired: Boolean): Screen = when {
        !paired -> Screen.PAIR
        t is HandoffTarget.Clip -> Screen.VIEWER
        else -> Screen.LIVE
    }

    fun parse(intent: Intent?): HandoffTarget? = intent?.let { parse(it.getStringExtra(KEY_ROUTE), it.getStringExtra(KEY_CLIP)) }

    /** Turns Handoff on while [target] is on top (Android 17), off otherwise. */
    fun enable(activity: Activity, target: HandoffTarget?) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN) return
        Api37.enable(activity, target)
    }

    /** For `onHandoffActivityDataRequested`: the launch of this activity with [target]'s extras. */
    @RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
    fun data(activity: Activity, target: HandoffTarget?): HandoffActivityData {
        val extras = PersistableBundle()
        target?.let { extras(it).forEach { (k, v) -> extras.putString(k, v) } }
        return HandoffActivityData.Builder(ComponentName(activity, activity.javaClass)).setExtras(extras).build()
    }

    @RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
    private object Api37 {
        fun enable(activity: Activity, target: HandoffTarget?) {
            try {
                if (target == null) {
                    if (activity.isHandoffEnabled) activity.setHandoffEnabled(false, null)
                } else {
                    // The app must be installed on the other device: there is no web fallback.
                    activity.setHandoffEnabled(true, HandoffActivityParams.Builder().setAllowHandoffWithoutPackageInstalled(false).build())
                }
            } catch (e: RuntimeException) {
                AppLog.w("DttHandoff", "Handoff unavailable", e)
            }
        }
    }
}
