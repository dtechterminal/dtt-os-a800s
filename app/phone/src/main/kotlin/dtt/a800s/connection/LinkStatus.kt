package dtt.a800s.connection

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdState
import dtt.a800s.i18n.heatWord
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.Format
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * The tone of the link notification, as Android 17's semantic styles
 * (`Notification.SEMANTIC_STYLE_SAFE`, `CAUTION`, `DANGER`, `INFO`): green, amber, red, blue.
 */
enum class LinkTone { SAFE, CAUTION, DANGER, INFO }

/**
 * Extra progress on the camera-link notification, for work that runs over the link (a file
 * transfer, later). Each [Segment] is one part of the bar, in the order added; the bar fills from
 * the left as their [Segment.percent] grow, like a queue. Nothing in the app adds one yet.
 */
class LinkProgress {
    data class Segment(val id: String, val label: String, val percent: Int, val tone: LinkTone = LinkTone.INFO)

    private val _segments = MutableStateFlow<List<Segment>>(emptyList())
    val segments: StateFlow<List<Segment>> = _segments.asStateFlow()

    /** Adds [segment], or replaces the one with its id in place. */
    fun put(segment: Segment) = _segments.update { list ->
        val s = segment.copy(percent = segment.percent.coerceIn(0, 100))
        if (list.any { it.id == s.id }) list.map { if (it.id == s.id) s else it } else list + s
    }

    fun remove(id: String) = _segments.update { list -> list.filterNot { it.id == id } }
}

/**
 * What the ongoing camera-link notification says, worked out from the connection and the camera's
 * state; [Notifications.link] turns it into a notification (a promoted Live Update on Android 16+).
 */
data class LinkContent(
    val status: Status,
    val tone: LinkTone,
    /** The status-bar chip's text (`setShortCriticalText`, Android 16+); null shows the icon only. */
    val chip: String?,
    /** A reason line instead of the default explainer: a camera warning, Wi-Fi off, a failed join. */
    val detail: String?,
    /**
     * Ask Android to promote it (Live Update): while the link is up or being brought up. Not while
     * the app waits for the user (Wi-Fi off, a refused passphrase, a cancelled dialog, removed
     * from the camera): that is no ongoing activity.
     */
    val promote: Boolean,
    val bar: Bar,
    val lockClip: Boolean,
    /** Offer "Pair again": only pairing again can fix it. */
    val pairAgain: Boolean,
) {
    enum class Status { RECORDING, NOT_RECORDING, CONNECTED, CONNECTING, NOT_CONNECTED }

    /** The progress bar (`Notification.ProgressStyle`, Android 16+): [segments] lengths in order. */
    data class Bar(val segments: List<Pair<Int, LinkTone>>, val progress: Int, val indeterminate: Boolean)
}

object LinkStatus {
    // The status-bar chip has room for about seven letters.
    val CHIP_REC: String get() = tr("REC")
    val CHIP_NOT_REC: String get() = tr("No rec")
    val CHIP_CONNECTING: String get() = tr("Connecting")

    /** The camera's condition while connected: the tone and, unless all is well, why. */
    fun camera(s: CameraState?): Pair<LinkTone, String?> {
        val rec = s?.recording?.state
        val sd = s?.sd
        val front = s?.cameras?.get(CameraSide.FRONT)?.state
        val heat = s?.thermal
        val heatText = heat?.shownC?.let { " · " + Format.degrees(it) } ?: ""
        return when {
            rec == RecordingState.ERROR -> LinkTone.DANGER to tr("Recording error")
            sd?.state == SdState.MISSING -> LinkTone.DANGER to tr("No SD card")
            sd?.state == SdState.ERROR -> LinkTone.DANGER to tr("SD card error")
            sd?.state == SdState.NEEDS_FORMAT -> LinkTone.DANGER to tr("SD card needs formatting")
            sd?.state == SdState.FULL -> LinkTone.DANGER to tr("SD card full")
            front == FeedState.ERROR || front == FeedState.NO_SIGNAL -> LinkTone.DANGER to tr("Front camera fault")
            (heat?.step ?: 0) >= 3 -> LinkTone.DANGER to tr("Critical heat") + heatText
            rec == RecordingState.STOPPED -> LinkTone.DANGER to null
            sd?.state == SdState.SLOW -> LinkTone.CAUTION to tr("SD card is slow")
            sd?.state == SdState.FORMATTING -> LinkTone.CAUTION to tr("Formatting the SD card")
            sd?.loopOk == false -> LinkTone.CAUTION to tr("SD card isn't looping: old clips stay")
            (heat?.step ?: 0) >= 1 -> LinkTone.CAUTION to (heat?.stepName?.let(::heatWord) ?: tr("Warm")) + heatText
            rec == RecordingState.STARTING -> LinkTone.CAUTION to tr("Starting to record")
            rec == RecordingState.RECORDING -> LinkTone.SAFE to null
            else -> LinkTone.INFO to null
        }
    }

