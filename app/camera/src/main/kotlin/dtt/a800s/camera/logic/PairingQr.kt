package dtt.a800s.camera.logic

import dtt.a800s.camera.HotspotSecurity

/**
 * The pairing QR code on the camera display (UI-12, API §3.1): `DTT1:` + Base45 (RFC 9285) of
 * `camera_id`(8) ‖ secret(16) ‖ BSSID(6) ‖ security(1) ‖ SSID length(1) ‖ SSID ‖ passphrase
 * length(1) ‖ passphrase.
 *
 * The app parses it to find and join the camera (exact SSID and BSSID, the passphrase). The
 * scanned text itself goes to dtt-core, which parses it again and uses the secret as the SPAKE2
 * password; the simulated camera uses [secret] directly. Checked against
 * `contracts/vectors/pairing_qr.json`.
 */
class PairingQr(
    val cameraId: String,
    val secret: ByteArray,
    val bssid: String,
    val security: HotspotSecurity,
    val ssid: String,
    val passphrase: String,
) {
    /** The last four characters of the SSID, as the camera display shows them. */
    val ssidSuffix: String get() = ssid.takeLast(4)

    override fun toString(): String = "PairingQr(camera=$cameraId, ssid=$ssid, bssid=$bssid, security=${security.wire}, secrets=<redacted>)"

    /** The payload text (`DTT1:` + Base45). */
    fun encode(): String {
        val ssidBytes = ssid.toByteArray(Charsets.UTF_8)
        val pass = passphrase.toByteArray(Charsets.US_ASCII)
        checkBody(ssidBytes, pass)
        val body = ByteArray(33 + ssidBytes.size + pass.size)
        hexBytes(cameraId)?.copyInto(body, 0) ?: throw PairingQrException(PairingQrException.Reason.BAD_BODY, "camera_id must be 16 hex digits")
        require(secret.size == SECRET_LEN) { "secret must be $SECRET_LEN bytes" }
        secret.copyInto(body, 8)
        parseMac(bssid)?.copyInto(body, 24) ?: throw PairingQrException(PairingQrException.Reason.BAD_BODY, "bad BSSID")
        body[30] = SECURITY.indexOf(security).also { require(it >= 0) { "unsupported security" } }.toByte()
        body[31] = ssidBytes.size.toByte()
        ssidBytes.copyInto(body, 32)
        body[32 + ssidBytes.size] = pass.size.toByte()
        pass.copyInto(body, 33 + ssidBytes.size)
        return PREFIX + Base45.encode(body)
    }

    companion object {
        const val PREFIX = "DTT1:"
        const val SECRET_LEN = 16

        /** Security byte values 0, 1, 2. */
        private val SECURITY = listOf(HotspotSecurity.WPA2_PSK, HotspotSecurity.WPA3_SAE_TRANSITION, HotspotSecurity.WPA3_SAE)

        /** True if [text] looks like ours (so a scanner can ignore other QR codes quietly). */
        fun isDtt(text: String): Boolean = text.trim().startsWith(PREFIX)

        /** Parses the scanned text. Throws [PairingQrException] for anything that is not a valid payload. */
        fun parse(text: String): PairingQr {
            val t = text.trim()
            if (!t.startsWith(PREFIX)) throw PairingQrException(PairingQrException.Reason.NOT_DTT, "not a DTT pairing code")
            val body = Base45.decode(t.substring(PREFIX.length))
                ?: throw PairingQrException(PairingQrException.Reason.BAD_BASE45, "pairing code is not Base45")
            fun bad(why: String): Nothing = throw PairingQrException(PairingQrException.Reason.BAD_BODY, why)
            if (body.size < 33) bad("too short")
            val cameraId = body.copyOfRange(0, 8).toHex()
            val secret = body.copyOfRange(8, 24)
            val bssid = body.copyOfRange(24, 30).joinToString(":") { "%02x".format(it) }
            val security = SECURITY.getOrNull(body[30].toInt() and 0xff) ?: bad("unknown security type")
            val n = body[31].toInt() and 0xff
            if (n !in 1..32) bad("SSID must be 1-32 bytes")
            if (body.size < 33 + n) bad("too short")
            val ssidBytes = body.copyOfRange(32, 32 + n)
            val m = body[32 + n].toInt() and 0xff
            if (m !in 8..63) bad("passphrase must be 8-63 characters")
            if (body.size != 33 + n + m) bad(if (body.size < 33 + n + m) "too short" else "trailing bytes")
            val pass = body.copyOfRange(33 + n, 33 + n + m)
            checkBody(ssidBytes, pass)
            return PairingQr(cameraId, secret, bssid, security, String(ssidBytes, Charsets.UTF_8), String(pass, Charsets.US_ASCII))
        }

        private fun checkBody(ssid: ByteArray, pass: ByteArray) {
            fun bad(why: String): Nothing = throw PairingQrException(PairingQrException.Reason.BAD_BODY, why)
            if (ssid.size !in 1..32) bad("SSID must be 1-32 bytes")
            val decoder = Charsets.UTF_8.newDecoder()
            runCatching { decoder.decode(java.nio.ByteBuffer.wrap(ssid)) }.getOrElse { bad("SSID is not UTF-8") }
            if (pass.size !in 8..63) bad("passphrase must be 8-63 characters")
            if (!pass.all { it in 0x20..0x7e }) bad("passphrase must be printable ASCII")
        }

        private fun parseMac(s: String): ByteArray? {
            val parts = s.split(':', '-')
            if (parts.size != 6 || parts.any { it.length != 2 }) return null
            return ByteArray(6) { i -> parts[i].toIntOrNull(16)?.toByte() ?: return null }
        }

        private fun hexBytes(s: String): ByteArray? {
            if (s.length != 16) return null
            return ByteArray(8) { i -> s.substring(2 * i, 2 * i + 2).toIntOrNull(16)?.toByte() ?: return null }
        }

        private fun ByteArray.toHex() = joinToString("") { "%02x".format(it) }
    }
}

