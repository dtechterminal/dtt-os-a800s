package dtt.a800s.car

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import dtt.a800s.media.RearMediaService

/**
 * UI-11: which of the two Android Auto variants the car sees.
 *
 * Android Auto lists one app per package and prefers a Car App Library service over a media
 * service (seen in the DHU: with both enabled, only "DTT A800S" appears; the media source shows
 * once the car app service is disabled). So exactly one of the two services is enabled:
 * - [LIVE_VIEW] (default): `DttCarAppService`, live video on the map surface beside Maps (B).
 * - [MEDIA_CARD]: `RearMediaService`, rear stills as album art in the media card (A).
 *
 * Android Auto picks the change up when it next connects to the phone.
 */
enum class AutoMode {
    LIVE_VIEW,
    MEDIA_CARD;

    companion object {
        fun current(context: Context): AutoMode {
            val pm = context.packageManager
            val media = pm.getComponentEnabledSetting(ComponentName(context, RearMediaService::class.java))
            return if (media == PackageManager.COMPONENT_ENABLED_STATE_ENABLED) MEDIA_CARD else LIVE_VIEW
        }

        fun set(context: Context, mode: AutoMode) {
            val pm = context.packageManager
            fun state(on: Boolean) = if (on) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
            pm.setComponentEnabledSetting(ComponentName(context, RearMediaService::class.java), state(mode == MEDIA_CARD), PackageManager.DONT_KILL_APP)
            pm.setComponentEnabledSetting(ComponentName(context, DttCarAppService::class.java), state(mode == LIVE_VIEW), PackageManager.DONT_KILL_APP)
        }
    }
}