    fun content(c: ConnectionState, s: CameraState?, features: Set<Feature>, progress: List<LinkProgress.Segment> = emptyList()): LinkContent {
        val transfer = progress.firstOrNull { it.percent < 100 } ?: progress.lastOrNull()
        val transferText = transfer?.let { "${it.label} · ${it.percent}%" }
        return when (c) {
            is ConnectionState.Connected -> {
                val (tone, warning) = camera(s)
                val rec = s?.recording?.state
                val status = when (rec) {
                    RecordingState.RECORDING -> LinkContent.Status.RECORDING
                    RecordingState.STOPPED, RecordingState.ERROR -> LinkContent.Status.NOT_RECORDING
                    else -> LinkContent.Status.CONNECTED
                }
                val chip = when (status) {
                    LinkContent.Status.RECORDING -> CHIP_REC
                    LinkContent.Status.NOT_RECORDING -> CHIP_NOT_REC
                    else -> null
                }
                LinkContent(
                    status, tone, chip, warning ?: transferText, promote = true,
                    bar = bar(tone, progress, indeterminate = false),
                    lockClip = Notifications.showsLockClip(c, features), pairAgain = false,
                )
            }
            is ConnectionState.Connecting -> LinkContent(
                LinkContent.Status.CONNECTING, LinkTone.CAUTION, CHIP_CONNECTING,
                c.lastFailure?.let { JoinFailureWords.short(it, retrying = true) }, promote = true,
                bar = bar(LinkTone.CAUTION, emptyList(), indeterminate = true), lockClip = false, pairAgain = false,
            )
            is ConnectionState.Disconnected -> {
                val waitsForUser = c.wifiOff || c.pairAgain || !c.retrying
                val detail = when {
                    c.needsPairing -> tr("Removed from the camera — pair again")
                    c.wifiOff -> WifiOffWords.TITLE
                    c.joinFailure != null -> JoinFailureWords.short(c.joinFailure, c.retrying)
                    else -> null
                }
                LinkContent(
                    LinkContent.Status.NOT_CONNECTED,
                    if (c.pairAgain) LinkTone.DANGER else LinkTone.CAUTION,
                    // Between attempts the loop is still bringing the link up: same chip as connecting.
                    if (waitsForUser) null else CHIP_CONNECTING,
                    detail, promote = !waitsForUser,
                    bar = bar(LinkTone.CAUTION, emptyList(), indeterminate = !waitsForUser, full = false),
                    lockClip = false, pairAgain = c.pairAgain,
                )
            }
            ConnectionState.NotPaired -> LinkContent(
                LinkContent.Status.NOT_CONNECTED, LinkTone.INFO, null, null, promote = false,
                bar = bar(LinkTone.INFO, emptyList(), indeterminate = false, full = false), lockClip = false, pairAgain = false,
            )
        }
    }

    /**
     * The bar: with work in [progress], one segment of 100 per item and the bar filled by their
     * percentages; otherwise one segment in the link's [tone], [full] while connected.
     */
    fun bar(tone: LinkTone, progress: List<LinkProgress.Segment>, indeterminate: Boolean, full: Boolean = !indeterminate): LinkContent.Bar =
        if (progress.isNotEmpty() && !indeterminate) {
            LinkContent.Bar(progress.map { 100 to it.tone }, progress.sumOf { it.percent.coerceIn(0, 100) }, indeterminate = false)
        } else {
            LinkContent.Bar(listOf(100 to tone), if (full && !indeterminate) 100 else 0, indeterminate)
        }
}
