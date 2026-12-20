package dtt.a800s.core

import dtt.a800s.camera.logic.DiagReport

/**
 * The redaction rules of `dtt_core::redact` (docs/DIAGNOSTICS.md), the same code the camera runs
 * on its logs, for the app's Report a problem. [secrets] are words to remove wherever they appear
 * (the hotspot name and passphrase, the camera's name); words shorter than 6 characters are left
 * to the rules. Loads libdtt_core on first use, so only the full app may call it.
 */
class CoreRedaction(private val secrets: List<String>) : DiagReport.Redaction {
    override fun text(s: String): String = uniffi.dtt_core.redactText(s, secrets)

    override fun json(s: String): String = uniffi.dtt_core.redactJsonText(s, secrets)
}
