package dtt.a800s.data

import android.content.res.AssetManager
import dtt.a800s.camera.fake.FrameSource
import dtt.a800s.camera.fake.Scene
import java.util.concurrent.ConcurrentHashMap

/** The simulated camera's sample frames, bundled in assets/fake (generated, labelled SIMULATED). */
class AssetFrameSource(private val assets: AssetManager) : FrameSource {
    private val cache = ConcurrentHashMap<String, ByteArray>()

    override fun count(scene: Scene) = 4

    override fun frame(scene: Scene, index: Int): ByteArray {
        val (time, side) = when (scene) {
            Scene.DUSK_FRONT -> "dusk" to "front"
            Scene.DUSK_REAR -> "dusk" to "rear"
            Scene.NIGHT_FRONT -> "night" to "front"
            Scene.NIGHT_REAR -> "night" to "rear"
            Scene.DAY_FRONT -> "day" to "front"
            Scene.DAY_REAR -> "day" to "rear"
        }
        val name = "fake/${time}_${side}_${Math.floorMod(index, 4)}.jpg"
        return cache.getOrPut(name) { assets.open(name).use { it.readBytes() } }
    }
}
