package dtt.a800s.car

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.EOFException

/**
 * The link between the two packages (README "Android Auto"): "A800S live" (dtt.a800s.live) has
 * no camera link of its own. It opens a pipe from the full app's [LiveBridgeProvider] and reads
 * records from it:
 * - `feed/<side>`: one live view. The full app runs [RearViewFeed] (reconnects, heat, stills)
 *   and sends its frames, its status and the status line; the live app decodes and draws.
 * - `session`: while the car app's session lives: car alerts and toasts, and the full app holds
 *   the camera link ([dtt.a800s.connection.Want.CAR]).
 * Closing the pipe ends it; [Rec.Ping] every [PING_MS] lets the writer notice a reader that died.
 * Lock clip is a `call` ([MARK]).
 */
object LiveWire {
    const val AUTHORITY = "dtt.a800s.live.bridge"
    const val FULL_PACKAGE = "dtt.a800s"
    const val PERMISSION = "dtt.a800s.permission.LIVE_BRIDGE"
    const val SESSION = "session"
    const val MARK = "mark"

    /** A `call` that answers the full app's language ([TEXT]: `I18n.lang`). */
    const val LANGUAGE = "language"
    const val TEXT = "text"
    const val PING_MS = 2_000L

    /**
     * Wire version the reader asks for as `?v=` on the path. Version 2 adds [Rec.Overlay] on the
     * session pipe. A full app sends a record only to readers that asked for its version (an
     * older reader fails on an unknown record), and an older full app ignores the query, so
     * mixed builds keep working without the new records.
     */
    const val VERSION = 2

    /** The session pipe's path with this reader's [VERSION]. */
    val SESSION_PATH = "$SESSION?v=$VERSION"

    /** The wire version a reader asked for (1 when it didn't say). */
    fun versionOf(query: String?): Int =
        query.orEmpty().split('&').firstNotNullOfOrNull { kv -> kv.takeIf { it.startsWith("v=") }?.substring(2)?.toIntOrNull() } ?: 1

    /** Largest record accepted: a 4K key frame is well under this. */
    const val MAX_BYTES = 16 shl 20

    fun feedPath(side: CameraSide) = "feed/${side.wire}"

    fun sideOf(path: String): CameraSide? =
        path.removePrefix("/").takeIf { it.startsWith("feed/") }?.substringAfter('/')?.let { w -> CameraSide.entries.firstOrNull { it.wire == w } }

    sealed interface Rec {
        data class Frame(val frame: LiveFrame) : Rec
        /** [dtt.a800s.live.LiveFrameSink.stop]: the stream ended, keep the last picture. */
        data object SinkStop : Rec
        data class Status(val live: Boolean, val note: String?, val still: ByteArray?) : Rec {
            override fun equals(other: Any?) = other is Status && live == other.live && note == other.note && still.contentEqualsNullable(other.still)
            override fun hashCode() = 31 * live.hashCode() + note.hashCode()
        }
        data class Line(val text: String) : Rec
        data class Alert(val alert: CarAlert) : Rec
        data class Cancel(val kind: CarAlert.Kind) : Rec
        data class Toast(val text: String) : Rec
        data object Ping : Rec
        /** Version 2, session pipe: the car overlay's camera state ([CarOverlay]). */
        data class Overlay(val speedKmh: Int?, val rec: String) : Rec
    }

    private const val META = 1
    private const val INIT = 2
    private const val MEDIA = 3
    private const val END = 4
    private const val STOP = 5
    private const val STATUS = 6
    private const val LINE = 7
    private const val ALERT = 8
    private const val CANCEL = 9
    private const val TOAST = 10
    private const val PING = 11
    private const val OVERLAY = 12

