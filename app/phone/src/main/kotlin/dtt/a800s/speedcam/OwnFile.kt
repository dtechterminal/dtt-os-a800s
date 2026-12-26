package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.io.BufferedInputStream
import java.io.File
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.time.Instant
import java.time.ZoneOffset
import java.util.zip.ZipException
import java.util.zip.ZipInputStream
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.sin

/**
 * Reads a `SpeedCam.txt`, the text file iGO, Navitel and their relatives take:
 * `[IDX,]X,Y,TYPE,SPEED,DIRTYPE,DIRECTION`, X being the longitude. The camera databases drivers
 * share are in it. Only the numbers matter, so the file's encoding does not.
 */
object SpeedCamTxt {
    /** [skipped]: rows that are not cameras (signs, bumps, police posts) or cannot be read. */
    data class Parsed(val cameras: List<Speedcam>, val skipped: Int, val facing: Facing)

    /** What the file's DIRECTION turned out to be ([facing]). */
    enum class Facing {
        /** The course of the traffic. */
        TRAFFIC,
        /** Against the traffic, towards the cars. */
        AGAINST,
        /** The file does not tell: its one-way cameras are taken to watch both ways. */
        UNKNOWN,
    }

    class NotAList : IOException("no camera rows")
    class TooLarge : IOException("too large")

    private const val MAX_BYTES = 64L shl 20
    private const val MAX_ROWS = 1_000_000
    /** Rows of the same camera (one per lane, or per kind of offence) are this close. */
    private const val SAME_M = 30.0

    private class Row(
        var lat: Double, var lon: Double, val type: String, var limit: Int?,
        /** The file's DIRECTION; null: all directions. */
        val dir: Double?,
        var both: Boolean,
    )

    /** The file, or the first text file in it when it is a ZIP. Does not close [input]. */
    fun read(input: InputStream, max: Int = SpeedcamLimits.MAX_CAMERAS): Parsed {
        val buffered = BufferedInputStream(input)
        buffered.mark(4)
        val zip = buffered.read() == 'P'.code && buffered.read() == 'K'.code
        buffered.reset()
        val text = if (!zip) buffered else {
            val z = ZipInputStream(buffered)
            try {
                while (true) {
                    val e = z.nextEntry ?: throw NotAList()
                    if (!e.isDirectory && e.name.substringAfterLast('.').lowercase() in setOf("txt", "csv")) break
                }
            } catch (e: IllegalArgumentException) { // a name in an old encoding
                throw ZipException(e.message)
            }
            z
        }
        return parse(Limited(text), max)
    }

    private fun parse(input: InputStream, max: Int): Parsed {
        var columns: List<Int>? = null
        val rows = ArrayList<Row>()
        var skipped = 0
        var lines = 0
        input.bufferedReader(Charsets.ISO_8859_1).forEachLine { raw ->
            val line = raw.substringBefore("//").trim()
            if (line.isEmpty() || line[0] == '#') return@forEachLine
            if (++lines > MAX_ROWS) throw TooLarge()
            val f = line.split(',', ';', '\t').map { it.trim() }
            header(f)?.let { columns = it; return@forEachLine }
            val row = row(f, columns ?: guess(f))
            if (row == null) skipped++ else rows += row
        }
        if (rows.isEmpty()) throw NotAList()
        val facing = facing(rows)
        val one = same(rows)
        val cams = if (one.size > max) opposite(one) else one
        return Parsed(
            cams.mapIndexed { i, r ->
                val bearing = r.dir?.let { if (facing == Facing.AGAINST) (it + 180) % 360 else it }
                Speedcam(
                    "f$i", SpeedcamConvert.round(r.lat, 6), SpeedcamConvert.round(r.lon, 6), r.type, r.limit, bearing,
                    bidirectional = r.both || bearing == null || facing == Facing.UNKNOWN, layer = LAYER,
                )
            },
            skipped, facing,
        )
    }

