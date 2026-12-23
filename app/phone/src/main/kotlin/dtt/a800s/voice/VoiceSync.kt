package dtt.a800s.voice

import android.app.LocaleManager
import android.content.Context
import android.content.res.Resources
import android.os.Build
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.VoiceStatus
import dtt.a800s.camera.logic.VoiceAction
import dtt.a800s.camera.logic.VoiceChoice
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.data.Prefs
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.onStart
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.util.Locale

/**
 * UI-13: keeps the camera speaking the voice the owner wants. By default that is the app's
 * language: English is the camera's built-in voice, the others are packs this app carries. A voice
 * picked by hand on *Camera voice* stays until following is switched back on. Runs on every
 * connect, when the app's language changes, and when the choice changes.
 */
class VoiceSync(
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val prefs: Prefs,
    private val voices: VoiceSource,
    private val scope: CoroutineScope,
    private val appLanguage: () -> String,
) {
    private val nudge = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
    private val mutex = Mutex()
    private val _status = MutableStateFlow<VoiceStatus?>(null)
    /** The camera's last answer, for the *Camera voice* screen. */
    val status: StateFlow<VoiceStatus?> = _status.asStateFlow()
    private val _busy = MutableStateFlow(false)
    val busy: StateFlow<Boolean> = _busy.asStateFlow()

    fun start() {
        scope.launch {
            combine(
                session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged(),
                session.features.map { Feature.VOICE in it }.distinctUntilChanged(),
                prefs.voiceFollowsApp,
                prefs.voiceChoice,
                nudge.onStart { emit(Unit) },
            ) { connected, voice, _, _, _ -> connected && voice }.collectLatest { ready ->
                if (ready) quietSync() else _status.value = null
            }
        }
    }

    private suspend fun quietSync() {
        try {
            sync()
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            // Logged in sync(); the next connect, language change or choice tries again.
        }
    }

    /** Call when the app's language may have changed. */
    fun languageChanged() {
        nudge.tryEmit(Unit)
    }

    /** One pass; returns what it did. Throws the camera's error, so the screen can show it. */
    suspend fun sync(): VoiceAction = mutex.withLock {
        _busy.value = true
        try {
            val status = repo.voice()
            _status.value = status
            val action = VoiceChoice.decide(appLanguage(), prefs.voiceFollowsApp.value, prefs.voiceChoice.value, status, voices.packs())
            when (action) {
                VoiceAction.None -> Unit
                VoiceAction.UseBuiltin -> _status.value = repo.resetVoice()
                is VoiceAction.Install -> {
                    val bytes = voices.bytes(action.pack.id) ?: return@withLock VoiceAction.None
                    _status.value = repo.installVoice(bytes)
                }
            }
            action
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            AppLog.w(TAG, "voice not updated: ${e.message}")
            throw e
        } finally {
            _busy.value = false
        }
    }

    companion object {
        private const val TAG = "VoiceSync"

        /** The app's language: the per-app choice (Android 13+), else the phone's. */
        fun appLanguage(context: Context): String {
            val perApp: Locale? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                context.getSystemService(LocaleManager::class.java)?.applicationLocales?.takeIf { !it.isEmpty }?.get(0)
            } else {
                null
            }
            return (perApp ?: Resources.getSystem().configuration.locales[0])?.language ?: "en"
        }
    }
}
