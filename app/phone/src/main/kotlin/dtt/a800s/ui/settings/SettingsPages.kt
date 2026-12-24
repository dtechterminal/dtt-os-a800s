package dtt.a800s.ui.settings

import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingSpec
import dtt.a800s.i18n.tr
import kotlinx.serialization.Serializable

/** The pages Settings opens, each about one thing. */
@Serializable
enum class SettingsPage {
    RECORDING, VIDEO, VIDEO_ADVANCED, SOUND, SCREEN, SPEEDCAMS, NAVIGATION, MORE, CONNECTING, PRIVACY, APP, ERASE;

    val title: String
        get() = when (this) {
            RECORDING -> tr("Recording##settings")
            VIDEO -> tr("Video and picture")
            VIDEO_ADVANCED -> tr("Advanced video")
            SOUND -> tr("Sound")
            SCREEN -> tr("Camera screen")
            SPEEDCAMS -> tr("Speed cameras")
            NAVIGATION -> tr("Navigation")
            MORE -> tr("More camera settings")
            CONNECTING -> tr("Connecting##settings")
            PRIVACY -> tr("Privacy and access")
            APP -> tr("This app")
            ERASE -> tr("Restart, erase or unpair")
        }

    /** The row's second line on the first page. */
    val about: String
        get() = when (this) {
            RECORDING -> tr("Clip length, sound, and what an impact protects")
            VIDEO -> tr("Resolution, picture style, and what is written on the video")
            VIDEO_ADVANCED -> tr("Bit rates, key frames, sharpness, colour, exposure")
            SOUND -> tr("The camera's speaker")
            SCREEN -> tr("What it shows while you drive")
            SPEEDCAMS -> tr("Alerts, their voice, and the camera list")
            NAVIGATION -> tr("Route guidance and offline maps")
            MORE -> tr("Everything else this camera offers")
            CONNECTING -> tr("Your car, the quick tile, and home Wi-Fi")
            PRIVACY -> tr("GPS logs, maps, and paired phones")
            APP -> tr("Dark theme, Android Auto picture, licences")
            ERASE -> tr("Restart, format the card, factory reset, unpair")
        }
}

/** Some of a page's camera settings under one heading. */
data class SettingsGroup(val title: String, val specs: List<SettingSpec>)

/**
 * Which page each of the camera's settings is on. The settings, their words and their groups are the
 * camera's own (API §10.1), so a group no page is made for shows under [SettingsPage.MORE]: a new
 * camera's settings are never hidden.
 */
object SettingsPages {
    /** The camera's groups by page, for recorderd's and camweb's schema and the stock recorder's. */
    private val PAGES = mapOf(
        "recording" to SettingsPage.RECORDING, "events" to SettingsPage.RECORDING, "parking" to SettingsPage.RECORDING,
        "card space" to SettingsPage.RECORDING, "safety" to SettingsPage.RECORDING, "heat" to SettingsPage.RECORDING,
        "video" to SettingsPage.VIDEO, "picture" to SettingsPage.VIDEO, "on the video" to SettingsPage.VIDEO, "burn-in" to SettingsPage.VIDEO,
        "sound" to SettingsPage.SOUND, "voice" to SettingsPage.SOUND,
        "camera screen" to SettingsPage.SCREEN,
        "speed cameras" to SettingsPage.SPEEDCAMS,
        "navigation" to SettingsPage.NAVIGATION,
        "connections" to SettingsPage.CONNECTING, "web ui" to SettingsPage.CONNECTING,
        "privacy" to SettingsPage.PRIVACY,
    )

    /** Headings that say more than the camera's word for the group. */
    private val TITLES = mapOf("burn-in" to "On the video", "web ui" to "Camera's web page")

    /** Tuning few people touch: by id, so a video setting that is new here shows on the plain page. */
    private val ADVANCED = setOf(
        "front_bitrate_mbps", "front_rate_control", "front_gop", "front_qp_min", "front_qp_max",
        "rear_bitrate_mbps", "rear_rate_control", "rear_gop",
        "sharpness", "saturation", "contrast", "brightness", "denoise_temporal", "ev_comp", "ae_max_shutter_us", "ae_max_gain",
    )

    fun pageOf(group: String, id: String): SettingsPage {
        if (SpeedcamSettings.owns(id)) return SettingsPage.SPEEDCAMS
        val page = PAGES[group.lowercase()] ?: SettingsPage.MORE
        return if (page == SettingsPage.VIDEO && id in ADVANCED) SettingsPage.VIDEO_ADVANCED else page
    }

    /** The camera settings on [page], in the camera's order; [groups] as [SettingsUi.groups] has them. */
    fun on(page: SettingsPage, groups: List<Pair<String, List<SettingSpec>>>): List<SettingsGroup> {
        val out = linkedMapOf<String, List<SettingSpec>>()
        for ((group, specs) in groups) {
            val here = specs.filter { pageOf(group, it.id) == page }
            if (here.isEmpty()) continue
            val title = TITLES[group.lowercase()] ?: group
            out[title] = out[title].orEmpty() + here
        }
        return out.map { (title, specs) -> SettingsGroup(title, specs) }
    }

    /** The camera's pages with something on them. Before the camera's settings are known: those every camera has. */
    fun ofCamera(ui: SettingsUi): List<SettingsPage> =
        listOf(SettingsPage.RECORDING, SettingsPage.VIDEO, SettingsPage.SOUND, SettingsPage.SCREEN, SettingsPage.SPEEDCAMS, SettingsPage.NAVIGATION, SettingsPage.MORE).filter { p ->
            when {
                p == SettingsPage.SPEEDCAMS -> Feature.SPEEDCAMS in ui.features
                p == SettingsPage.NAVIGATION -> Feature.NAV in ui.features
                p == SettingsPage.SOUND && Feature.VOICE in ui.features -> true
                p == SettingsPage.SCREEN && Feature.START_PICTURE in ui.features -> true
                ui.doc == null -> p != SettingsPage.MORE
                // Only tuning in the camera's video settings: the plain page has the row to it.
                p == SettingsPage.VIDEO -> on(p, ui.groups).isNotEmpty() || on(SettingsPage.VIDEO_ADVANCED, ui.groups).isNotEmpty()
                else -> on(p, ui.groups).isNotEmpty()
            }
        }
}
