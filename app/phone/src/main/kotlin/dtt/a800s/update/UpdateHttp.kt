package dtt.a800s.update

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runInterruptible
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.TimeUnit

/** A small GET's answer. [headers] names are lower-case. */
data class HttpReply(val status: Int, val body: String?, val headers: Map<String, String> = emptyMap())

/** A download's response: 200 (whole file) or 206 (from [rangeStart]); the caller closes it. */
interface RangeResponse : Closeable {
    val status: Int
    val etag: String?
    /** The first byte of a 206 (`Content-Range: bytes N-…`). */
    val rangeStart: Long?
    val body: InputStream
}

/**
 * The phone's internet (its default network, never the camera link) for updates. Transport
 * failures throw [IOException].
 */
interface UpdateHttp {
    suspend fun get(url: String, headers: Map<String, String> = emptyMap()): HttpReply

    /** GET [url] from byte [from]: `Range` when [from] > 0, with `If-Range: [ifRange]` when known. */
    suspend fun open(url: String, from: Long, ifRange: String?): RangeResponse
}

/**
 * [UpdateHttp] over OkHttp. Redirects are followed (GitHub serves assets from a signed
 * `release-assets.githubusercontent.com` URL). A generic User-Agent with the app version (GitHub
 * refuses API requests without one); no token, no cookies, no cache.
 */
class OkHttpUpdateHttp(userAgent: String) : UpdateHttp {
    private val client = OkHttpClient.Builder()
        .connectTimeout(20, TimeUnit.SECONDS)
        .readTimeout(60, TimeUnit.SECONDS)
        .followRedirects(true)
        .followSslRedirects(false)
        .addNetworkInterceptor { chain -> chain.proceed(chain.request().newBuilder().header("User-Agent", userAgent).build()) }
        .build()

    override suspend fun get(url: String, headers: Map<String, String>): HttpReply = runInterruptible(Dispatchers.IO) {
        val request = Request.Builder().url(url).get().apply { headers.forEach { (k, v) -> header(k, v) } }.build()
        client.newCall(request).execute().use { r ->
            // Bodies of interest are a release (a few kB) and release.json; refuse anything huge.
            val body = if (r.isSuccessful) r.body?.let { b -> if (b.contentLength() > MAX_TEXT) throw IOException("body too large") else b.string() } else null
            HttpReply(r.code, body, r.headers.names().associate { it.lowercase() to (r.header(it) ?: "") })
        }
    }

    override suspend fun open(url: String, from: Long, ifRange: String?): RangeResponse = runInterruptible(Dispatchers.IO) {
        val request = Request.Builder().url(url).get().apply {
            // No transparent gzip: byte ranges must count the file's own bytes.
            header("Accept-Encoding", "identity")
            if (from > 0) {
                header("Range", "bytes=$from-")
                ifRange?.let { header("If-Range", it) }
            }
        }.build()
        val r = client.newCall(request).execute()
        OkRange(r)
    }

    private class OkRange(private val r: Response) : RangeResponse {
        override val status = r.code
        override val etag: String? = r.header("ETag")
        override val rangeStart: Long? = r.header("Content-Range")?.let { CONTENT_RANGE.find(it)?.groupValues?.get(1)?.toLongOrNull() }
        override val body: InputStream get() = r.body?.byteStream() ?: java.io.ByteArrayInputStream(ByteArray(0))
        override fun close() = r.close()
    }

    private companion object {
        const val MAX_TEXT = 1L shl 20
        val CONTENT_RANGE = Regex("""bytes\s+(\d+)-""")
    }
}
