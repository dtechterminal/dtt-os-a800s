package dtt.a800s.connection

import android.content.Context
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
        Locale.getDefault().country,
    )
}
