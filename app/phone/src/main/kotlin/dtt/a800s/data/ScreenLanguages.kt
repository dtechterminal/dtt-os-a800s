package dtt.a800s.data

import android.content.res.AssetManager
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.LanguagePack
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * The languages of the camera's own screen (API §10.8). The camera's software has English; this app
 * carries the others and sends the one the owner picks, before the setting `language` is changed
 * ([prepare]). After an update of the camera whose texts are newer, the app's pack goes again by
 * itself when the camera connects.
 */
class ScreenLanguages(
    private val repo: CameraRepository,
    private val session: CameraSession,
    /** The pack for a language, or null when the app has none ([carried]). */
    private val pack: suspend (String) -> ByteArray?,
    private val scope: CoroutineScope,
) {
    private val mutex = Mutex()

    fun start() {
        scope.launch {
            combine(session.connection, session.features) { c, f -> c is ConnectionState.Connected && Feature.SCREEN_LANGUAGE in f }
                .distinctUntilChanged().collectLatest { ready -> if (ready) refresh() }
        }
    }

    /** Sends the pack for the language the camera is set to, if this app's is of use to it. */
    private suspend fun refresh() {
        try {
            prepare(repo.settings().values[SETTING] ?: ENGLISH)
        } catch (e: CameraApiException) {
            // The next connection tries again; until then the screen is in English where it must be.
            AppLog.w(TAG, "screen language not refreshed: ${e.code}")
        }
    }

    /**
     * Makes sure the camera has the pack for [language]; call it before setting that language.
     * [sending] is told the language's name when a pack goes over. Throws when the camera can't
     * show the language; [problem] says it to the owner.
     */
    suspend fun prepare(language: String, sending: (String) -> Unit = {}) = mutex.withLock {
        if (language == ENGLISH || Feature.SCREEN_LANGUAGE !in session.features.value) return@withLock
        val now = repo.screenLanguage()
        if (now.language == language && now.missing == 0) return@withLock
        val file = pack(language)
        val ref = file?.let(LanguagePack::read)
        if (file == null || ref == null || (now.styles != null && now.styles != ref.styles)) {
            // Another phone's pack does, even with some texts missing.
            if (now.language == language) return@withLock
            throw CameraApiException(ErrorCodes.LANGUAGE_PACK_VERSION, "no pack for this camera's software", 409)
        }
        if (now.id == ref.id) return@withLock
        sending(I18n.LANGUAGES.firstOrNull { it.first == language }?.second ?: language)
        val sent = repo.setScreenLanguage(file)
        AppLog.i(TAG, "screen language $language sent, ${sent.missing} texts missing")
    }

    companion object {
        private const val TAG = "DttScreenLang"
        private const val ENGLISH = "en"

        /** The camera's setting that these packs are for. */
        const val SETTING = "language"

        /** Why the camera doesn't show a language, for the owner; null for errors any setting can have. */
        fun problem(e: CameraApiException): String? = when (e.code) {
            ErrorCodes.LANGUAGE_PACK_VERSION, ErrorCodes.LANGUAGE_PACK_MISSING ->
                tr("This language needs newer software. Update this app and the camera, then try again.")
            // The camera's message ends with the reason: "language pack refused: checksum".
            ErrorCodes.BAD_LANGUAGE_PACK -> tr("The camera refused this language ({0}).", e.message.orEmpty().substringAfterLast(": "))
            else -> null
        }

        /** The packs in the app: `assets/screen/<lang>.dttlang`, from the repository's shell/packs/. */
        fun carried(assets: AssetManager): suspend (String) -> ByteArray? = { lang ->
            withContext(Dispatchers.IO) {
                try {
                    assets.open("screen/$lang.dttlang").use { it.readBytes() }
                } catch (_: IOException) {
                    null
                }
            }
        }
    }
}
