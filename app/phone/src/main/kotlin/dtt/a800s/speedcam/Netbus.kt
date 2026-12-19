package dtt.a800s.speedcam

import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.encoding.CompositeDecoder
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.decodeFromStream
import kotlinx.serialization.json.doubleOrNull
import java.io.InputStream

/**
 * netbus.in's public speed-camera files (no API; static JSON linked from the site). Checked on
 * 20 Dec 2026: `attribution.json` names the layers, their licences, dates and counts, and the
 * OSM records the government layer supersedes; each layer file has the same header and a
 * `records` array. The server sends a weak `ETag` and honours `If-None-Match` (304); there is no
 * `Last-Modified`, and `Cache-Control: public, max-age=3600`.
 *
 * Terms (netbus.in/terms): free for personal and business use, no resale of the data, no
 * flooding. So each phone fetches for itself at most once a day, conditionally, and the data
 * never leaves the phone except to its own camera.
 */
object Netbus {
    const val BASE = "https://netbus.in/drive-data/enforcement/"
    const val ATTRIBUTION = "attribution.json"
    const val LAYER_OSM = "osm"
    const val LAYER_GOVT = "govt_verified"

    /** The layers this app understands, with the file each one had on 20 Dec 2026. */
    val KNOWN_LAYERS: Map<String, String> = linkedMapOf(LAYER_GOVT to "cameras_govt_verified.json", LAYER_OSM to "cameras_osm.json")

    private val SAFE_FILE = Regex("[A-Za-z0-9_-]{1,64}\\.json")

    /** The file of [layer]: what `attribution.json` names when it is a plain file name in the same folder, else the known one. */
    fun fileOf(layer: NetbusLayerInfo): String? =
        layer.file?.takeIf { SAFE_FILE.matches(it) } ?: KNOWN_LAYERS[layer.layer]

    @OptIn(ExperimentalSerializationApi::class)
    private val json = Json {
        ignoreUnknownKeys = true
        coerceInputValues = true
        explicitNulls = false
    }

    /** Reads `attribution.json`. Throws on JSON that is not one. */
    @OptIn(ExperimentalSerializationApi::class)
    fun readAttribution(input: InputStream): NetbusAttribution = json.decodeFromStream(NetbusAttribution.serializer(), input)

    /**
     * Reads a layer file from the stream, one record at a time: each record's JSON is turned into
     * a small [NetbusRecord] and dropped, so memory holds the records, never the document's tree.
     * A malformed record is counted in [NetbusLayerFile.skipped], not fatal.
     */
    @OptIn(ExperimentalSerializationApi::class)
    fun readLayer(input: InputStream): NetbusLayerFile = json.decodeFromStream(NetbusLayerFile.serializer(), input)
}

@Serializable
data class NetbusAttribution(
    val updated: String? = null,
    val layers: List<NetbusLayerInfo> = emptyList(),
    @SerialName("runtime_suppression") val suppression: NetbusSuppression? = null,
)

@Serializable
data class NetbusLayerInfo(
    val layer: String,
    val license: String? = null,
    @SerialName("license_url") val licenseUrl: String? = null,
    val attribution: String? = null,
    @SerialName("source_url") val sourceUrl: String? = null,
    val file: String? = null,
    val snapshot: String? = null,
    val count: Int? = null,
)

@Serializable
data class NetbusSuppression(
    /** OSM records that a government record replaces (netbus applies this list in its own app). */
    @SerialName("osm_ids_superseded_by_govt") val osmIdsSupersededByGovt: List<String> = emptyList(),
)

@Serializable
data class NetbusLayerFile(
    val layer: String? = null,
    val license: String? = null,
    val attribution: String? = null,
    val snapshot: String? = null,
    @Serializable(with = RecordListSerializer::class) val records: RecordList = RecordList(emptyList(), 0),
) {
    val skipped: Int get() = records.skipped
}

/** A layer's usable records, and how many were not. */
class RecordList(val records: List<NetbusRecord>, val skipped: Int)

/**
 * One netbus record, with the fields the camera needs. Fields seen on 20 Dec 2026: `id, lat, lon,
 * type, speed_limit_kmh, bearing, bidirectional, road_name, state, source, confidence, status,
 * last_verified, provenance` (and `zone_id` on average-speed records).
 */
data class NetbusRecord(
    val id: String,
    val lat: Double,
    val lon: Double,
    val type: String?,
    val speedLimitKmh: Double?,
    val bearing: Double?,
    val bidirectional: Boolean,
    val status: String?,
) {
    companion object {
        /** The record in [e], or null when it lacks an id or a position. Numbers given as strings are accepted. */
        fun from(e: JsonElement): NetbusRecord? {
            val o = e as? JsonObject ?: return null
            val id = o.text("id")?.trim()?.takeIf { it.isNotEmpty() } ?: return null
            val lat = o.number("lat") ?: return null
            val lon = o.number("lon") ?: return null
            val bidirectional = (o["bidirectional"] as? JsonPrimitive)?.let { it.booleanOrNull ?: it.content.equals("true", ignoreCase = true) } ?: false
            return NetbusRecord(id, lat, lon, o.text("type"), o.number("speed_limit_kmh"), o.number("bearing"), bidirectional, o.text("status"))
        }

        private fun JsonObject.text(key: String): String? = (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

        private fun JsonObject.number(key: String): Double? =
            (this[key] as? JsonPrimitive)?.let { p -> if (p.isString) p.content.trim().toDoubleOrNull() else p.doubleOrNull }?.takeIf { it.isFinite() }
    }
}

/** Decodes a `records` array element by element (see [Netbus.readLayer]). Read-only. */
object RecordListSerializer : KSerializer<RecordList> {
    private val elements = ListSerializer(JsonElement.serializer())
    override val descriptor: SerialDescriptor = elements.descriptor

    override fun deserialize(decoder: Decoder): RecordList {
        val out = ArrayList<NetbusRecord>()
        var skipped = 0
        val d = decoder.beginStructure(descriptor)
        while (true) {
            val i = d.decodeElementIndex(descriptor)
            if (i == CompositeDecoder.DECODE_DONE) break
            val e = d.decodeSerializableElement(descriptor, i, JsonElement.serializer())
            NetbusRecord.from(e)?.let(out::add) ?: skipped++
        }
        d.endStructure(descriptor)
        return RecordList(out, skipped)
    }

    override fun serialize(encoder: Encoder, value: RecordList) = throw UnsupportedOperationException("netbus records are only read")
}