    /** Where X, Y, TYPE, SPEED, DIRTYPE and DIRECTION are, when [f] is the line that names them; -1: not there. */
    private fun header(f: List<String>): List<Int>? {
        val names = f.map { n -> n.uppercase().filter { it in 'A'..'Z' } } // without a byte-order mark
        val at = listOf("X", "Y", "TYPE", "SPEED", "DIRTYPE", "DIRECTION").map(names::indexOf)
        return at.takeIf { it.take(3).none { i -> i < 0 } }
    }

    /** Without that line: a whole number before the position is the row's own number. */
    private fun guess(f: List<String>): List<Int> {
        val first = if (f.size >= 7 && '.' !in f[0]) 1 else 0
        return List(6) { first + it }
    }

    private fun row(f: List<String>, at: List<Int>): Row? {
        fun number(i: Int) = f.getOrNull(at[i])?.toDoubleOrNull()?.takeIf { it.isFinite() }
        val lon = number(0) ?: return null
        val lat = number(1) ?: return null
        if (lat !in -90.0..90.0 || lon !in -180.0..180.0 || (lat == 0.0 && lon == 0.0)) return null
        val code = number(2)?.toInt() ?: return null
        val type = type(code) ?: return null
        val way = number(4)?.toInt() ?: 0
        val dir = if (way == 0) null else number(5)?.let { ((it % 360) + 360) % 360 }
        return Row(lat, lon, type, limit(code, number(3)?.toInt() ?: 0), dir, both = way == 2)
    }

    /**
     * 1-7 as iGO and Navitel have them; the rest from the extended files of speedcamonline.ru
     * and 7Ways. Everything else is no camera: a sign, a bump, a crossing, a police post. Codes
     * from 100 mean different things in different files and are left out unless they agree.
     */
    private fun type(code: Int): String? = when (code) {
        1, 12, 13, 192, 194, 203 -> "speed_fixed"
        2, 3 -> "red_light"
        4, 227 -> "average_speed"
        5, 7, 193, 199, 209 -> "mobile"
        else -> null
    }

    /**
     * The databases fill the field when a camera has no limit: 5 on red-light cameras, 160 on
     * those for lanes and belts. On mobile ones a number ending in 5 is a kind, not a limit.
     */
    private fun limit(code: Int, speed: Int): Int? = speed.takeIf { it in 10..150 && it % 5 == 0 && !(code == 5 && it % 10 == 5) }

    /**
     * Whether DIRECTION is the course of the traffic or points against it. Descriptions of the
     * format say the first; the Russian databases do the second (26 Dec 2026: 6,816 of 6,893
     * pairs in openSpeedcam's file). The wrong one would warn of the other carriageway's cameras
     * and stay silent at ours, so the file decides: where traffic keeps right, of two cameras
     * across a road from each other, each stands to the right of the traffic it watches.
     */
    private fun facing(rows: List<Row>): Facing {
        var traffic = 0
        var against = 0
        val grid = Grid()
        for (a in rows) {
            val dir = a.dir ?: continue
            if (a.both || !keepsRight(a.lat, a.lon)) continue
            grid.near(a) { b ->
                if (b.type == a.type && turn(dir, b.dir!!) >= 165) {
                    val east = (a.lon - b.lon) * metresPerLon(a.lat)
                    val north = (a.lat - b.lat) * M_PER_LAT
                    val h = Math.toRadians(dir)
                    val right = east * cos(h) - north * sin(h)
                    val along = east * sin(h) + north * cos(h)
                    if (abs(right) in 8.0..45.0 && abs(along) <= 30) if (right > 0) traffic++ else against++
                }
                false
            }
            grid.add(a)
        }
        val all = traffic + against
        return when {
            all < 10 -> Facing.UNKNOWN
            traffic >= 0.9 * all -> Facing.TRAFFIC
            against >= 0.9 * all -> Facing.AGAINST
            else -> Facing.UNKNOWN
        }
    }

    /** Europe and northern Asia without the British Isles, Cyprus, Malta and Japan: enough to judge a file by. */
    private fun keepsRight(lat: Double, lon: Double) =
        lat in 36.0..82.0 && lon in -12.0..128.0 && !(lat in 49.8..61.0 && lon < 1.8) && !(lat < 36.2 && lon in 14.0..15.0)

