package dtt.a800s.camera

import dtt.a800s.camera.logic.Base45
import dtt.a800s.camera.logic.ClipNames
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.PairingQr
import dtt.a800s.camera.logic.PairingQrException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.double
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.testng.SkipException
import org.testng.annotations.Test
import java.io.File
import java.time.LocalDateTime
import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlin.test.fail

/**
 * The app's placeholder parsers against the shared contract vectors (contracts/vectors, API §16),
 * so they cannot drift from dtt-core before core replaces them.
 */
class VectorsTest {
    private fun load(name: String): JsonObject {
        val dir = System.getProperty("dtt.vectors") ?: throw SkipException("dtt.vectors not set")
        val f = File(dir, name)
        if (!f.isFile) throw SkipException("missing $f")
        return Json.parseToJsonElement(f.readText()).jsonObject
    }

    private val JsonElement?.str: String? get() = if (this == null || this is JsonNull) null else jsonPrimitive.content

    @Test
    fun clipNamesParse() {
        val cases = load("clip_names.json")["parse"]!!.jsonArray
        assertTrue(cases.size >= 20)
        for (c in cases) {
            val o = c.jsonObject
            val name = o["name"].str!!
            val v1 = o["v1"]!!.jsonObject
            val r = ClipNames.parse(name)
            if (v1["valid"]!!.jsonPrimitive.boolean) {
                val p = (r as? ClipNames.Result.Valid)?.clip ?: fail("$name: expected valid, got $r")
                assertEquals(v1["type"].str, p.type, name)
                assertEquals(v1["category"].str, p.category?.wire, name)
                assertEquals(LocalDateTime.parse(v1["local_time"].str), p.localTime, name)
                assertEquals(v1["index"]!!.jsonPrimitive.int, p.index, name)
                assertEquals(v1["camera"].str, p.camera.wire, name)
                assertEquals(v1["ext"].str, p.ext, name)
                assertEquals(v1["clip_id"].str, p.clipId, name)
            } else {
                assertEquals(ClipNames.Result.Invalid(v1["error"].str!!), r, name)
            }
        }
    }

    @Test
    fun clipNamesFormat() {
        for (c in load("clip_names.json")["format"]!!.jsonArray) {
            val parts = c.jsonObject["parts"]!!.jsonObject
            val result = runCatching {
                val time = runCatching { LocalDateTime.parse(parts["local_time"].str) }.getOrElse { throw IllegalArgumentException("local_time") }
                val camera = CameraSide.fromWire(parts["camera"].str!!) ?: throw IllegalArgumentException("camera")
                ClipNames.format(parts["type"].str!!, time, parts["index"]!!.jsonPrimitive.int, camera, parts["ext"].str!!)
            }
            val expected = c.jsonObject["expected"].str
            if (expected != null) {
                assertEquals(expected, result.getOrThrow())
            } else {
                assertEquals(c.jsonObject["expected_error"].str, result.exceptionOrNull()?.message, parts.toString())
            }
        }
    }

    @Test
    fun gpsLines() {
        val doc = load("gps_lines.json")
        val tol = doc["float_tolerance"]?.jsonPrimitive?.double ?: 1e-9
        fun near(e: JsonElement?, a: Double?, what: String) {
            if (e == null || e is JsonNull) { assertEquals(null, a, what); return }
            val x = e.jsonPrimitive.double
            assertTrue(a != null && abs(x - a) <= tol, "$what: expected $x, got $a")
        }
        for (c in doc["cases"]!!.jsonArray) {
            val line = c.jsonObject["line"].str!!
            val v1 = c.jsonObject["v1"]!!.jsonObject
            val r = GpsLines.parse(line)
            when (v1["kind"].str) {
                "empty" -> assertEquals(GpsLines.Line.Empty, r, line)
                "header" -> assertEquals(GpsLines.Line.Header(v1["version"].str!!), r, line)
                "nofix" -> assertEquals(GpsLines.Line.NoFix(v1["status"].str!!), r, line)
                "invalid" -> assertEquals(GpsLines.Line.Invalid(v1["error"].str!!), r, line)
                "point" -> {
                    val p = r as? GpsLines.Line.Point ?: fail("$line: expected a point, got $r")
                    assertEquals(v1["t"]!!.jsonPrimitive.long, p.t, line)
                    near(v1["lat"], p.lat, "$line lat")
                    near(v1["lon"], p.lon, "$line lon")
                    near(v1["speed"], p.speed, "$line speed")
                    near(v1["heading"], p.heading, "$line heading")
                    val aux = v1["aux"] as JsonArray
                    aux.forEachIndexed { i, e -> near(e, p.aux[i], "$line aux$i") }
                    assertEquals(v1["clip"].str, p.clip, line)
                }
                else -> fail("unknown kind in $line")
            }
        }
    }

    @Test
    fun pairingQrPayloads() {
        val doc = load("pairing_qr.json")
        for (c in doc["base45_rfc9285"]!!.jsonArray) {
            val plain = c.jsonObject["plain_utf8"].str!!
            val b45 = c.jsonObject["base45"].str!!
            assertEquals(b45, Base45.encode(plain.toByteArray()), plain)
            assertEquals(plain, Base45.decode(b45)?.decodeToString(), b45)
        }
        val valid = doc["valid"]!!.jsonArray
        assertTrue(valid.size >= 3)
        for (c in valid) {
            val o = c.jsonObject
            val name = o["name"].str!!
            val payload = o["payload"].str!!
            val e = o["expected"]!!.jsonObject
            val qr = PairingQr.parse(payload)
            assertEquals(e["camera_id"].str, qr.cameraId, name)
            assertEquals(e["secret_hex"].str, qr.secret.joinToString("") { "%02x".format(it) }, name)
            assertEquals(e["bssid"].str, qr.bssid, name)
            assertEquals(e["security"].str, qr.security.wire, name)
            assertEquals(e["ssid"].str, qr.ssid, name)
            assertEquals(e["passphrase"].str, qr.passphrase, name)
            assertEquals(e["ssid_suffix"].str, qr.ssidSuffix, name)
            assertEquals(payload, qr.encode(), "$name: the app writes the same payload (the simulated camera's QR)")
        }
        val reject = doc["reject"]!!.jsonArray
        assertTrue(reject.size >= 10)
        for (c in reject) {
            val o = c.jsonObject
            val name = o["name"].str!!
            val err = try {
                PairingQr.parse(o["payload"].str!!)
                fail("$name: accepted")
            } catch (x: PairingQrException) {
                x.reason.wire
            }
            assertEquals(o["error"].str, err, name)
        }
    }
}
