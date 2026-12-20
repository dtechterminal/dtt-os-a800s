package dtt.a800s.diag

import android.content.Context
import android.os.Process
import android.util.Log
import java.io.File
import java.io.FileOutputStream
import java.time.Instant
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/**
 * The app's own log for problem reports (docs/DIAGNOSTICS.md), next to logcat: info, warnings and
 * errors from the link, live view and Android Auto, Library, Performance and updates, and crashes.
 * Both packages keep one in their private storage (`files/logs/app-0.log`, rotated to `app-1.log`
 * at [LogFile.MAX_BYTES], so 512 KiB at most). "A800S live" lends its log to the phone app through
 * [LogProvider]. Nothing leaves the phone unless the owner shares a report, which redacts it.
 *
 * Callers never wait: lines go into a bounded queue that a background thread appends in batches
 * (a full queue drops lines and says so). `d` goes to logcat only. Before [init] (and in unit
 * tests) every call is logcat only.
 */
object AppLog {
    private const val QUEUE = 2000
    private const val BATCH = 256

    private val queue = ArrayBlockingQueue<String>(QUEUE)
    private val dropped = AtomicInteger()
    private val pending = AtomicInteger()
    @Volatile private var file: LogFile? = null

    /** Starts the file log of this package; call once from `Application.onCreate`. */
    @Synchronized
    fun init(context: Context, what: String) {
        if (file != null) return
        val f = LogFile(File(context.filesDir, LogFile.DIR))
        file = f
        Thread({ writer(f) }, "dtt-applog").apply { isDaemon = true; priority = Thread.MIN_PRIORITY }.start()
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { t, e ->
            // Straight to the file, after what is still queued: the process ends right after.
            runCatching {
                val rest = ArrayList<String>()
                queue.drainTo(rest)
                f.append(rest + LogFile.line(System.currentTimeMillis(), 'F', "Crash", "uncaught on ${t.name}", e))
            }
            previous?.uncaughtException(t, e)
        }
        i("AppLog", "start $what pid ${Process.myPid()}")
    }

    fun d(tag: String, msg: String) {
        Log.d(tag, msg)
    }

    fun i(tag: String, msg: String, t: Throwable? = null) {
        if (t == null) Log.i(tag, msg) else Log.i(tag, msg, t)
        put('I', tag, msg, t)
    }

    fun w(tag: String, msg: String, t: Throwable? = null) {
        if (t == null) Log.w(tag, msg) else Log.w(tag, msg, t)
        put('W', tag, msg, t)
    }

    fun e(tag: String, msg: String, t: Throwable? = null) {
        if (t == null) Log.e(tag, msg) else Log.e(tag, msg, t)
        put('E', tag, msg, t)
    }

    /** This package's log files, oldest first, after writing what is queued (up to [waitMs]). */
    fun files(waitMs: Long = 1000): List<File> {
        val f = file ?: return emptyList()
        val until = System.currentTimeMillis() + waitMs
        while ((queue.isNotEmpty() || pending.get() > 0) && System.currentTimeMillis() < until) Thread.sleep(20)
        return f.files()
    }

    private fun put(level: Char, tag: String, msg: String, t: Throwable?) {
        if (file == null) return
        if (!queue.offer(LogFile.line(System.currentTimeMillis(), level, tag, msg, t))) dropped.incrementAndGet()
    }

    private fun writer(f: LogFile) {
        val batch = ArrayList<String>(BATCH)
        while (true) {
            val first = queue.poll(60, TimeUnit.SECONDS) ?: continue
            pending.incrementAndGet()
            batch += first
            queue.drainTo(batch, BATCH - 1)
            val lost = dropped.getAndSet(0)
            if (lost > 0) batch += LogFile.line(System.currentTimeMillis(), 'W', "AppLog", "$lost lines dropped (queue full)", null)
            runCatching { f.append(batch) }.onFailure { Log.w("AppLog", "log file: $it") }
            batch.clear()
            pending.decrementAndGet()
        }
    }
}

/**
 * One package's log files: appends whole lines to `app-0.log` and, past [maxBytes], renames it to
 * `app-1.log` (replacing the older one). Plain java.io; unit-tested.
 */
class LogFile(private val dir: File, private val maxBytes: Long = MAX_BYTES) {
    private val current = File(dir, NAMES[0])
    private val older = File(dir, NAMES[1])

    @Synchronized
    fun append(lines: List<String>) {
        if (lines.isEmpty()) return
        dir.mkdirs()
        val bytes = lines.joinToString("") { if (it.endsWith('\n')) it else it + "\n" }.toByteArray()
        if (current.length() > 0 && current.length() + bytes.size > maxBytes) {
            older.delete()
            current.renameTo(older)
        }
        FileOutputStream(current, true).use { it.write(bytes) }
    }

    /** Oldest first; only files that exist. */
    fun files(): List<File> = listOf(older, current).filter { it.isFile && it.length() > 0 }

    companion object {
        const val DIR = "logs"
        const val MAX_BYTES = 256L * 1024
        /** Newest first: the names [LogProvider] serves. */
        val NAMES = listOf("app-0.log", "app-1.log")
        private const val MAX_MSG = 2000
        private const val STACK = 12

        /**
         * `2026-12-20T08:10:00.123Z W Tag: message`, then for a throwable its class and message and
         * up to 12 frames (and its causes'), indented. One line per entry otherwise: newlines in
         * [msg] become ` ⏎ `.
         */
        fun line(atMs: Long, level: Char, tag: String, msg: String, t: Throwable?): String = buildString {
            append(Instant.ofEpochMilli(atMs)).append(' ').append(level).append(' ').append(tag).append(": ")
            append(msg.take(MAX_MSG).replace("\r", "").replace("\n", " ⏎ "))
            var cause = t
            var depth = 0
            while (cause != null && depth < 4) {
                append(if (depth == 0) "\n    " else "\n    caused by ").append(cause.javaClass.name)
                cause.message?.let { append(": ").append(it.take(MAX_MSG).replace("\n", " ⏎ ")) }
                cause.stackTrace.take(STACK).forEach { append("\n        at ").append(it) }
                val next = cause.cause
                cause = if (next === cause) null else next
                depth++
            }
        }
    }
}
