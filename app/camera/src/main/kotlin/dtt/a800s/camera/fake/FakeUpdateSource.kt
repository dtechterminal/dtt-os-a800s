package dtt.a800s.camera.fake

import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateSource

/** A simulated, already verified DTT OS 0.3.0 package (6.2 MB of filler bytes). */
class FakeUpdateSource(private val available: Boolean = true) : UpdateSource {
    override suspend fun latest(): UpdatePackage? = if (!available) null else UpdatePackage(
        version = "0.3.0",
        sha256 = "7f2c" + "0".repeat(56) + "91ab",
        sizeBytes = 6_200_000,
        counter = 3,
        releaseKeyId = "7f2c3a90c4d191ab",
        signatureValid = true,
        restart = "reboot",
        bytes = { java.io.ByteArrayInputStream(ByteArray(0)) },
    )
}