    /** One camera for the rows of the same type that are together and look the same way. */
    private fun same(rows: List<Row>): List<Row> {
        val grid = Grid()
        val out = ArrayList<Row>()
        for (r in rows) {
            val twin = grid.near(r) { q ->
                q.type == r.type && q.both == r.both && metres(q, r) <= SAME_M && when {
                    q.dir == null || r.dir == null -> q.dir == r.dir
                    r.both -> turn(q.dir, r.dir).let { it <= 30 || it >= 150 }
                    else -> turn(q.dir, r.dir) <= 30
                }
            }
            if (twin == null) {
                grid.add(r)
                out += r
            } else {
                twin.limit = listOfNotNull(twin.limit, r.limit).minOrNull()
            }
        }
        return out
    }

    /**
     * When there are too many for the camera: two that look opposite ways across one road, with
     * the same limit, become one between them that watches both. No warning is lost by it, and
     * all of Russia fits (84,634 rows, 45,336 cameras).
     */
    private fun opposite(rows: List<Row>): List<Row> {
        val grid = Grid()
        val gone = HashSet<Row>()
        for (r in rows) {
            val dir = r.dir
            if (dir == null || r.both) continue
            val other = grid.near(r) { q ->
                q !in gone && !q.both && q.type == r.type && metres(q, r) <= SAME_M && turn(q.dir!!, dir) >= 150 &&
                    (q.limit == r.limit || q.limit == null || r.limit == null)
            }
            if (other == null) {
                grid.add(r)
            } else {
                other.lat = (other.lat + r.lat) / 2
                other.lon = (other.lon + r.lon) / 2
                other.limit = other.limit ?: r.limit
                other.both = true
                gone += r
            }
        }
        return rows.filter { it !in gone }
    }

    /** Degrees between two directions, 0..180. */
    private fun turn(a: Double, b: Double): Double = abs((a - b + 540) % 360 - 180)

    private const val M_PER_LAT = 111_195.0
    private fun metresPerLon(lat: Double) = M_PER_LAT * cos(Math.toRadians(lat))
    private fun metres(a: Row, b: Row) = SpeedcamMerge.distanceM(a.lat, a.lon, b.lat, b.lon)

    /** Rows by cells of about 110 m (narrower from west to east in the north), so a look at nine is enough. */
    private class Grid {
        private val cells = HashMap<Long, MutableList<Row>>()
        private fun key(i: Long, j: Long) = (i shl 32) xor (j and 0xffffffffL)
        private fun at(v: Double) = floor(v * 1000).toLong()

        fun add(r: Row) {
            cells.getOrPut(key(at(r.lat), at(r.lon))) { ArrayList(1) }.add(r)
        }

        /** The first row around [r] that [wanted] takes. */
        inline fun near(r: Row, wanted: (Row) -> Boolean): Row? {
            for (i in -1L..1L) for (j in -1L..1L) {
                cells[key(at(r.lat) + i, at(r.lon) + j)]?.forEach { if (wanted(it)) return it }
            }
            return null
        }
    }

    /** Stops a file, or what a ZIP unpacks to, that is far larger than any camera list. */
    private class Limited(input: InputStream) : FilterInputStream(input) {
        private var left = MAX_BYTES
        override fun read(): Int = super.read().also { if (it >= 0) count(1) }
        override fun read(b: ByteArray, off: Int, len: Int): Int = super.read(b, off, len).also { if (it > 0) count(it) }
        private fun count(n: Int) {
            left -= n
            if (left < 0) throw TooLarge()
        }
    }

    /** The camera knows only `govt` and `osm`, and nothing depends on which. */
    const val LAYER = SpeedcamConvert.LAYER_OSM
}

/** The owner's file as the phone keeps it. */
@Serializable
data class OwnFileInfo(
    val name: String,
    val cameras: Int,
    val skipped: Int,
    /** The file does not tell which way its cameras look, so they warn both ways. */
    val bothWays: Boolean,
    val importedMs: Long,
    val sha256: String,
) {
    /** The day it was imported, `YYYY-MM-DD`. */
    val day: String get() = Instant.ofEpochMilli(importedMs).atZone(ZoneOffset.UTC).toLocalDate().toString()

    fun source() = SpeedcamSource(name, "", "from a file on this phone", day)
}

