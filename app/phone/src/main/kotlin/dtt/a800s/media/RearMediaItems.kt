package dtt.a800s.media

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.os.Bundle
import androidx.annotation.DrawableRes
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaConstants
import dtt.a800s.R
import dtt.a800s.camera.CameraSide

/**
 * Media3 items for the browse tree and the player, with Android Auto's presentation hints
 * (training/cars/media "Apply content styles"): Cameras as a grid, Events and Camera as lists,
 * events grouped by a group-title hint, and artwork as local URIs ("Display media artwork").
 */
@OptIn(UnstableApi::class)
object RearMediaItems {
    fun root(): MediaItem = folder(RearMedia.ROOT_ID, "A800S", null, grid = false)

    fun tab(t: RearMedia.Tab, context: Context): MediaItem {
        val icon = when (t.id) {
            RearMedia.TAB_CAMERAS -> R.drawable.ic_videocam
            RearMedia.TAB_EVENTS -> R.drawable.car_ic_event
            else -> R.drawable.ic_stat_camera
        }
        return folder(t.id, t.title, resource(context, icon), t.grid)
    }

    /** Root extras: defaults for anything without its own hint. */
    fun rootExtras(): Bundle = Bundle().apply {
        putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_BROWSABLE, MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM)
        putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_PLAYABLE, MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM)
    }

    fun camera(side: CameraSide, subtitle: String?, art: Uri?): MediaItem = playable(
        RearMedia.id(side), RearMedia.title(side), subtitle, art, MediaMetadata.MEDIA_TYPE_VIDEO, group = null,
    )

    fun event(e: RearMedia.EventItem, art: Uri?): MediaItem =
        playable(RearMedia.eventId(e.clipId), e.title, e.subtitle, art, MediaMetadata.MEDIA_TYPE_VIDEO, group = e.group)

    fun status(s: RearMedia.StatusItem, context: Context): MediaItem =
        playable(RearMedia.statusId(s.line), s.line.title, s.subtitle, statusArt(context, s), MediaMetadata.MEDIA_TYPE_MIXED, group = null)

    /**
     * The status line's coloured icon as a PNG served by [MediaArtProvider]. Measured in the DHU:
     * Android Auto tints `android.resource` vectors to one colour, which turned these filled-circle
     * icons into blank white discs, so the list gets a picture instead.
     */
    fun statusArt(context: Context, s: RearMedia.StatusItem): Uri {
        val id = statusIcon(s)
        val png = icons.getOrPut(id) {
            val d = checkNotNull(androidx.core.content.ContextCompat.getDrawable(context, id))
            val b = androidx.core.graphics.createBitmap(ICON_PX, ICON_PX)
            d.setBounds(0, 0, ICON_PX, ICON_PX)
            d.draw(android.graphics.Canvas(b))
            java.io.ByteArrayOutputStream().also { b.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, it); b.recycle() }.toByteArray()
        }
        return ArtStore.put("icon-${context.resources.getResourceEntryName(id)}", 0, png)
    }

    private const val ICON_PX = 192
    private val icons = java.util.concurrent.ConcurrentHashMap<Int, ByteArray>()

    @DrawableRes
    fun statusIcon(s: RearMedia.StatusItem): Int = when (s.line) {
        RearMedia.StatusLine.STORAGE -> R.drawable.media_tile_storage_accent
        RearMedia.StatusLine.HEAT -> if (s.tone == RearMedia.Tone.HEAT) R.drawable.media_tile_heat_heat else R.drawable.media_tile_heat_accent
        RearMedia.StatusLine.GPS -> R.drawable.media_tile_gps_accent
        RearMedia.StatusLine.MIC -> if (s.tone == RearMedia.Tone.RECORDING) R.drawable.media_tile_mic_recording else R.drawable.media_tile_mic_off_accent
        RearMedia.StatusLine.POWER -> R.drawable.media_tile_power_accent
    }

    /** `android.resource://dtt.a800s/drawable/name`, the form the media guide asks for. */
    fun resource(context: Context, @DrawableRes id: Int): Uri {
        val r = context.resources
        return Uri.Builder().scheme(ContentResolver.SCHEME_ANDROID_RESOURCE)
            .authority(r.getResourcePackageName(id)).appendPath(r.getResourceTypeName(id)).appendPath(r.getResourceEntryName(id)).build()
    }

    private fun folder(id: String, title: String, icon: Uri?, grid: Boolean): MediaItem {
        val style = if (grid) MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_GRID_ITEM else MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
        val extras = Bundle().apply {
            putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_PLAYABLE, style)
            putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_BROWSABLE, style)
        }
        return MediaItem.Builder().setMediaId(id).setMediaMetadata(
            MediaMetadata.Builder().setTitle(title).setIsBrowsable(true).setIsPlayable(false)
                .setMediaType(MediaMetadata.MEDIA_TYPE_FOLDER_MIXED).setArtworkUri(icon).setExtras(extras).build(),
        ).build()
    }

    private fun playable(id: String, title: String, subtitle: String?, art: Uri?, type: Int, group: String?): MediaItem {
        val extras = group?.let { Bundle().apply { putString(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_GROUP_TITLE, it) } }
        return MediaItem.Builder().setMediaId(id).setMediaMetadata(
            MediaMetadata.Builder().setTitle(title).setDisplayTitle(title).setSubtitle(subtitle).setArtist(subtitle)
                .setIsPlayable(true).setIsBrowsable(false).setMediaType(type).setArtworkUri(art).setExtras(extras).build(),
        ).build()
    }
}
