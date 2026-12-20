package dtt.a800s.connection

import android.net.wifi.WifiManager

/**
 * Why Android could not join the camera's hotspot, from
 * `WifiManager.LocalOnlyConnectionFailureListener` (Android 14+, API 34). Older phones only get
 * `onUnavailable` or the request's timeout, so there the link never has a reason (null).
 */
enum class JoinFailure {
    UNKNOWN,

    /** The camera's access point refused the association. */
    ASSOCIATION,

    /** The access point refused the passphrase: the phone's copy is wrong (rotated, or re-paired elsewhere). */
    AUTHENTICATION,

    /** Joined, but the camera's DHCP gave no address. */
    IP_PROVISIONING,

    /** No such network in the scan: the camera is off or out of range. */
    NOT_FOUND,

    /** The access point did not answer. */
    NO_RESPONSE,

    /** The user cancelled Android's "connect to this device" dialog (API 36+). */
    USER_REJECT;

    companion object {
        /**
         * `WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_*`. The constants are inlined at compile
         * time, so this runs on any API level (and on the JVM).
         */
        fun fromStatus(status: Int): JoinFailure = when (status) {
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_ASSOCIATION -> ASSOCIATION
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_AUTHENTICATION -> AUTHENTICATION
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_IP_PROVISIONING -> IP_PROVISIONING
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NOT_FOUND -> NOT_FOUND
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NO_RESPONSE -> NO_RESPONSE
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_USER_REJECT -> USER_REJECT
            else -> UNKNOWN
        }
    }
}

/**
 * What the connection loop does after a failed join ([ConnectionManager]). Without a reason
 * (Android 10–13, or a failure after the join) it backs off and retries as API §5.1 says.
 */
object JoinRetry {
    enum class Next {
        /** Back off (1, 2, 4, 8, 15 s) and try again. */
        RETRY,

        /** Stop until the user asks (Connect, Try again, the tile, the widget, a car trigger). */
        WAIT_FOR_USER,

        /** Stop until the camera is paired again (or the user explicitly asks to try anyway). */
        WAIT_FOR_PAIRING,
    }

    /**
     * [previous] is the reason of the attempt before, if it failed too. One refused passphrase
     * can be a dropped handshake; two in a row mean the phone's copy is wrong, and every further
     * try would be refused the same way.
     */
    fun next(failure: JoinFailure?, previous: JoinFailure?): Next = when (failure) {
        JoinFailure.AUTHENTICATION -> if (previous == JoinFailure.AUTHENTICATION) Next.WAIT_FOR_PAIRING else Next.RETRY
        // The user said no to Android's dialog: asking again on our own would just nag.
        JoinFailure.USER_REJECT -> Next.WAIT_FOR_USER
        else -> Next.RETRY
    }

    /**
     * Whether a new start ends a stop. The user's own Connect ends either; a car trigger (a new
     * drive) ends a cancelled dialog but not a wrong passphrase, which only pairing again fixes.
     */
    fun resumes(stoppedFor: JoinFailure, byUser: Boolean): Boolean =
        byUser || stoppedFor != JoinFailure.AUTHENTICATION
}

/** What the app says about a failed join (Home, the other screens' note, the notification, the widget). */
object JoinFailureWords {
    fun title(f: JoinFailure): String = when (f) {
        JoinFailure.AUTHENTICATION -> "Wrong camera Wi-Fi password"
        JoinFailure.NOT_FOUND -> "Camera Wi-Fi not found"
        JoinFailure.USER_REJECT -> "Connection cancelled"
        JoinFailure.IP_PROVISIONING -> "No address from the camera"
        JoinFailure.NO_RESPONSE -> "The camera's Wi-Fi didn't answer"
        JoinFailure.ASSOCIATION -> "The camera's Wi-Fi refused the phone"
        JoinFailure.UNKNOWN -> "Couldn't join the camera's Wi-Fi"
    }

    /** One line: the notification's text, the widget, Home's status line. */
    fun short(f: JoinFailure): String = when (f) {
        JoinFailure.AUTHENTICATION -> "Wrong camera Wi-Fi password — pair again"
        JoinFailure.NOT_FOUND -> "Camera not in range, or off"
        JoinFailure.USER_REJECT -> "Cancelled — tap Connect to try again"
        else -> title(f)
    }

    fun detail(f: JoinFailure, retrying: Boolean): String = when (f) {
        JoinFailure.AUTHENTICATION -> if (retrying) "The camera's Wi-Fi refused the password. Trying once more."
        else "The camera's Wi-Fi refused the password this phone has (it changes when the camera forgets all phones). Pair again to get the current one."
        JoinFailure.NOT_FOUND -> Offline.NOT_REACHED
        JoinFailure.USER_REJECT -> "You cancelled Android's request to join the camera's Wi-Fi. The app won't ask again until you tap Connect."
        JoinFailure.IP_PROVISIONING -> "The phone joined the camera's Wi-Fi but got no address from it. Trying again."
        JoinFailure.NO_RESPONSE -> "The camera's Wi-Fi didn't answer. Trying again."
        JoinFailure.ASSOCIATION -> "The camera's Wi-Fi didn't accept the connection. Trying again."
        JoinFailure.UNKNOWN -> "Android couldn't join the camera's Wi-Fi. Trying again."
    }

    /** The exception text, for pairing's error messages. */
    fun message(f: JoinFailure): String = when (f) {
        JoinFailure.AUTHENTICATION -> "The camera's Wi-Fi refused the password."
        JoinFailure.NOT_FOUND -> "The camera's Wi-Fi isn't in range."
        JoinFailure.USER_REJECT -> "Android's connection request was cancelled."
        else -> title(f) + "."
    }
}
