package dtt.a800s.update

import java.io.ByteArrayInputStream
import java.io.InputStream
import java.security.MessageDigest

/**
 * The simulated build's GitHub (`-Pdtt.camera=fake`): a release `v0.3.0` whose camera package
 * (DTT Dashcam 0.3.0, counter 3, from counter 1) goes to the simulated camera (0.2.4, counter 2), and
 * whose APK entries are never newer than the installed app, so nothing is installed. The package
 * is [size] filler bytes, served in ranges with a little delay so the progress shows. Nothing
 * leaves the phone.
 */
class FakeReleases(
    private val slug: String,
    private val size: Long = 6_200_000,
    private val chunkDelayMs: Long = 15,
    /** Answer 404 for `releases/latest` (no release yet), as the private repository does. */
    var noReleases: Boolean = false,
) : UpdateHttp {
    private val base = "https://simulated.invalid/$slug/releases/download/v0.3.0"
    private val pkgName = "dtt-dashcam-0.3.0.dttpkg"
    val sha256: String by lazy {
        val md = MessageDigest.getInstance("SHA-256")
        stream(0).use { s -> val b = ByteArray(64 * 1024); while (true) { val n = s.read(b); if (n < 0) break; md.update(b, 0, n) } }
        md.digest().joinToString("") { "%02x".format(it) }
    }
    private val etag = "\"simulated-v0.3.0\""

    private fun byteAt(i: Long): Int = ((i * 31 + (i ushr 9)) and 0xff).toInt()

    private fun stream(from: Long, delayMs: Long = 0): InputStream = object : InputStream() {
        var pos = from
        override fun read(): Int = if (pos >= size) -1 else byteAt(pos++)
        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (pos >= size) return -1
            if (delayMs > 0) Thread.sleep(delayMs)
            val n = minOf(len.toLong(), size - pos).toInt()
            for (k in 0 until n) b[off + k] = byteAt(pos + k).toByte()
            pos += n
            return n
        }
    }

    private fun releaseJson(): String = """
        {"format":1,"tag":"v0.3.0","version":"0.3.0","published_at":"2026-12-20T12:00:00Z",
         "app":[{"flavor":"full","package":"dtt.a800s","version_code":1,"version_name":"0.1.0","asset":"dtt-a800s-full-0.1.0.apk",
                 "sha256":"${"0".repeat(64)}","size":1,"cert_sha256":"${"0".repeat(64)}"}],
         "camera":{"version":"0.3.0","counter":3,"min_counter":1,"asset":"$pkgName","sha256":"$sha256","size":$size,
                   "release_key_id":"b5b793aaa3814bcc","scope":"reboot"}}
    """.trimIndent()

    override suspend fun get(url: String, headers: Map<String, String>): HttpReply = when {
        url.endsWith("/releases/latest") -> when {
            noReleases -> HttpReply(404, null)
            headers["If-None-Match"] == etag -> HttpReply(304, null, mapOf("etag" to etag))
            else -> HttpReply(200, """
                {"tag_name":"v0.3.0","draft":false,"prerelease":false,
                 "assets":[{"name":"release.json","size":0,"browser_download_url":"$base/release.json"},
                           {"name":"dtt-a800s-full-0.1.0.apk","size":1,"browser_download_url":"$base/dtt-a800s-full-0.1.0.apk"},
                           {"name":"$pkgName","size":$size,"browser_download_url":"$base/$pkgName"}]}
            """.trimIndent(), mapOf("etag" to etag))
        }
        url == "$base/release.json" -> HttpReply(200, releaseJson())
        else -> HttpReply(404, null)
    }

    override suspend fun open(url: String, from: Long, ifRange: String?): RangeResponse {
        val ok = url == "$base/$pkgName"
        val start = if (ok && from in 1 until size && (ifRange == null || ifRange == "\"pkg\"")) from else 0
        return object : RangeResponse {
            override val status = if (!ok) 404 else if (start > 0) 206 else 200
            override val etag = "\"pkg\""
            override val rangeStart: Long? = if (start > 0) start else null
            override val body: InputStream = if (ok) stream(start, chunkDelayMs) else ByteArrayInputStream(ByteArray(0))
            override fun close() = body.close()
        }
    }
}