/** Why a file was not taken; the section words it. */
enum class OwnFileError { NOT_A_LIST, TOO_LARGE, UNREADABLE }

data class OwnFileState(val info: OwnFileInfo? = null, val busy: Boolean = false, val error: OwnFileError? = null)

/**
 * Speed cameras from a file the owner picked, for countries whose map data is thin. It is read on
 * the phone and goes nowhere but to the camera. [dir] keeps the cameras, not the file.
 */
class OwnCameras(
    private val dir: File,
    private val clock: () -> Long = System::currentTimeMillis,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val max: Int = SpeedcamLimits.MAX_CAMERAS,
) {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    private val mutex = Mutex()
    private val infoFile = File(dir, "own.json")
    private val listFile = File(dir, "own.csv")
    private val _state = MutableStateFlow(OwnFileState(readInfo()))
    val state: StateFlow<OwnFileState> = _state.asStateFlow()

    /** Takes the file [open] gives. One that is refused leaves the last one as it was. */
    suspend fun import(name: String, open: () -> InputStream?): Boolean = mutex.withLock {
        _state.update { it.copy(busy = true, error = null) }
        val error = try {
            withContext(io) { take(name, open) }
            null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            AppLog.w(TAG, "camera file not taken: ${e.javaClass.simpleName}")
            when (e) {
                is SpeedCamTxt.NotAList -> OwnFileError.NOT_A_LIST
                is SpeedCamTxt.TooLarge -> OwnFileError.TOO_LARGE
                else -> OwnFileError.UNREADABLE // the provider's own exceptions too
            }
        } finally {
            _state.update { it.copy(busy = false) }
        }
        _state.update { it.copy(error = error) }
        error == null
    }

    private fun take(name: String, open: () -> InputStream?) {
        val read = (open() ?: throw IOException("nothing to read")).use { SpeedCamTxt.read(it, max) }
        val text = read.cameras.joinToString("\n") { c ->
            listOf(c.id, c.lat, c.lon, c.type, c.limitKmh ?: "", c.bearingDeg ?: "", c.bidirectional).joinToString(",")
        }.toByteArray()
        val info = OwnFileInfo(
            name.trim().ifEmpty { "SpeedCam.txt" }, read.cameras.size, read.skipped,
            bothWays = read.facing == SpeedCamTxt.Facing.UNKNOWN && read.cameras.any { it.bearingDeg != null },
            importedMs = clock(), sha256 = CountryLists.sha256(text),
        )
        write(listFile, text)
        write(infoFile, json.encodeToString(OwnFileInfo.serializer(), info).toByteArray())
        _state.update { it.copy(info = info) }
        AppLog.i(TAG, "camera file: ${info.cameras} cameras, ${info.skipped} other rows, ${read.facing}")
    }

    suspend fun remove() = mutex.withLock {
        withContext(io) {
            infoFile.delete()
            listFile.delete()
        }
        _state.value = OwnFileState()
    }

    /** Its cameras; empty without a file. Blocking. */
    fun cameras(): List<Speedcam> {
        if (_state.value.info == null || !listFile.isFile) return emptyList()
        return listFile.readLines().mapNotNull { l ->
            val f = l.split(',')
            if (f.size != 7) return@mapNotNull null
            Speedcam(f[0], f[1].toDouble(), f[2].toDouble(), f[3], f[4].toIntOrNull(), f[5].toDoubleOrNull(), f[6].toBoolean(), SpeedCamTxt.LAYER)
        }
    }

    private fun readInfo(): OwnFileInfo? =
        runCatching { if (infoFile.isFile && listFile.isFile) json.decodeFromString(OwnFileInfo.serializer(), infoFile.readText()) else null }.getOrNull()

    private fun write(f: File, bytes: ByteArray) {
        dir.mkdirs()
        val tmp = File(dir, f.name + ".tmp")
        tmp.writeBytes(bytes)
        if (!tmp.renameTo(f)) {
            tmp.copyTo(f, overwrite = true)
            tmp.delete()
        }
    }

    private companion object {
        const val TAG = "OwnCameras"
    }
}
