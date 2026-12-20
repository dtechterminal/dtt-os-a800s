package dtt.a800s.diag

import android.content.Context
import android.os.Build
import android.os.ProfilingManager
import android.os.ProfilingResult
import android.os.ProfilingTrigger
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors
import java.util.function.Consumer
import java.util.zip.GZIPOutputStream

/** Which saved profiles go when a new one arrives (pure; unit-tested). */
object ProfileCap {
    data class Entry(val name: String, val bytes: Long, val modifiedMs: Long)

    const val MAX_COUNT = 3
    const val MAX_BYTES = 50L * 1024 * 1024

    /** Keeps the newest files while there are at most [maxCount] and they total at most [maxBytes]; returns the rest. */
    fun toDelete(entries: List<Entry>, maxCount: Int = MAX_COUNT, maxBytes: Long = MAX_BYTES): List<Entry> {
        var kept = 0
        var total = 0L
        val out = ArrayList<Entry>()
        for (e in entries.sortedWith(compareByDescending<Entry> { it.modifiedMs }.thenByDescending { it.name })) {
            if (kept < maxCount && total + e.bytes <= maxBytes) {
                kept++
                total += e.bytes
            } else {
                out += e
            }
        }
        return out
    }

    /** `ProfilingTrigger.TRIGGER_TYPE_*` → a word for file names and the screen. */
    fun triggerName(type: Int): String = when (type) {
        7 -> "oom"
        8 -> "anomaly"
        9 -> "excessive-cpu"
        10 -> "cold-start"
        else -> "trigger-$type"
    }
}

/**
 * Profiles the system captured for this app ([ProfilingManager] triggers, Android 17), kept in the
 * app's private storage (`files/diagnostics/profiles`, gzipped), capped by [ProfileCap]. Nothing is
 * uploaded; System › Diagnostics shares them through the share sheet when the owner asks.
 */
class ProfileStore(private val dir: File) {
    private val _files = MutableStateFlow(list())
    val files: StateFlow<List<File>> = _files.asStateFlow()

    fun list(): List<File> = dir.listFiles().orEmpty().filter { it.isFile && it.name.endsWith(".gz") }.sortedByDescending { it.lastModified() }

    /** Gzips [src] into the store, deletes [src], applies the cap. Returns the stored file, or null if it failed. */
    @Synchronized
    fun add(src: File, triggerType: Int, nowMs: Long = System.currentTimeMillis()): File? {
        dir.mkdirs()
        val stamp = SimpleDateFormat("yyyyMMdd-HHmmss", Locale.ROOT).format(Date(nowMs))
        val out = File(dir, "$stamp-${ProfileCap.triggerName(triggerType)}-${src.name}.gz")
        val ok = try {
            src.inputStream().use { i -> GZIPOutputStream(out.outputStream()).use { o -> i.copyTo(o) } }
            out.setLastModified(nowMs)
            true
        } catch (e: java.io.IOException) {
            Log.w(TAG, "could not keep profile ${src.name}", e)
            out.delete()
            false
        }
        src.delete()
        trim()
        return out.takeIf { ok && it.exists() }
    }

    @Synchronized
    fun clear() {
        list().forEach { it.delete() }
        _files.value = list()
    }

    private fun trim() {
        val all = list()
        val drop = ProfileCap.toDelete(all.map { ProfileCap.Entry(it.name, it.length(), it.lastModified()) }).map { it.name }.toSet()
        all.filter { it.name in drop }.forEach { Log.i(TAG, "dropping profile ${it.name} (cap)"); it.delete() }
        _files.value = list()
    }

    companion object {
        private const val TAG = "DttDiag"
        fun open(context: Context) = ProfileStore(File(context.filesDir, "diagnostics/profiles"))
    }
}

/**
 * Registers the Android 17 profiling triggers once (they persist across restarts and reboots) and
 * listens for results on a background thread at every start. Debug and release builds alike.
 */
object ProfilingTriggers {
    /** Trigger type and the per-trigger cooldown in hours, on top of the system's rate limiter. */
    val WANTED = listOf(
        7 to 24, // TRIGGER_TYPE_OOM: Java heap dump on OutOfMemoryError
        8 to 24, // TRIGGER_TYPE_ANOMALY: excessive binder calls or memory, before the system acts
        10 to 72, // TRIGGER_TYPE_COLD_START: stack samples and a system trace of a cold start
        9 to 24, // TRIGGER_TYPE_KILL_EXCESSIVE_CPU_USAGE: background trace snapshot when killed for CPU
    )
    private const val PREFS = "diagnostics"
    private const val KEY = "profiling_triggers_v1"

    fun start(context: Context, store: ProfileStore) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN) return
        register(context.applicationContext, store)
    }

    @RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
    private fun register(context: Context, store: ProfileStore) {
        val pm = context.getSystemService(ProfilingManager::class.java) ?: return
        val executor = Executors.newSingleThreadExecutor { r -> Thread(r, "dtt-profiles") }
        val listener = Consumer<ProfilingResult> { r ->
            val path = r.resultFilePath
            if (r.errorCode == ProfilingResult.ERROR_NONE && path != null) {
                val kept = store.add(File(path), r.triggerType)
                Log.i(TAG, "profile from ${ProfileCap.triggerName(r.triggerType)}: ${kept?.name ?: "not kept"}")
            } else {
                Log.i(TAG, "profiling ${ProfileCap.triggerName(r.triggerType)} gave no file: error ${r.errorCode} ${r.errorMessage ?: ""}")
            }
        }
        try {
            pm.registerForAllProfilingResults(executor, listener)
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            if (!prefs.getBoolean(KEY, false)) {
                pm.addProfilingTriggers(WANTED.map { (type, hours) -> ProfilingTrigger.Builder(type).setRateLimitingPeriodHours(hours).build() })
                prefs.edit { putBoolean(KEY, true) }
                Log.i(TAG, "profiling triggers registered: ${WANTED.joinToString { ProfileCap.triggerName(it.first) }}")
            }
        } catch (e: RuntimeException) {
            Log.w(TAG, "profiling triggers unavailable", e)
        }
    }

    private const val TAG = "DttDiag"
}