class PairingQrException(val reason: Reason, message: String) : Exception(message) {
    /** As in the vectors: `not_dtt`, `bad_base45`, `bad_body`. */
    enum class Reason(val wire: String) { NOT_DTT("not_dtt"), BAD_BASE45("bad_base45"), BAD_BODY("bad_body") }
}

/** Base45 (RFC 9285), strict: only the 45 upper-case characters, no 1-character group, no overflow. */
object Base45 {
    private const val ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:"

    fun encode(bytes: ByteArray): String {
        val sb = StringBuilder(bytes.size / 2 * 3 + 2)
        var i = 0
        while (i + 1 < bytes.size) {
            var n = ((bytes[i].toInt() and 0xff) shl 8) or (bytes[i + 1].toInt() and 0xff)
            repeat(3) { sb.append(ALPHABET[n % 45]); n /= 45 }
            i += 2
        }
        if (i < bytes.size) {
            var n = bytes[i].toInt() and 0xff
            repeat(2) { sb.append(ALPHABET[n % 45]); n /= 45 }
        }
        return sb.toString()
    }

    fun decode(text: String): ByteArray? {
        if (text.length % 3 == 1) return null
        val out = java.io.ByteArrayOutputStream(text.length / 3 * 2 + 1)
        var i = 0
        while (i < text.length) {
            val group = minOf(3, text.length - i)
            var n = 0
            var mul = 1
            for (k in 0 until group) {
                val v = ALPHABET.indexOf(text[i + k])
                if (v < 0) return null
                n += v * mul
                mul *= 45
            }
            if (group == 3) {
                if (n > 0xffff) return null
                out.write(n shr 8)
                out.write(n and 0xff)
            } else {
                if (n > 0xff) return null
                out.write(n)
            }
            i += group
        }
        return out.toByteArray()
    }
}