    fun write(out: DataOutputStream, r: Rec) {
        when (r) {
            is Rec.Frame -> when (val f = r.frame) {
                is LiveFrame.Meta -> { out.writeByte(META); out.writeUTF(f.codec); out.writeInt(f.width); out.writeInt(f.height); out.writeUTF(f.format) }
                is LiveFrame.Init -> { out.writeByte(INIT); bytes(out, f.bytes) }
                is LiveFrame.Media -> { out.writeByte(MEDIA); out.writeBoolean(f.keyFrame); bytes(out, f.bytes) }
                is LiveFrame.End -> { out.writeByte(END); out.writeUTF(f.code); out.writeUTF(f.message) }
            }
            Rec.SinkStop -> out.writeByte(STOP)
            is Rec.Status -> {
                out.writeByte(STATUS); out.writeBoolean(r.live); text(out, r.note)
                out.writeBoolean(r.still != null); r.still?.let { bytes(out, it) }
            }
            is Rec.Line -> { out.writeByte(LINE); out.writeUTF(r.text) }
            is Rec.Alert -> { out.writeByte(ALERT); out.writeUTF(r.alert.kind.name); out.writeUTF(r.alert.title); out.writeUTF(r.alert.text); out.writeBoolean(r.alert.realert) }
            is Rec.Cancel -> { out.writeByte(CANCEL); out.writeUTF(r.kind.name) }
            is Rec.Toast -> { out.writeByte(TOAST); out.writeUTF(r.text) }
            Rec.Ping -> out.writeByte(PING)
            is Rec.Overlay -> { out.writeByte(OVERLAY); out.writeInt(r.speedKmh ?: -1); out.writeUTF(r.rec) }
        }
        out.flush()
    }

    /** The next record; null at the end of the stream. Unknown records (a newer full app) are an error. */
    fun read(inp: DataInputStream): Rec? {
        val type = try { inp.readUnsignedByte() } catch (_: EOFException) { return null }
        return when (type) {
            META -> Rec.Frame(LiveFrame.Meta(inp.readUTF(), inp.readInt(), inp.readInt(), inp.readUTF()))
            INIT -> Rec.Frame(LiveFrame.Init(bytes(inp)))
            MEDIA -> { val key = inp.readBoolean(); Rec.Frame(LiveFrame.Media(bytes(inp), key)) }
            END -> Rec.Frame(LiveFrame.End(inp.readUTF(), inp.readUTF()))
            STOP -> Rec.SinkStop
            STATUS -> Rec.Status(inp.readBoolean(), text(inp), if (inp.readBoolean()) bytes(inp) else null)
            LINE -> Rec.Line(inp.readUTF())
            ALERT -> Rec.Alert(CarAlert(CarAlert.Kind.valueOf(inp.readUTF()), inp.readUTF(), inp.readUTF(), inp.readBoolean()))
            CANCEL -> Rec.Cancel(CarAlert.Kind.valueOf(inp.readUTF()))
            TOAST -> Rec.Toast(inp.readUTF())
            PING -> Rec.Ping
            OVERLAY -> Rec.Overlay(inp.readInt().takeIf { it >= 0 }, inp.readUTF())
            else -> throw java.io.IOException("unknown record $type")
        }
    }

    private fun bytes(out: DataOutputStream, b: ByteArray) { out.writeInt(b.size); out.write(b) }

    private fun bytes(inp: DataInputStream): ByteArray {
        val n = inp.readInt()
        if (n < 0 || n > MAX_BYTES) throw java.io.IOException("record of $n bytes")
        return ByteArray(n).also(inp::readFully)
    }

    private fun text(out: DataOutputStream, s: String?) { out.writeBoolean(s != null); s?.let(out::writeUTF) }

    private fun text(inp: DataInputStream): String? = if (inp.readBoolean()) inp.readUTF() else null

    private fun ByteArray?.contentEqualsNullable(o: ByteArray?) = if (this == null) o == null else o != null && contentEquals(o)
}

/**
 * How "A800S live" retries the full app's pipe ([RemoteLiveView]). A pipe that ends is most often
 * the full app restarting (killed, crashed, updated): it is back within a second or two, so the
 * first tries come quickly and only say "Reconnecting…"; the reason ("Open the A800S app…")
 * shows once a few tries in a row have failed. [failures]: tries in a row that read nothing.
 */
object BridgeRetry {
    /** 0.25 s, 1 s, then every 2 s. */
    fun delayMs(failures: Int): Long = when {
        failures <= 0 -> 250
        failures == 1 -> 1_000
        else -> 2_000
    }

    fun words(why: String, failures: Int): String = if (failures < 2) RearViewPolicy.RECONNECTING else why
}
