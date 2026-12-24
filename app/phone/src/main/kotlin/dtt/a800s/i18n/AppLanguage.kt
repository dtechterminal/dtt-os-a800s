package dtt.a800s.i18n

import android.app.Activity
import android.app.LocaleManager
import android.content.Context
import android.content.res.Configuration
import android.os.Build
import android.os.LocaleList
import androidx.annotation.RequiresApi
import androidx.core.content.edit
import dtt.a800s.DttApp
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.Locale

/**
 * The language the app speaks: the phone's, or the one chosen in Settings › This app › Language.
 * Android 13 and later keep that choice, with their own page for it (res/xml/locales_config.xml),
 * and put it first in the app's configuration; before that it is in the app's preferences.
 */
object AppLanguage {
    private const val PREFS = "dtt_prefs"
    private const val KEY = "language"

    private val _shown = MutableStateFlow(I18n.lang)

    /** The texts' language, for what is on screen outside an activity and must be made again when it changes. */
    val shown: StateFlow<String> = _shown.asStateFlow()

    /** Sets the texts and the locale of dates and numbers from [config], the app's or an activity's. True when the language is another one now. */
    fun apply(context: Context, config: Configuration = context.resources.configuration): Boolean {
        val phone = config.locales.let { l -> List(l.size(), l::get) }
        val lang = kept(context) ?: I18n.firstOf(phone.map(Locale::toLanguageTag))
        val changed = lang != I18n.lang
        Languages.use(context.assets, lang)
        // Android sets the default again with every configuration, so this comes after each of them.
        val locale = I18n.localeFor(lang, phone)
        if (locale != Locale.getDefault()) Locale.setDefault(locale)
        _shown.value = lang
        return changed
    }

    /** The language chosen for the app, one of [I18n.LANGUAGES]; null: it follows the phone. */
    fun chosen(context: Context): String? =
        if (Build.VERSION.SDK_INT >= 33) manager(context).applicationLocales.takeIf { !it.isEmpty }?.let { I18n.match(it[0].toLanguageTag()) } else kept(context)

    /**
     * Speak [lang], or the phone's language when null, from now on. On Android 13+ the system sends
     * the app its new configuration and starts the activities again; before that it happens here.
     */
    fun choose(activity: Activity, lang: String?) {
        if (Build.VERSION.SDK_INT >= 33) return setSystem(activity, lang)
        prefs(activity).edit { if (lang == null) remove(KEY) else putString(KEY, lang) }
        val app = activity.application as DttApp
        if (app.updateLanguage(app.resources.configuration)) activity.recreate()
    }

    /**
     * What an activity's configuration needs so that Android's own words and the layout's direction
     * go with the texts; null when they do already. They don't before Android 13 with another
     * language than the phone's, and on a phone whose language the app doesn't have.
     */
    fun override(now: Configuration): Configuration? {
        if (now.locales[0].language == I18n.lang) return null
        return Configuration().apply { setLocales(LocaleList(I18n.locale)) }
    }

    /** The choice in the preferences. After an update to Android 13 it moves to the system. */
    private fun kept(context: Context): String? {
        val lang = prefs(context).getString(KEY, null) ?: return null
        if (Build.VERSION.SDK_INT >= 33) {
            setSystem(context, lang)
            prefs(context).edit { remove(KEY) }
        }
        return I18n.match(lang)
    }

    private fun prefs(context: Context) = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    @RequiresApi(33)
    private fun manager(context: Context): LocaleManager = context.getSystemService(LocaleManager::class.java)

    @RequiresApi(33)
    private fun setSystem(context: Context, lang: String?) {
        // As res/xml/locales_config.xml writes it, so Android's own page marks the same row.
        manager(context).applicationLocales = if (lang == null) LocaleList.getEmptyLocaleList() else LocaleList.forLanguageTags(if (lang == "pt") "pt-BR" else lang)
    }
}
