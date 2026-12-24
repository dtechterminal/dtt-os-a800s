package dtt.a800s.core

import dtt.a800s.camera.nav.MapPackInfo
import dtt.a800s.camera.nav.MapPacks
import dtt.a800s.camera.nav.MapPlace
import dtt.a800s.camera.nav.MapPlan
import dtt.a800s.camera.nav.MapRoute
import dtt.a800s.camera.nav.MapStep
import dtt.a800s.camera.nav.NavGuidance
import dtt.a800s.camera.nav.NavPack
import dtt.a800s.camera.nav.NavPosition
import dtt.a800s.camera.nav.NavRouteHeld
import dtt.a800s.camera.nav.NavStatus
import dtt.a800s.camera.nav.NavUpload
import java.io.File
import uniffi.dtt_core.DttException
import uniffi.dtt_core.DttMapPack
import uniffi.dtt_core.PackInfo
import uniffi.dtt_core.Planned
import uniffi.dtt_core.mapPackInfo
import uniffi.dtt_core.NavStatus as CoreNavStatus

/** API §20 as the app's model. Values the camera sends that the app does not know become the nearest harmless one. */
internal object CoreNav {
    fun status(s: CoreNavStatus) = NavStatus(
        packs = s.packs.map { NavPack(it.id, it.name, it.credit, it.bytes.toLong(), it.built.toLong(), it.data?.toLong()) },
        maxBytes = s.maxBytes.toLong(),
        usedBytes = s.usedBytes.toLong(),
        freeBytes = s.freeBytes?.toLong(),
        card = s.card,
        moving = s.moving,
        position = s.position?.takeIf { it.lat in -90.0..90.0 && it.lon in -180.0..180.0 }?.let { NavPosition(it.lat, it.lon, it.speedMps, it.courseDeg) },
        upload = s.upload?.let {
            val state = when (it.state) {
                "receiving" -> NavUpload.State.RECEIVING
                "verifying" -> NavUpload.State.VERIFYING
                else -> NavUpload.State.FAILED
            }
            NavUpload(it.id, it.size.toLong(), it.receivedBytes.toLong(), state, it.error)
        },
        addon = s.addon,
        guidanceOn = s.guidanceOn,
        route = s.route?.let { NavRouteHeld(it.pack, it.edges.toInt(), ((it.ms.toLong() + 999) / 1000).toInt()) },
        guidance = s.guidance?.let {
            val state = when (it.state) {
                "on" -> NavGuidance.State.ON
                "arrived" -> NavGuidance.State.ARRIVED
                "lost" -> NavGuidance.State.LOST
                else -> NavGuidance.State.OFF
            }
            NavGuidance(state, it.turn, it.exit.toInt(), it.distM, it.road.filter { c -> !c.isISOControl() }.take(120), it.leftM, it.leftS)
        },
    )

    fun info(p: PackInfo) = MapPackInfo(p.id, p.name, p.credit, p.bytes.toLong(), p.built.toLong(), p.data?.toLong(), p.south, p.west, p.north, p.east)
}

/** [MapPacks] on dtt-core. The pack used last stays open, so a search does not read its index again for every letter. */
class CoreMapPacks : MapPacks, AutoCloseable {
    private var open: Triple<String, Long, DttMapPack>? = null

    override fun info(file: File): MapPackInfo? = try {
        CoreNav.info(mapPackInfo(file.absolutePath))
    } catch (_: DttException) {
        null
    }

    @Synchronized private fun pack(file: File): DttMapPack {
        val key = file.absolutePath to file.lastModified()
        open?.let { (path, at, p) -> if (path == key.first && at == key.second) return p else p.close() }
        open = null
        val p = try {
            DttMapPack.open(file.absolutePath)
        } catch (e: DttException) {
            throw IllegalArgumentException(e.message ?: "not a map pack")
        }
        open = Triple(key.first, key.second, p)
        return p
    }

    @Synchronized override fun search(file: File, query: String, near: Pair<Double, Double>?, max: Int): List<MapPlace> =
        pack(file).search(query, near?.first, near?.second, max.coerceIn(1, 100).toUInt()).map { MapPlace(it.kind, it.lat, it.lon, it.name, it.place) }

    @Synchronized override fun plan(file: File, from: Pair<Double, Double>, courseDeg: Double?, to: Pair<Double, Double>, avoidTolls: Boolean): MapPlan {
        val out = try {
            pack(file).plan(from.first, from.second, courseDeg, to.first, to.second, avoidTolls)
        } catch (e: DttException) {
            throw IllegalArgumentException(e.message ?: "the map could not be read")
        }
        return when (out) {
            is Planned.Route -> out.route.let { r ->
                MapPlan.Found(
                    MapRoute(
                        r.bytes, r.pack, r.meters, r.seconds.toInt(), r.line.chunked(2).filter { it.size == 2 }.map { it[0] to it[1] },
                        r.steps.map { MapStep(it.atM, it.turn, it.exit.toInt(), it.road) }, r.endOffM,
                    ),
                )
            }
            Planned.NoRoadAtStart -> MapPlan.NoRoadAtStart
            Planned.NoRoadAtEnd -> MapPlan.NoRoadAtEnd
            Planned.NoWay -> MapPlan.NoWay
            Planned.TooFar -> MapPlan.TooFar
        }
    }

    @Synchronized override fun close() {
        open?.third?.close()
        open = null
    }
}
