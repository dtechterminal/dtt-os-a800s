package dtt.a800s.data

import dtt.a800s.camera.ClientCredentials
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.PairingBundle
import java.util.Base64

/** What the phone keeps after pairing (API §3: key, kid, hotspot details, BSSID, device key). */
class PairedCamera(
    val cameraId: String,
    val name: String,
    val ssid: String,
    val bssid: String,
    val passphrase: String,
    val security: HotspotSecurity,
    val address: String,
    val port: Int,
    val deviceKey: ByteArray,
    val deviceKeyId: String,
    val credentials: ClientCredentials,
    /** The CDM association id, to remove it when unpairing (API 33+; null before). */
    val associationId: Int?,
) {
    override fun toString(): String = "PairedCamera($name, $ssid, $bssid, kid=${credentials.kid})"

    /** The same camera after *Forget all* rotated its hotspot passphrase (API §10.4). */
    fun withPassphrase(newPassphrase: String) = PairedCamera(
        cameraId, name, ssid, bssid, newPassphrase, security, address, port, deviceKey, deviceKeyId, credentials, associationId,
    )

    /** The same camera with a new CDM association (asked again from Settings, UI-6). */
    fun withAssociation(newAssociationId: Int?) = PairedCamera(
        cameraId, name, ssid, bssid, passphrase, security, address, port, deviceKey, deviceKeyId, credentials, newAssociationId,
    )

    /** A simple line format, encrypted as a whole by [KeystorePairingStore]. */
    fun encode(): ByteArray {
        val b64 = Base64.getEncoder()
        val m = linkedMapOf(
            "v" to "1", "camera_id" to cameraId, "name" to name, "ssid" to ssid, "bssid" to bssid,
            "passphrase" to passphrase, "security" to security.wire, "address" to address, "port" to port.toString(),
            "device_key" to b64.encodeToString(deviceKey), "device_key_id" to deviceKeyId,
            "kid" to credentials.kid, "api_key" to b64.encodeToString(credentials.apiKey),
            "association_id" to (associationId?.toString() ?: ""),
        )
        return m.entries.joinToString("\n") { (k, v) -> "$k=" + b64.encodeToString(v.toByteArray()) }.toByteArray()
    }

    companion object {
        fun from(bundle: PairingBundle, associationId: Int?) = PairedCamera(
            bundle.cameraId, bundle.cameraName, bundle.ssid, bundle.bssid, bundle.passphrase, bundle.security,
            bundle.address, bundle.port, bundle.deviceKey, bundle.deviceKeyId, bundle.credentials, associationId,
        )

        fun decode(bytes: ByteArray): PairedCamera? = runCatching {
            val d = Base64.getDecoder()
            val m = String(bytes).lines().filter { '=' in it }.associate { l ->
                l.substringBefore('=') to String(d.decode(l.substringAfter('=')))
            }
            if (m["v"] != "1") return null
            PairedCamera(
                cameraId = m.getValue("camera_id"), name = m.getValue("name"), ssid = m.getValue("ssid"),
                bssid = m.getValue("bssid"), passphrase = m.getValue("passphrase"),
                security = HotspotSecurity.fromWire(m.getValue("security")), address = m.getValue("address"),
                port = m.getValue("port").toInt(), deviceKey = d.decode(m.getValue("device_key")),
                deviceKeyId = m.getValue("device_key_id"),
                credentials = ClientCredentials(m.getValue("kid"), d.decode(m.getValue("api_key"))),
                associationId = m["association_id"]?.toIntOrNull(),
            )
        }.getOrNull()
    }
}

/** Where the pairing lives. The app uses [KeystorePairingStore]; tests use [InMemoryPairingStore]. */
interface PairingStore {
    fun load(): PairedCamera?
    fun save(camera: PairedCamera)
    fun clear()
}

class InMemoryPairingStore(private var camera: PairedCamera? = null) : PairingStore {
    override fun load() = camera
    override fun save(camera: PairedCamera) { this.camera = camera }
    override fun clear() { camera = null }
}
