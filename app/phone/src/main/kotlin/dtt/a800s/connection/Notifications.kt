package dtt.a800s.connection

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.text.SpannableString
import android.text.Spanned
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import dtt.a800s.MainActivity
import dtt.a800s.R
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.RecordingState
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.Format

/** The ongoing notification (System board: "A800S · Recording · 41°", Lock clip, Disconnect). */
object Notifications {
    const val CHANNEL_LINK = "link"
    const val CHANNEL_EVENTS = "events"
    const val ID_LINK = 1

    /** "Tap to connect to …" after Android refused a car trigger's background start (UI-6). */
    const val ID_TAP_TO_CONNECT = 2

    fun createChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_LINK, tr("Camera connection"), NotificationManager.IMPORTANCE_LOW).apply {
                description = tr("Shown while the app holds the app-only Wi-Fi link to the camera.")
                setShowBadge(false)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_EVENTS, tr("Camera events"), NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = tr("Impacts and heat warnings from the camera.")
            },
        )
    }

    /**
     * Lock clip only while connected to a camera that can mark a moment (API §9.1, feature
     * `moments`). Phase 1 (stock cardv) has no `moments`: the button did nothing there (A44),
     * the same rule as Home, the viewer and the car screen.
     */
    fun showsLockClip(connection: ConnectionState, features: Set<Feature>): Boolean =
        connection is ConnectionState.Connected && Feature.MOMENTS in features

    /**
     * Set when the user swipes the promoted notification away: Live Update guidance says not to
     * promote it again, so it comes back (as a foreground service's notification does) as an
     * ordinary one until the next start of [CameraConnectionService].
     */
    @Volatile var liveUpdateDismissed = false

    /**
     * The ongoing link notification. Android 16+ (API 36): `Notification.ProgressStyle` with the
     * link's state as the bar and a status-bar chip ("REC", "Connecting"); from 16 QPR1 (36.1) it
     * asks to be promoted to a Live Update ([LinkContent.promote]); from Android 17 (37.0) the
     * status words and the bar carry semantic styles ([LinkTone]). Older phones: NotificationCompat
     * as before. Live Update rules (developer.android.com, "Live Updates"): ongoing, a title, no
     * custom views, not a group summary, not colorized, a channel above IMPORTANCE_MIN (ours is
     * LOW), and `POST_PROMOTED_NOTIFICATIONS` in the manifest (full app).
     */
    fun link(
        context: Context,
        connection: ConnectionState,
        state: CameraState?,
        name: String,
        features: Set<Feature>,
        progress: List<LinkProgress.Segment> = emptyList(),
        keepsOtherWifi: Boolean = true,
    ): Notification {
        val m = LinkStatus.content(connection, state, features, progress)
        val open = PendingIntent.getActivity(
            context, 0, Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        // The status words, so Android 17 can colour just them.
        var statusWord: String? = null
        val title = when (connection) {
            is ConnectionState.Connected -> {
                val rec = if (state?.recording?.state == RecordingState.RECORDING) tr("Recording") else tr("Not recording")
                statusWord = rec
                val heat = state?.thermal?.shownC?.let { " · " + Format.degrees(it) } ?: ""
                // The board's "A800S · Recording · 41°": the model, not the hotspot name, so it fits.
                "${dtt.a800s.ui.home.homeTitle(name)} · $rec$heat"
            }
            is ConnectionState.Connecting -> tr("Connecting to {0}…", name)
            else -> tr("{0} · not connected", name)
        }
        // Phones without STA+STA for local-only links lose their other Wi-Fi meanwhile
        // (WifiManager.isStaConcurrencyForLocalOnlyConnectionsSupported).
        val text = m.detail ?: if (keepsOtherWifi) tr("Connected over the app-only link. Phone internet unchanged.")
        else tr("Connected over the app-only link. The phone's other Wi-Fi is off meanwhile.")
        val actions = buildList {
            if (m.lockClip) add(Triple(R.drawable.ic_lock, tr("Lock clip"), CameraConnectionService.pending(context, CameraConnectionService.ACTION_MARK)))
            // Pairing happens in the app: Home shows "Pair again" for this state.
            if (m.pairAgain) add(Triple(R.drawable.ic_stat_camera, tr("Pair again"), open))
            add(Triple(R.drawable.ic_close, tr("Disconnect"), CameraConnectionService.pending(context, CameraConnectionService.ACTION_DISCONNECT)))
        }
        if (Build.VERSION.SDK_INT >= 36) return liveUpdate(context, m, title, statusWord, text, open, actions)

        val b = NotificationCompat.Builder(context, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(open)
        actions.forEach { (icon, label, intent) -> b.addAction(icon, label, intent) }
        return b.build()
    }

    @RequiresApi(36)
    private fun liveUpdate(
        context: Context,
        m: LinkContent,
        title: String,
        statusWord: String?,
        text: String,
        open: PendingIntent,
        actions: List<Triple<Int, String, PendingIntent>>,
    ): Notification {
        val semantic = Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.CINNAMON_BUN
        val style = Notification.ProgressStyle()
            .setProgressSegments(
                m.bar.segments.map { (length, tone) ->
                    Notification.ProgressStyle.Segment(length).also { seg ->
                        if (semantic) seg.setSemanticStyle(semanticStyle(tone)) else seg.setColor(toneColor(tone))
                    }
                },
            )
            .setProgress(m.bar.progress)
            .setProgressIndeterminate(m.bar.indeterminate)
        val dismissed = PendingIntent.getBroadcast(
            context, ID_LINK, Intent(context, LinkDismissReceiver::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = Notification.Builder(context, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(if (semantic) toned(title, statusWord, m.tone) else title)
            .setContentText(if (semantic && m.detail != null) toned(text, text, m.tone) else text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(open)
            .setDeleteIntent(dismissed)
            .setStyle(style)
        m.chip?.let { b.setShortCriticalText(it) }
        if (m.promote && !liveUpdateDismissed && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.BAKLAVA_1) {
            b.setRequestPromotedOngoing(true)
        }
        actions.forEach { (icon, label, intent) ->
            b.addAction(Notification.Action.Builder(Icon.createWithResource(context, icon), label, intent).build())
        }
        return b.build()
    }

    /** [whole] with the part [part] (or all of it) annotated with [tone]'s semantic style (API 37). */
    @RequiresApi(37)
    private fun toned(whole: String, part: String?, tone: LinkTone): CharSequence {
        val from = part?.let { whole.indexOf(it) }?.takeIf { it >= 0 } ?: 0
        val to = if (part != null && whole.indexOf(part) >= 0) from + part.length else whole.length
        return SpannableString(whole).apply {
            setSpan(Notification.createSemanticStyleAnnotation(semanticStyle(tone)), from, to, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
    }

    /** `Notification.SEMANTIC_STYLE_*` (API 37; the constants are inlined). */
    @RequiresApi(37)
    fun semanticStyle(tone: LinkTone): Int = when (tone) {
        LinkTone.SAFE -> Notification.SEMANTIC_STYLE_SAFE
        LinkTone.CAUTION -> Notification.SEMANTIC_STYLE_CAUTION
        LinkTone.DANGER -> Notification.SEMANTIC_STYLE_DANGER
        LinkTone.INFO -> Notification.SEMANTIC_STYLE_INFO
    }

    /** Android 16's bar has colours only: the same green, amber, red and blue as UI-1's badges. */
    fun toneColor(tone: LinkTone): Int = when (tone) {
        LinkTone.SAFE -> 0xFF2E9E62.toInt()
        LinkTone.CAUTION -> 0xFFF29D38.toInt()
        LinkTone.DANGER -> 0xFFE5484D.toInt()
        LinkTone.INFO -> 0xFF4E7CF6.toInt()
    }

    /**
     * UI-6 fallback when Android refuses the car trigger's background start: one tap starts the
     * service. A tap on a notification is a user action, which Android lets start a foreground
     * service from the background (developer.android.com, "Restrictions on starting a foreground
     * service from the background" → "Exemptions from background start restrictions": "The user
     * performs an action on a UI element related to your app … notification").
     * On the quiet link channel: no sound while driving.
     */
    fun tapToConnect(context: Context, name: String): Notification =
        NotificationCompat.Builder(context, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(tr("Tap to connect to {0}", name))
            .setContentText(tr("Android didn't let the app connect on its own when the car connected."))
            .setAutoCancel(true)
            .setContentIntent(
                PendingIntent.getForegroundService(
                    context, ID_TAP_TO_CONNECT,
                    CameraConnectionService.intent(context, CameraConnectionService.ACTION_CONNECT, "notification"),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                ),
            )
            .build()
}

/**
 * The user swiped the link notification away (Android 16+ path, [Notifications.link]): it is not
 * promoted again until the service is started anew. Declared in the full app's manifest, not exported.
 */
class LinkDismissReceiver : android.content.BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        Notifications.liveUpdateDismissed = true
    }
}
