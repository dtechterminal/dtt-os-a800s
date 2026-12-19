package dtt.a800s.connection

import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.data.PairedCamera

/**
 * Which CDM associations the app reuses and which it removes. Android's Companion Device Manager
 * makes a new association on every `associate` call, also for a device the app already holds,
 * and keeps all of them until the app removes them: the first runs against the real camera left
 * the owner's phone with 7 associations for one camera (CAMERA-ISSUES A31). The app pairs one
 * camera at a time, so it needs at most one; at start it removes its own duplicates for the paired
 * camera ([tidy]).
 */
object CdmAssociations {
    /** The association to reuse for [target]: this app's newest for the same BSSID and SSID. */
    fun reusable(existing: List<Association>, target: AssociationTarget.Exact): Association? =
        existing.filter { PairingRules.bssidMatches(target.bssid, it.bssid) && (it.ssid.isEmpty() || it.ssid == target.ssid) }
            .maxByOrNull { it.id ?: Int.MIN_VALUE }

    /**
     * The association a pairing with [keepId] for [keepBssid] uses: the one with that id and
     * BSSID, or, when it is gone (removed in Android's settings, or never stored), the newest for
     * the BSSID. Never another camera's, so [duplicates] cannot take the pairing's own.
     */
    fun inUse(existing: List<Association>, keepId: Int?, keepBssid: String): Association? {
        val mine = existing.filter { PairingRules.bssidMatches(keepBssid, it.bssid) }
        return mine.firstOrNull { keepId != null && it.id == keepId } ?: mine.maxByOrNull { it.id ?: Int.MIN_VALUE }
    }

    /**
     * Once a pairing holds association [keepId] for [keepBssid], every other association is
     * stale (one camera at a time). Entries without an id (API 29–32) for [keepBssid] are never
     * stale: removing one removes them all.
     */
    fun stale(existing: List<Association>, keepId: Int?, keepBssid: String): List<Association> {
        val keep = inUse(existing, keepId, keepBssid)
        return existing.filter {
            it !== keep && !(it.id == null && PairingRules.bssidMatches(keepBssid, it.bssid)) && !(noMac(it) && keep == null)
        }
    }

    /**
     * At app start: the paired camera's duplicates besides [keep] (the one in use, which has the
     * camera's BSSID): this app's other associations for [keepBssid], and those without a MAC
     * address whose name is the camera's SSID [keepSsid] (CDM kept one from a failed attempt on
     * the owner's phone). Other cameras' associations and entries without an id are left alone.
     */
    fun duplicates(existing: List<Association>, keep: Association, keepBssid: String, keepSsid: String): List<Association> =
        existing.filter {
            it !== keep && it.id != null &&
                (PairingRules.bssidMatches(keepBssid, it.bssid) || (noMac(it) && keepSsid.isNotEmpty() && it.ssid == keepSsid))
        }

    /** CDM can hold an association without a MAC address; [CameraLink.associations] gives it an empty BSSID. */
    private fun noMac(a: Association) = a.bssid.isEmpty()

    /**
     * Removes this app's duplicate associations for [paired]'s camera through [link], keeping the
     * one the pairing uses ([inUse]); older builds left one per pairing attempt (A31). Returns
     * [paired] with the kept association's id when the stored id was gone (so unpairing removes
     * the right one), else null.
     */
    fun tidy(link: CameraLink, paired: PairedCamera): PairedCamera? {
        val held = link.associations()
        // No association with the camera's BSSID: nothing is known to be in use, so nothing goes.
        val keep = inUse(held, paired.associationId, paired.bssid) ?: return null
        duplicates(held, keep, paired.bssid, paired.ssid).forEach(link::disassociate)
        return keep.id?.takeIf { it != paired.associationId }?.let { paired.withAssociation(it) }
    }

    /**
     * Whether a pairing attempt that failed or was abandoned removes the association it [created].
     * Not when the link reused one, and not an entry without an id for the paired camera's
     * BSSID [pairedBssid] (removing it would remove the pairing's own).
     */
    fun discardable(created: Association, pairedBssid: String?): Boolean =
        !created.reused && !(created.id == null && PairingRules.bssidMatches(pairedBssid, created.bssid))
}
