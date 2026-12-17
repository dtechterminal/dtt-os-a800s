package dtt.a800s.camera

/**
 * Where the phone gets DTT OS releases (D5: the phone delivers signed releases to the camera).
 * The release channel itself is not specified yet; the real source will fetch from the owner's
 * server and core will check the Ed25519 release signature before [latest] returns a package.
 */
fun interface UpdateSource {
    suspend fun latest(): UpdatePackage?
}
