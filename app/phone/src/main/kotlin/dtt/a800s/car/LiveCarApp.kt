package dtt.a800s.car

import android.app.Application
import dtt.a800s.diag.AppLog

/**
 * The "A800S live" package's application: only its log (diag/AppLog.kt, lent to the phone app
 * for Report a problem). The camera link, pairing and all camera logic live in the full app
 * (dtt.a800s); see [LiveWire].
 */
class LiveCarApp : Application() {
    override fun onCreate() {
        super.onCreate()
        AppLog.init(this, "A800S live")
    }
}
