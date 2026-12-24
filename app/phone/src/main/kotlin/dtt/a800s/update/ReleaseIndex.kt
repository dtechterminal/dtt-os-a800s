package dtt.a800s.update

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull

/** One APK of a release (`release.json` `app[]`), with its download URL from the GitHub release. */
@Serializable
data class AppRelease(
    val flavor: String,
    val packageName: String,
    val versionCode: Long,
    val versionName: String,
    val asset: String,
    val sha256: String,
    val size: Long,
    /** SHA-256 of the release signing certificate the APK must be signed with now (lower-case hex). */
    val certSha256: String,
    val url: String,
)

/** The camera package of a release (`release.json` `camera`). */
@Serializable
data class CameraRelease(
    val version: String,
    val counter: Int,
    val minCounter: Int,
    val asset: String,
    val sha256: String,
    val size: Long,
    val releaseKeyId: String,
    /** `reboot` or `service` (updater README "What an update can change"). */
    val scope: String,
    val url: String,
)

/** An add-on package of a release (`release.json` `addons[]`): only for a camera on exactly [version]. */
@Serializable
data class AddonRelease(
    /** `navd`: navigation. */
    val name: String,
    val version: String,
    val counter: Int,
    val asset: String,
    val sha256: String,
    val size: Long,
    val releaseKeyId: String,
    val url: String,
)

/** A release's index (`release.json`, format 1) with every usable entry resolved to its asset. */
@Serializable
data class ReleaseIndex(
    val tag: String,
    val version: String,
    val publishedAt: String? = null,
    val app: List<AppRelease> = emptyList(),
    val camera: CameraRelease? = null,
    val addons: List<AddonRelease> = emptyList(),
)

/** A GitHub release (`GET /repos/{slug}/releases/latest`): its tag and asset download URLs by name. */
data class GitHubRelease(val tag: String, val draft: Boolean, val prerelease: Boolean, val assets: Map<String, Asset>) {
    data class Asset(val url: String, val size: Long)
}

/**
 * Reads the GitHub release and its `release.json` (the CI publishes one per release):
 *
 * ```
 * {"format":1,"tag":"v1.2.0","version":"1.2.0","published_at":"…",
 *  "app":[{"flavor":"full","package":"dtt.a800s","version_code":10200,"version_name":"1.2.0",
 *          "asset":"dtt-a800s-full-1.2.0.apk","sha256":"<64 hex>","size":123,"cert_sha256":"<64 hex>"}, …],
 *  "camera":{"version":"1.2.0","counter":42,"min_counter":40,"asset":"dtt-dashcam-1.2.0.dttpkg",
 *            "sha256":"<64 hex>","size":123,"release_key_id":"<16 hex>","scope":"reboot"},
 *  "addons":[{"name":"navd","version":"1.2.0","counter":42,"asset":"dtt-navigation-1.2.0.dttpkg",
 *             "sha256":"<64 hex>","size":123,"release_key_id":"<16 hex>"}]}
 * ```
 *
 * Unknown fields are ignored. An unknown `format` ignores the whole release. An entry with a
 * missing or malformed field, or whose asset is not attached to the release, is dropped (and
 * named in [Parsed.problems]); the rest of the release still counts.
 */
object ReleaseIndexParser {
    const val INDEX_ASSET = "release.json"
    const val FORMAT = 1

    private val json = Json { ignoreUnknownKeys = true; isLenient = false }
    private val HEX64 = Regex("^[0-9a-f]{64}$")
    private val HEX16 = Regex("^[0-9a-f]{16}$")
    private val SAFE_NAME = Regex("^[A-Za-z0-9._+-]{1,200}$")
    private val SCOPES = setOf("reboot", "service")

    sealed interface Result {
        data class Parsed(val index: ReleaseIndex, val problems: List<String>) : Result
        data class Ignored(val reason: String) : Result
    }

    /** The GitHub API's release object; null when it is not one. */
    fun gitHubRelease(text: String): GitHubRelease? {
        val o = runCatching { json.parseToJsonElement(text) as? JsonObject }.getOrNull() ?: return null
        val tag = o.str("tag_name") ?: return null
        val assets = (o["assets"] as? JsonArray).orEmpty().mapNotNull { a ->
            val ao = a as? JsonObject ?: return@mapNotNull null
            val name = ao.str("name") ?: return@mapNotNull null
            val url = ao.str("browser_download_url")?.takeIf { it.startsWith("https://") } ?: return@mapNotNull null
            name to GitHubRelease.Asset(url, ao.long("size") ?: -1)
        }.toMap()
        return GitHubRelease(tag, o.bool("draft") == true, o.bool("prerelease") == true, assets)
    }

