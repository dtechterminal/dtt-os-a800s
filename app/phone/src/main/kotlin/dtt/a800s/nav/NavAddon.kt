package dtt.a800s.nav

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.nav.NavStatus
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.update.AddonRelease
import dtt.a800s.update.PackageFetcher
import dtt.a800s.update.ReleaseIndexParser
import dtt.a800s.update.UpdateHttp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.File
import java.io.IOException

data class NavAddonState(
    /** On the camera, as it last said; null before it was asked. */
    val installed: Boolean? = null,
    val step: Step? = null,
    /** 0 to 1 while [Step.DOWNLOADING] and [Step.SENDING]. */
    val progress: Float = 0f,
    /** How the last one ended, until it is shown. */
    val message: String? = null,
) {
    enum class Step { DOWNLOADING, SENDING, INSTALLING, REMOVING }
}

/**
 * Navigation on the camera is an add-on, a program the camera's software comes without (navd,
 * API §20.5). This gets it from the release the camera runs, sends it, has it installed, and
 * switches route guidance on. The camera checks the release signature and takes the add-on of
 * exactly its own release only; so an update of the camera drops it, and [start] puts the new
 * one there while the owner has guidance on.
 */
class NavAddon(
    private val http: UpdateHttp,
    private val slug: String,
    private val dir: File,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val scope: CoroutineScope,
    /** An update is on its way to the camera: it holds one package at a time. */
    private val updateUnderWay: () -> Boolean = { false },
    io: CoroutineDispatcher = Dispatchers.IO,
) {
    private val fetcher = PackageFetcher(http, io)
    private val _state = MutableStateFlow(NavAddonState())
    val state: StateFlow<NavAddonState> = _state.asStateFlow()
    private var job: Job? = null

    private class Stopped(message: String) : Exception(message)

    /** After an update of the camera: the owner had navigation, so it comes back by itself. */
    fun start() {
        scope.launch {
            session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged().collect { up ->
                if (!up || Feature.NAV !in session.features.value || Feature.UPDATE !in session.features.value) return@collect
                val s = refresh() ?: return@collect
                if (!s.addon && s.guidanceOn) run(quiet = true) { install(switchOn = false) }
            }
        }
    }

    /** Asks the camera; null when it did not answer. */
    suspend fun refresh(): NavStatus? = try {
        repo.navStatus().also(::saw)
    } catch (_: CameraApiException) {
        null
    }

    private fun saw(s: NavStatus) = _state.update { it.copy(installed = s.addon) }

    fun install() = run { install(switchOn = true) }

    fun remove() = run {
        step(NavAddonState.Step.REMOVING)
        saw(repo.navRemoveAddon())
        null
    }

    fun messageShown() = _state.update { it.copy(message = null) }

    /** Installing or removing now: an update waits. */
    val busy: Boolean get() = _state.value.step != null

    @Synchronized private fun run(quiet: Boolean = false, body: suspend () -> String?) {
        if (job?.isActive == true) return
        _state.update { it.copy(message = null) }
        job = scope.launch {
            session.want(Want.DOWNLOAD)
            val message = try {
                body()
            } catch (e: CancellationException) {
                _state.update { it.copy(step = null) }
                throw e
            } catch (e: Stopped) {
                e.message
            } catch (e: CameraApiException) {
                AppLog.i(TAG, "add-on: ${e.code}")
                error(e)
            } finally {
                session.release(Want.DOWNLOAD)
            }
            _state.update { it.copy(step = null, message = message.takeUnless { quiet }) }
        }
    }

    private fun step(s: NavAddonState.Step, progress: Float = 0f) = _state.update { it.copy(step = s, progress = progress) }

    private suspend fun install(switchOn: Boolean): String? {
        if (!repo.navStatus().also(::saw).addon) {
            if (updateUnderWay()) throw Stopped(tr("The camera is getting an update. Install navigation when it is done."))
            step(NavAddonState.Step.DOWNLOADING)
            val version = repo.updateStatus().currentVersion
            val (a, file) = fetch(version)
            step(NavAddonState.Step.SENDING)
            val pkg = UpdatePackage(
                a.version, a.sha256, a.size, a.counter, a.releaseKeyId, signatureValid = true, restart = "service",
                file = file, addon = true,
            ) { file.inputStream() }
            repo.uploadUpdate(pkg).collect { p -> step(NavAddonState.Step.SENDING, p.bytes.toFloat() / a.size) }
            step(NavAddonState.Step.INSTALLING)
            repo.installUpdate(a.sha256)
            var polls = 0
            while (!repo.navStatus().also(::saw).addon) {
                val st = repo.updateStatus()
                if (st.state == UpdateState.FAILED) throw CameraApiException(st.code ?: "update_failed", "add-on")
                if (++polls > INSTALL_POLLS) throw Stopped(tr("The camera did not finish installing navigation. Try again."))
                delay(1_000)
            }
        }
        if (switchOn) repo.updateSettings(mapOf(NavStatus.SETTING to "ON"))
        return null
    }

    /** The add-on of the release [version], downloaded (a download that stopped goes on). */
    private suspend fun fetch(version: String): Pair<AddonRelease, File> {
        if (!VERSION.matches(version)) throw Stopped(notPublished(version))
        val base = "https://api.github.com/repos/$slug/releases/tags/v$version"
        val (gh, index) = try {
            val r = http.get(base, mapOf("Accept" to "application/vnd.github+json", "X-GitHub-Api-Version" to "2022-11-28"))
            if (r.status == 404) throw Stopped(notPublished(version))
            val gh = r.body?.takeIf { r.status == 200 }?.let(ReleaseIndexParser::gitHubRelease) ?: throw Stopped(noDownload("http_${r.status}"))
            val asset = gh.assets[ReleaseIndexParser.INDEX_ASSET] ?: throw Stopped(notPublished(version))
            val text = http.get(asset.url, mapOf("Accept" to "application/octet-stream"))
            gh to (text.body?.takeIf { text.status == 200 } ?: throw Stopped(noDownload("http_${text.status}")))
        } catch (_: IOException) {
            throw Stopped(tr("Couldn't download navigation. Check the phone's internet connection."))
        }
        val a = (ReleaseIndexParser.parse(index, gh) as? ReleaseIndexParser.Result.Parsed)?.index
            ?.addons?.firstOrNull { it.name == NAME && it.version == version } ?: throw Stopped(notPublished(version))
        val dest = File(dir, "navigation-$version.dttpkg")
        dir.listFiles()?.filter { dest.name !in it.name }?.forEach { it.delete() }
        return when (val out = fetcher.fetch(a.url, dest, a.size, a.sha256) { b -> step(NavAddonState.Step.DOWNLOADING, b.toFloat() / a.size) }) {
            is PackageFetcher.Outcome.Done -> a to out.file
            is PackageFetcher.Outcome.Failed -> throw Stopped(noDownload(out.code))
        }
    }

    private fun notPublished(version: String) = tr("There is no navigation for the camera's version {0}. Update the camera first.", version.ifEmpty { "?" })
    private fun noDownload(code: String) = tr("Downloading navigation stopped ({0}). Try again.", code)

    private fun error(e: CameraApiException): String = when (e.code) {
        ErrorCodes.NO_SPACE -> tr("The camera has no room for navigation.")
        ErrorCodes.BUSY -> tr("The camera is busy. Try again in a minute.")
        ErrorCodes.HEAT -> tr("The camera is too hot. Try again when it has cooled.")
        "wrong_release" -> tr("The camera's version changed meanwhile. Try again.")
        else -> NavText.error(e)
    }

    companion object {
        private const val TAG = "DttNavAddon"
        /** The add-on's name in `release.json` and on the camera. */
        const val NAME = "navd"
        /** The camera watches a new program for 20 s before it keeps it. */
        private const val INSTALL_POLLS = 90
        private val VERSION = Regex("^[0-9]{1,2}\\.[0-9]{1,2}\\.[0-9]{1,2}$")
    }
}
