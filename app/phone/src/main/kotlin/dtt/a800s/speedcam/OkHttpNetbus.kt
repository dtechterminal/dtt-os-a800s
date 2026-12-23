package dtt.a800s.speedcam

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runInterruptible
import okhttp3.OkHttpClient
import okhttp3.Request
import java.time.ZonedDateTime
import java.time.format.DateTimeFormatter
import java.util.concurrent.TimeUnit

/**
 * [NetbusHttp] over OkHttp (already in the app for MapLibre). The phone's default network, never
 * the camera link. A generic User-Agent with the app version only; no cookies, no cache (the
 * phone keeps its own copies and validators). OkHttp asks for gzip and unzips transparently.
 */
class OkHttpNetbus(userAgent: String, callTimeoutMin: Long = 3) : NetbusHttp {
    private val client = OkHttpClient.Builder()
        .connectTimeout(20, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .callTimeout(callTimeoutMin, TimeUnit.MINUTES)
        .followRedirects(true)
        .addNetworkInterceptor { chain -> chain.proceed(chain.request().newBuilder().header("User-Agent", userAgent).build()) }
        .build()

    override suspend fun <T> get(url: String, headers: Map<String, String>, read: (java.io.InputStream) -> T): HttpAnswer<T> =
        runInterruptible(Dispatchers.IO) {
            val request = Request.Builder().url(url).get().apply { headers.forEach { (k, v) -> header(k, v) } }.build()
            client.newCall(request).execute().use { r ->
                when {
                    r.code == 304 -> HttpAnswer.NotModified
                    r.isSuccessful -> HttpAnswer.Ok(read(r.body!!.byteStream()), Validators(r.header("ETag"), r.header("Last-Modified")))
                    else -> HttpAnswer.Failed(r.code, retryAfterS(r.header("Retry-After")))
                }
            }
        }

    companion object {
        /** `Retry-After` in seconds or as an HTTP date. */
        fun retryAfterS(v: String?, nowMs: Long = System.currentTimeMillis()): Long? {
            val t = v?.trim() ?: return null
            t.toLongOrNull()?.let { return it.coerceAtLeast(0) }
            return runCatching { (ZonedDateTime.parse(t, DateTimeFormatter.RFC_1123_DATE_TIME).toInstant().toEpochMilli() - nowMs) / 1000 }
                .getOrNull()?.coerceAtLeast(0)
        }
    }
}
