package dtt.a800s.connection

import android.app.LocaleManager
import android.content.Context
import android.content.res.Resources
import android.os.Build
import android.telephony.TelephonyManager
import dtt.a800s.camera.logic.PhoneCountry
import java.util.Locale

/**
 * Where the phone is, for the camera's anti-flicker (API §10.3): the mobile network's country,
 * else the SIM's, else the locale's. No permission needed; null when none is known.
 */
fun phoneCountry(context: Context): String? {
    val tm = context.getSystemService(TelephonyManager::class.java)
    return PhoneCountry.pick(
        runCatching { tm?.networkCountryIso }.getOrNull(),
        runCatching { tm?.simCountryIso }.getOrNull(),
        phoneLocale(context).country,
    )
}

/** The phone's own locale, not that of a language chosen for this app. */
private fun phoneLocale(context: Context): Locale =
    if (Build.VERSION.SDK_INT >= 33) context.getSystemService(LocaleManager::class.java).systemLocales[0] else Resources.getSystem().configuration.locales[0]
