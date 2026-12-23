package dtt.a800s.update

import java.io.ByteArrayInputStream
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest

/** A scripted GitHub for the updater's tests: the API answer, release.json and asset bytes with ranges. */
class FakeGitHub(val slug: String = "dtechterminal/dtt-os-a800s") : UpdateHttp {
    val latest = "https://api.github.com/repos/$slug/releases/latest"
    val base = "https://github.com/$slug/releases/download/v1.2.0"

    /** The API's answer for `releases/latest` (status, body, headers). Null body: built from [assets]. */
    var latestStatus = 200
    var latestHeaders: Map<String, String> = mapOf("etag" to "\"r1\"")
    var releaseJson: String? = null
    val assets = linkedMapOf<String, ByteArray>()

    /** Cut an asset download after this many bytes (an IOException, as a dropped network). */
    var dropAfter: Long? = null
    /** Answer 200 instead of 206 to a range request (a server without ranges). */
    var ignoreRange = false
    var assetEtag = "\"a1\""

    val gets = mutableListOf<Pair<String, Map<String, String>>>()
    val opens = mutableListOf<Triple<String, Long, String?>>()

    fun url(name: String) = "$base/$name"

    fun releaseApiJson(tag: String = "v1.2.0"): String {
        val list = (listOfNotNull(releaseJson?.let { "release.json" to it.length.toLong() }) + assets.map { it.key to it.value.size.toLong() })
            .joinToString(",") { (n, size) -> """{"name":"$n","size":$size,"browser_download_url":"${url(n)}","extra":"ignored"}""" }
        return """{"tag_name":"$tag","draft":false,"prerelease":false,"assets":[$list],"author":{"login":"x"}}"""
    }

    override suspend fun get(url: String, headers: Map<String, String>): HttpReply {
        gets += url to headers
        return when (url) {
            latest -> when {
                latestStatus != 200 -> HttpReply(latestStatus, null, latestHeaders)
                headers["If-None-Match"] != null && headers["If-None-Match"] == latestHeaders["etag"] -> HttpReply(304, null, latestHeaders)
                else -> HttpReply(200, releaseApiJson(), latestHeaders)
            }
            url("release.json") -> releaseJson?.let { HttpReply(200, it) } ?: HttpReply(404, null)
            else -> HttpReply(404, null)
        }
    }

    override suspend fun open(url: String, from: Long, ifRange: String?): RangeResponse {
        opens += Triple(url, from, ifRange)
        val name = url.removePrefix("$base/")
        val bytes = assets[name]
        val ranged = bytes != null && from > 0 && !ignoreRange && (ifRange == null || ifRange == assetEtag)
        val start = if (ranged) from.toInt() else 0
        val cut = dropAfter
        return object : RangeResponse {
            override val status = if (bytes == null) 404 else if (ranged) 206 else 200
            override val etag = assetEtag
            override val rangeStart: Long? = if (ranged) from else null
            override val body: InputStream = if (bytes == null) ByteArrayInputStream(ByteArray(0)) else object : InputStream() {
                var pos = start
                override fun read(): Int {
                    if (cut != null && pos >= cut) throw IOException("dropped")
                    return if (pos >= bytes.size) -1 else bytes[pos++].toInt() and 0xff
                }
                override fun read(b: ByteArray, off: Int, len: Int): Int {
                    if (cut != null && pos >= cut) throw IOException("dropped")
                    if (pos >= bytes.size) return -1
                    var n = minOf(len, bytes.size - pos, 4096)
                    if (cut != null) n = minOf(n.toLong(), cut - pos).toInt()
                    System.arraycopy(bytes, pos, b, off, n)
                    pos += n
                    return n
                }
            }
            override fun close() = Unit
        }
    }

    companion object {
        fun sha(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }
        fun bytes(n: Int, seed: Int = 1) = ByteArray(n) { ((it * 31 + seed * 7) and 0xff).toByte() }
        val CERT_DEBUG = "d".repeat(64)
        val CERT_RELEASE = "e".repeat(64)

        /** A release.json for [apk] (flavour full, package dtt.a800s) and [pkg] (camera). */
        fun releaseJson(
            apk: ByteArray?, pkg: ByteArray?, versionCode: Long = 10200, counter: Int = 42, minCounter: Int = 40,
            format: Int = 1, cert: String = CERT_RELEASE, extra: String = "",
        ): String {
            val app = apk?.let {
                """[{"flavor":"full","package":"dtt.a800s","version_code":$versionCode,"version_name":"1.2.0","asset":"dtt-a800s-full-1.2.0.apk",
                   "sha256":"${sha(it)}","size":${it.size},"cert_sha256":"$cert","new_field":true}]"""
            } ?: "[]"
            val camera = pkg?.let {
                """{"version":"1.2.0","counter":$counter,"min_counter":$minCounter,"asset":"dtt-dashcam-1.2.0.dttpkg","sha256":"${sha(it)}",
                   "size":${it.size},"release_key_id":"b5b793aaa3814bcc","scope":"reboot","notes":"x"}"""
            } ?: "null"
            return """{"format":$format,"tag":"v1.2.0","version":"1.2.0","published_at":"2026-12-20T12:00:00Z","app":$app,"camera":$camera$extra}"""
        }
    }
}