    fun parse(text: String, release: GitHubRelease): Result {
        val o = runCatching { json.parseToJsonElement(text) as? JsonObject }.getOrNull() ?: return Result.Ignored("release.json is not a JSON object")
        val format = o.int("format") ?: return Result.Ignored("release.json has no format")
        if (format != FORMAT) return Result.Ignored("release.json format $format is not known to this app")
        val version = o.str("version")?.takeIf { it.isNotBlank() } ?: return Result.Ignored("release.json has no version")
        val tag = o.str("tag") ?: release.tag
        val problems = mutableListOf<String>()
        fun asset(name: String?, size: Long, what: String): String? {
            if (name == null || !SAFE_NAME.matches(name) || name.startsWith(".")) { problems += "$what: bad asset name"; return null }
            val a = release.assets[name] ?: run { problems += "$what: $name is not attached to the release"; return null }
            if (a.size >= 0 && a.size != size) { problems += "$what: $name is ${a.size} bytes on GitHub, not $size"; return null }
            return a.url
        }
        val app = (o["app"] as? JsonArray).orEmpty().mapIndexedNotNull { i, e ->
            val a = e as? JsonObject ?: run { problems += "app[$i]: not an object"; return@mapIndexedNotNull null }
            val what = "app[$i]"
            val flavor = a.str("flavor")
            val pkg = a.str("package")
            val code = a.long("version_code")
            val name = a.str("version_name")
            val sha = a.str("sha256")?.lowercase()
            val size = a.long("size")
            val cert = a.str("cert_sha256")?.lowercase()
            when {
                flavor.isNullOrBlank() || pkg.isNullOrBlank() || name.isNullOrBlank() -> { problems += "$what: flavor, package or version_name missing"; null }
                code == null || code <= 0 -> { problems += "$what: bad version_code"; null }
                sha == null || !HEX64.matches(sha) -> { problems += "$what: bad sha256"; null }
                size == null || size <= 0 -> { problems += "$what: bad size"; null }
                cert == null || !HEX64.matches(cert) -> { problems += "$what: bad cert_sha256"; null }
                else -> asset(a.str("asset"), size, what)?.let { url -> AppRelease(flavor, pkg, code, name, a.str("asset")!!, sha, size, cert, url) }
            }
        }
        val camera = (o["camera"] as? JsonObject)?.let { c ->
            val what = "camera"
            val v = c.str("version")
            val counter = c.int("counter")
            val min = c.int("min_counter")
            val sha = c.str("sha256")?.lowercase()
            val size = c.long("size")
            val key = c.str("release_key_id")?.lowercase()
            val scope = c.str("scope")
            when {
                v.isNullOrBlank() -> { problems += "$what: no version"; null }
                counter == null || counter < 1 -> { problems += "$what: bad counter"; null }
                min == null || min < 0 || min > counter -> { problems += "$what: bad min_counter"; null }
                sha == null || !HEX64.matches(sha) -> { problems += "$what: bad sha256"; null }
                size == null || size <= 0 -> { problems += "$what: bad size"; null }
                key == null || !HEX16.matches(key) -> { problems += "$what: bad release_key_id"; null }
                scope !in SCOPES -> { problems += "$what: unknown scope $scope"; null }
                else -> asset(c.str("asset"), size, what)?.let { url -> CameraRelease(v, counter, min, c.str("asset")!!, sha, size, key, scope!!, url) }
            }
        }
        val addons = (o["addons"] as? JsonArray).orEmpty().mapIndexedNotNull { i, e ->
            val a = e as? JsonObject ?: run { problems += "addons[$i]: not an object"; return@mapIndexedNotNull null }
            val what = "addons[$i]"
            val name = a.str("name")
            val v = a.str("version")
            val counter = a.int("counter")
            val sha = a.str("sha256")?.lowercase()
            val size = a.long("size")
            val key = a.str("release_key_id")?.lowercase()
            when {
                name.isNullOrBlank() || v.isNullOrBlank() -> { problems += "$what: no name or version"; null }
                counter == null || counter < 1 -> { problems += "$what: bad counter"; null }
                sha == null || !HEX64.matches(sha) -> { problems += "$what: bad sha256"; null }
                size == null || size <= 0 -> { problems += "$what: bad size"; null }
                key == null || !HEX16.matches(key) -> { problems += "$what: bad release_key_id"; null }
                else -> asset(a.str("asset"), size, what)?.let { url -> AddonRelease(name, v, counter, a.str("asset")!!, sha, size, key, url) }
            }
        }
        return Result.Parsed(ReleaseIndex(tag, version, o.str("published_at"), app, camera, addons), problems)
    }

    private fun JsonObject.prim(k: String): JsonPrimitive? = this[k] as? JsonPrimitive
    private fun JsonObject.str(k: String): String? = prim(k)?.takeIf { it.isString }?.contentOrNull
    private fun JsonObject.long(k: String): Long? = prim(k)?.takeIf { !it.isString }?.longOrNull
    private fun JsonObject.int(k: String): Int? = prim(k)?.takeIf { !it.isString }?.intOrNull
    private fun JsonObject.bool(k: String): Boolean? = prim(k)?.takeIf { !it.isString }?.booleanOrNull
    private fun JsonArray?.orEmpty(): List<JsonElement> = this ?: emptyList()
}
