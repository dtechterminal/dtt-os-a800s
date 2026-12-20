package dtt.a800s.update

import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.MessageDigest

/**
 * Resumable downloads into app-private storage. The bytes go to `<name>.part`; the server's ETag
 * to `.<name>.etag`. A later run asks for the rest (`Range` + `If-Range`); a 200 starts over.
 * Only a file of the expected size and SHA-256 is renamed to its final name.
 */
class PackageFetcher(private val http: UpdateHttp, private val io: CoroutineDispatcher = Dispatchers.IO) {
    sealed interface Outcome {
        data class Done(val file: File) : Outcome
        /** [retry]: worth another try later (network, server); false: this file will not come right. */
        data class Failed(val code: String, val retry: Boolean) : Outcome
    }

    suspend fun fetch(url: String, dest: File, size: Long, sha256: String, progress: (Long) -> Unit = {}): Outcome = withContext(io) {
        dest.parentFile?.mkdirs()
        if (dest.isFile && dest.length() == size && sha256(dest) == sha256.lowercase()) return@withContext Outcome.Done(dest)
        dest.delete()
        val part = partOf(dest)
        val tag = tagOf(dest)
        if (part.length() > size) { part.delete(); tag.delete() }
        var restarts = 0
        while (part.length() < size) {
            val from = if (part.isFile) part.length() else 0L
            try {
                http.open(url, from, if (from > 0) tag.takeIf { it.isFile }?.readText()?.ifBlank { null } else null).use { r ->
                    val append = when {
                        r.status == 206 && r.rangeStart == from -> true
                        r.status == 200 -> false
                        r.status == 416 && restarts++ == 0 -> { part.delete(); tag.delete(); return@use }
                        r.status == 404 || r.status == 410 -> return@withContext Outcome.Failed("not_found", retry = true)
                        else -> return@withContext Outcome.Failed("http_${r.status}", retry = true)
                    }
                    if (!append) {
                        if (from > 0 && restarts++ > 1) return@withContext Outcome.Failed("no_resume", retry = true)
                        r.etag?.let { tag.writeText(it) } ?: tag.delete()
                    }
                    var have = if (append) from else 0L
                    progress(have)
                    FileOutputStream(part, append).use { out ->
                        val buf = ByteArray(64 * 1024)
                        val input = r.body
                        while (true) {
                            coroutineContext.ensureActive()
                            val n = input.read(buf)
                            if (n < 0) break
                            if (have + n > size) { out.write(buf, 0, (size - have).toInt()); have = size + 1; break }
                            out.write(buf, 0, n)
                            have += n
                            progress(have)
                        }
                        out.fd.sync()
                    }
                    if (have > size) { part.delete(); tag.delete(); return@withContext Outcome.Failed("size", retry = true) }
                    if (have < size) return@withContext Outcome.Failed("incomplete", retry = true)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: IOException) {
                return@withContext Outcome.Failed("network", retry = true)
            }
        }
        if (part.length() != size) { part.delete(); tag.delete(); return@withContext Outcome.Failed("size", retry = true) }
        if (sha256(part) != sha256.lowercase()) {
            part.delete(); tag.delete()
            return@withContext Outcome.Failed("bad_hash", retry = true)
        }
        tag.delete()
        if (!part.renameTo(dest)) return@withContext Outcome.Failed("io", retry = true)
        Outcome.Done(dest)
    }

    /** Bytes already on the phone for [dest] (a finished file counts whole). */
    fun have(dest: File): Long = if (dest.isFile) dest.length() else partOf(dest).length()

    companion object {
        fun partOf(dest: File) = File(dest.parentFile, dest.name + ".part")
        fun tagOf(dest: File) = File(dest.parentFile, "." + dest.name + ".etag")

        fun sha256(f: File): String {
            val md = MessageDigest.getInstance("SHA-256")
            f.inputStream().use { input ->
                val buf = ByteArray(64 * 1024)
                while (true) { val n = input.read(buf); if (n < 0) break; md.update(buf, 0, n) }
            }
            return md.digest().joinToString("") { "%02x".format(it) }
        }
    }
}

/**
 * Asks GitHub for the latest release and reads its `release.json`. A 404 (no release yet, or the
 * repository is private) is an ordinary answer, not an error: it is recorded quietly.
 */
class ReleaseChecker(
    private val http: UpdateHttp,
    private val slug: String,
    private val clock: () -> Long,
) {
    val latestUrl: String get() = "https://api.github.com/repos/$slug/releases/latest"

    /** One check from [before]; the caller stores the result. */
    suspend fun check(before: UpdateRecord, trigger: CheckPolicy.Trigger): Pair<UpdateRecord, String?> {
        val now = clock()
        CheckPolicy.skip(trigger, before.lastCheckMs, before.notBeforeMs, now)?.let { return before to it }
        val headers = buildMap {
            put("Accept", "application/vnd.github+json")
            put("X-GitHub-Api-Version", "2022-11-28")
            if (before.index != null || before.ignoredReason != null) before.etag?.let { put("If-None-Match", it) }
        }
        val reply = try {
            http.get(latestUrl, headers)
        } catch (e: IOException) {
            return failed(before, now, "network") to null
        }
        return when (reply.status) {
            304 -> before.copy(lastCheckMs = now, failures = 0, notBeforeMs = null,
                lastOutcome = if (before.index != null) UpdateRecord.Outcome.FOUND else UpdateRecord.Outcome.IGNORED) to null
            404 -> before.copy(lastCheckMs = now, failures = 0, notBeforeMs = null, etag = null, index = null, ignoredReason = null,
                lastOutcome = UpdateRecord.Outcome.NO_RELEASES) to null
            403, 429 -> {
                val h = reply.headers
                val until = CheckPolicy.limitedUntil(
                    h["retry-after"]?.trim()?.toLongOrNull(), h["x-ratelimit-remaining"]?.trim()?.toLongOrNull(),
                    h["x-ratelimit-reset"]?.trim()?.toLongOrNull(), now, before.failures + 1,
                )
                before.copy(lastCheckMs = now, notBeforeMs = until, failures = before.failures + 1, lastOutcome = UpdateRecord.Outcome.LIMITED) to null
            }
            200 -> readRelease(before, now, reply)
            else -> failed(before, now, "http_${reply.status}") to null
        }
    }

    private suspend fun readRelease(before: UpdateRecord, now: Long, reply: HttpReply): Pair<UpdateRecord, String?> {
        val etag = reply.headers["etag"]?.ifBlank { null }
        val gh = reply.body?.let { ReleaseIndexParser.gitHubRelease(it) } ?: return failed(before, now, "unreadable release") to null
        fun ignored(reason: String) = before.copy(lastCheckMs = now, failures = 0, notBeforeMs = null, etag = etag, index = null,
            ignoredReason = reason, lastOutcome = UpdateRecord.Outcome.IGNORED)
        if (gh.draft || gh.prerelease) return ignored("the latest release is a draft or pre-release") to null
        val asset = gh.assets[ReleaseIndexParser.INDEX_ASSET] ?: return ignored("release ${gh.tag} has no release.json") to null
        val text = try {
            http.get(asset.url, mapOf("Accept" to "application/octet-stream"))
        } catch (e: IOException) {
            return failed(before, now, "network") to null
        }
        if (text.status != 200 || text.body == null) return failed(before, now, "release.json http_${text.status}") to null
        return when (val p = ReleaseIndexParser.parse(text.body, gh)) {
            is ReleaseIndexParser.Result.Ignored -> ignored(p.reason) to null
            is ReleaseIndexParser.Result.Parsed -> before.copy(lastCheckMs = now, failures = 0, notBeforeMs = null, etag = etag,
                index = p.index, ignoredReason = null, lastOutcome = UpdateRecord.Outcome.FOUND) to p.problems.takeIf { it.isNotEmpty() }?.joinToString("; ")
        }
    }

    private fun failed(before: UpdateRecord, now: Long, why: String) =
        before.copy(lastCheckMs = now, failures = before.failures + 1, lastOutcome = UpdateRecord.Outcome.FAILED, ignoredReason = before.ignoredReason)
            .also { lastFailure = why }

    /** The last failure's reason, for the log and the screen. */
    @Volatile var lastFailure: String? = null
        private set
}

/**
 * The camera install as the app follows it (API §11 states, updater README "A/B slots"):
 * installing → restarting (the link drops for a `reboot` package) → back with the new counter
 * (done), with `code: rolled_back` (the trial boot fell back), or failed with the camera's code.
 */
object CameraInstallMachine {
    /** A fallback reported this soon after "done" still turns it into a rollback (the trial is confirmed after 60 s of health). */
    const val ROLLBACK_WATCH_MS = 15 * 60_000L

