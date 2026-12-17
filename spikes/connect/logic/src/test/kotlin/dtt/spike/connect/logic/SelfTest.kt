package dtt.spike.connect.logic

import kotlin.system.exitProcess

// Minimal test runner: the spike avoids JUnit (EPL) to keep to MIT/Apache/BSD dependencies.
// Run with `./gradlew :logic:selfTest`; exits 1 if any check fails.

private var failures = 0
private var checks = 0

private fun check(name: String, cond: Boolean, detail: () -> String = { "" }) {
    checks++
    if (!cond) {
        failures++
        println("FAIL  $name ${detail()}")
    }
}

private fun <T> eq(name: String, actual: T, expected: T) =
    check(name, actual == expected) { "\n  expected: $expected\n  actual:   $actual" }

private fun test(name: String, body: () -> Unit) {
    val before = failures
    try {
        body()
    } catch (e: Throwable) {
        failures++
        println("FAIL  $name threw $e")
    }
    println((if (failures == before) "ok    " else "FAIL  ") + name)
}

fun main() {
    test("band and channel from frequency") {
        eq("2412", WifiMath.bandOf(2412) to WifiMath.channelOf(2412), "2.4 GHz" to 1)
        eq("2462", WifiMath.channelOf(2462), 11)
        eq("2484", WifiMath.channelOf(2484), 14)
        eq("5180", WifiMath.bandOf(5180) to WifiMath.channelOf(5180), "5 GHz" to 36)
        eq("5240", WifiMath.channelOf(5240), 48)
        eq("5745", WifiMath.channelOf(5745), 149)
        eq("5955", WifiMath.bandOf(5955) to WifiMath.channelOf(5955), "6 GHz" to 1)
        eq("5935", WifiMath.channelOf(5935), 2)
        eq("60 GHz", WifiMath.bandOf(60480) to WifiMath.channelOf(60480), "60 GHz" to 2)
        eq("unknown", WifiMath.bandOf(0) to WifiMath.channelOf(null), null to null)
        eq("camera UNII-1 low", WifiMath.inCameraUnii1(5180), true)
        eq("camera UNII-1 high", WifiMath.inCameraUnii1(5240), true)
        eq("ch 149 not in grant", WifiMath.inCameraUnii1(5745), false)
    }

    test("CDM filter uses find() (substring) semantics like AOSP") {
        check("unanchored matches inside", SsidMatch.cdmFilterMatches("DTT-A800S", "xxDTT-A800S-1A2Byy"))
        check("anchored camera pattern matches", SsidMatch.cdmFilterMatches(CAMERA_SSID_PATTERN, "DTT-A800S-1A2B"))
        check("anchored rejects suffix", !SsidMatch.cdmFilterMatches(CAMERA_SSID_PATTERN, "DTT-A800S-1A2B5"))
        check("anchored rejects lowercase hex", !SsidMatch.cdmFilterMatches(CAMERA_SSID_PATTERN, "DTT-A800S-1a2b"))
        check("anchored rejects prefix", !SsidMatch.cdmFilterMatches(CAMERA_SSID_PATTERN, "My DTT-A800S-1A2B"))
        check("null SSID never matches", !SsidMatch.cdmFilterMatches(".*", null))
        check("camera pattern is anchored", SsidMatch.isAnchored(CAMERA_SSID_PATTERN))
        check("plain prefix is not anchored", !SsidMatch.isAnchored("DTT-A800S-"))
    }

    test("exact pattern escapes regex metacharacters") {
        val ssid = "Home (5G) [x]+a.b\$c^d|e?f*g{2}\\h"
        val p = SsidMatch.exactPatternFor(ssid)
        eq("compiles", SsidMatch.patternProblem(p), null)
        check("matches itself", SsidMatch.cdmFilterMatches(p, ssid))
        check("rejects longer", !SsidMatch.cdmFilterMatches(p, "$ssid!"))
        check("dot is literal", !SsidMatch.cdmFilterMatches(SsidMatch.exactPatternFor("a.b"), "axb"))
        eq("simple", SsidMatch.exactPatternFor("Pixel_5G"), "^Pixel_5G$")
        check("bad regex reported", SsidMatch.patternProblem("([") != null)
        check("empty regex reported", SsidMatch.patternProblem("") != null)
    }

    test("MAC normalisation and BSSID usability") {
        eq("dashes", Mac.normalize("AA-BB-CC-DD-EE-0F"), "aa:bb:cc:dd:ee:0f")
        eq("colons", Mac.normalize(" aa:bb:cc:dd:ee:0f "), "aa:bb:cc:dd:ee:0f")
        eq("short", Mac.normalize("aa:bb:cc:dd:ee"), null)
        eq("junk", Mac.normalize("zz:bb:cc:dd:ee:ff"), null)
        check("unicast ok", Mac.isUsableBssid("02:11:22:33:44:55"))
        check("all-zero rejected", !Mac.isUsableBssid("00:00:00:00:00:00"))
        check("broadcast rejected", !Mac.isUsableBssid("ff:ff:ff:ff:ff:ff"))
        check("multicast rejected", !Mac.isUsableBssid("01:00:5e:00:00:01"))
    }

    test("passphrase checks") {
        eq("wpa2 ok", Passphrase.problem(Security.WPA2, "12345678"), null)
        check("wpa2 short", Passphrase.problem(Security.WPA2, "1234567") != null)
        check("wpa2 64 chars", Passphrase.problem(Security.WPA2, "a".repeat(64)) != null)
        check("wpa2 non-ascii", Passphrase.problem(Security.WPA2, "pässwörd1") != null)
        eq("wpa3 ok", Passphrase.problem(Security.WPA3, "pw"), null)
        check("wpa3 empty", Passphrase.problem(Security.WPA3, "") != null)
        eq("open empty", Passphrase.problem(Security.OPEN, ""), null)
    }

    test("JSON escaping and rendering") {
        eq("escapes", jsonString("a\"b\\c\nd\te\u0001 "), "\"a\\\"b\\\\c\\nd\\te\\u0001\\u2028\"")
        val v = obj {
            put("s", "x")
            put("n", 3)
            put("d", 1.5)
            put("whole", 2.0)
            put("nan", Double.NaN)
            put("b", true)
            put("nul", null)
            put("e", Security.WPA2)
            put("list", listOf(1, "two"))
            put("empty", emptyList<Int>())
            put("o", obj { put("k", "v") })
        }
        eq(
            "pretty json", v.toJson(),
            """
            {
              "s": "x",
              "n": 3,
              "d": 1.5,
              "whole": 2,
              "nan": null,
              "b": true,
              "nul": null,
              "e": "wpa2",
              "list": [
                1,
                "two"
              ],
              "empty": [],
              "o": {
                "k": "v"
              }
            }
            """.trimIndent(),
        )
    }

    test("text rendering") {
        val v = obj {
            put("a", "1")
            put("flag", false)
            put("nested", obj { put("k", null) })
            put("items", listOf(obj { put("x", 1); put("y", 2) }, "plain"))
            put("multi", "l1\nl2")
        }
        eq(
            "text", v.toText(),
            """
            a: 1
            flag: no
            nested:
              k: -
            items:
              - x: 1
                y: 2
              - plain
            multi: l1
              l2
            """.trimIndent(),
        )
    }

    test("verdicts") {
        eq("owner yes", Verdict.dialog(true, true), "dialog")
        eq("owner no", Verdict.dialog(false, false), "none")
        eq("inferred dialog", Verdict.dialog(true, null), "dialog?")
        eq("inferred none", Verdict.dialog(false, null), "none?")
        eq("conflict kept", Verdict.dialog(true, false), "none (owner; app was paused)")
        eq("allOf yes", Verdict.allOf(listOf(true, null, true)), "yes")
        eq("allOf no", Verdict.allOf(listOf(false)), "no")
        eq("allOf mixed", Verdict.allOf(listOf(true, false, true)), "mixed (2/3 yes)")
        eq("allOf none", Verdict.allOf(listOf(null)), "-")
        eq("median odd", Verdict.median(listOf(30, 10, 20)), 20L)
        eq("median even", Verdict.median(listOf(10, 40, 20, 30)), 25L)
        eq("median empty", Verdict.median(emptyList()), null)
    }

    test("session summary and results-table row") {
        val s = Session("0.1").apply {
            model = "Google Pixel 8"
            androidRelease = "16"
            sdkInt = 36
            staLocalOnly = true
            association.outcome = "associated"
            association.freqMhz = 5180
        }
        fun attempt(step: String, pinned: Boolean, ms: Long?, pauses: Int, owner: Boolean?) =
            Attempt(step, step, pinned, "Test-AP", if (pinned) "02:11:22:33:44:55" else null, Security.WPA2, 0)
                .apply {
                    outcome = if (ms != null) Outcome.AVAILABLE else Outcome.UNAVAILABLE
                    msToAvailable = ms
                    activityPauses = pauses
                    userSawDialog = owner
                    if (ms != null) {
                        freqMhz = 5180
                        keptDefaultNetwork = true
                        defaultIsAppLink = false
                        defaultIsWifiBefore = true
                        probes += Probe(Session.PROBE_GATEWAY, "app link", "http://192.168.1.1/").apply { code = 404 }
                        probes += Probe(Session.PROBE_NEUTRAL_DEFAULT, "default", DEFAULT_NEUTRAL_URL).apply { code = 204 }
                        probes += Probe(Session.PROBE_NEUTRAL_APP_LINK, "app link", DEFAULT_NEUTRAL_URL, true)
                            .apply { error = "timeout" }
                    }
                }
        s.attempts += attempt(Steps.BASELINE, false, null, 1, true)
        s.attempts += attempt(Steps.PINNED, true, 1200, 0, false)
        s.attempts += attempt(Steps.REPEAT, true, 900, 0, false)
        s.attempts += attempt(Steps.REPEAT, true, 1100, 0, null)
        s.attempts += attempt(Steps.SSID1, false, 8000, 1, true)
        s.attempts += attempt(Steps.SSID2, false, 1500, 0, false)
        val sum = s.summary().fields.toMap()
        eq("baseline", sum["baselineSsidOnlyUnpaired"], JV.Str("dialog"))
        eq("pinned", sum["pinnedFirst"], JV.Str("none"))
        eq("repeats", sum["pinnedRepeats"], JV.Str("none, none?"))
        eq("kept wifi", sum["keptOwnWifiAsDefault"], JV.Str("yes"))
        eq("internet", sum["internetOnDefaultDuringLink"], JV.Str("yes"))
        eq("gateway", sum["gatewayReachableViaAppLink"], JV.Str("yes"))
        eq("blocks internet", sum["appLinkBlocksInternet"], JV.Str("yes"))
        eq("median excludes dialog attempts", sum["connectMsNoDialogMedian"], JV.Num(1150L))
        eq(
            "row", s.markdownRow(),
            "| Google Pixel 8 | 16 (36) | yes | dialog | associated | none | none, none? | dialog / none | " +
                "yes | yes | yes | 1150 | 5 GHz ch 36 | - |",
        )
        val json = s.toJV().toJson()
        check("json has attempts", json.contains("\"attempts\": ["))
        check("share text has row and json", s.shareText().let { it.contains("| Google Pixel 8 |") && it.contains("----- JSON -----") })
        check("passphrase never in report", !s.shareText().contains("passphrase", ignoreCase = true))
    }

    println("\n$checks checks, $failures failed")
    if (failures > 0) exitProcess(1)
}
