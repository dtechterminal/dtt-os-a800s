package dtt.a800s.media

import android.content.Context
import androidx.core.content.edit

/** The phone setting "Media card picture" ([RearMedia.Picture]), read by [RearMediaService] per frame. */
object MediaPicture {
    private const val FILE = "android_auto"
    private const val KEY = "media_picture"

    fun current(context: Context): RearMedia.Picture =
        RearMedia.Picture.parse(context.getSharedPreferences(FILE, Context.MODE_PRIVATE).getString(KEY, null))

    fun set(context: Context, p: RearMedia.Picture) {
        context.getSharedPreferences(FILE, Context.MODE_PRIVATE).edit { putString(KEY, p.name) }
    }
}