    fun next(job: CameraJob, st: UpdateStatus, nowMs: Long): CameraJob {
        val target = job.release
        val active = job.installing || (job.stage == CameraJob.Stage.DONE && (job.doneAtMs == null || nowMs - job.doneAtMs < ROLLBACK_WATCH_MS))
        if (!active) return job
        return when {
            st.code == "rolled_back" && st.currentCounter < target.counter -> job.copy(stage = CameraJob.Stage.ROLLED_BACK, code = "rolled_back")
            job.stage == CameraJob.Stage.DONE -> job
            st.state == UpdateState.FAILED -> job.copy(stage = CameraJob.Stage.FAILED, code = st.code ?: "update_failed")
            st.currentCounter >= target.counter -> job.copy(stage = CameraJob.Stage.DONE, code = null, doneAtMs = nowMs)
            st.state == UpdateState.INSTALLING -> job.copy(stage = CameraJob.Stage.INSTALLING)
            // Right after the tap the camera may still say verified: keep waiting.
            st.state == UpdateState.VERIFYING || st.state == UpdateState.VERIFIED -> job
            st.state == UpdateState.RESTARTING -> job.copy(stage = CameraJob.Stage.RESTARTING)
            // Back after the restart on the old counter, with no fallback reported: it did not take.
            job.stage == CameraJob.Stage.RESTARTING && st.state == UpdateState.IDLE ->
                job.copy(stage = CameraJob.Stage.FAILED, code = st.code ?: "not_installed")
            else -> job
        }
    }

    /** The link dropped while installing: a `reboot` package restarts the camera. */
    fun linkLost(job: CameraJob): CameraJob = if (job.stage == CameraJob.Stage.INSTALLING) job.copy(stage = CameraJob.Stage.RESTARTING) else job
}
