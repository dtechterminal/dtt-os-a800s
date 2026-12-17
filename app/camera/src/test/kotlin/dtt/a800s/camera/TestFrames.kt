package dtt.a800s.camera

import dtt.a800s.camera.fake.FrameSource
import dtt.a800s.camera.fake.Scene

/** Tiny stand-in frames: the scene ordinal and the index. */
object TestFrames : FrameSource {
    override fun count(scene: Scene) = 4
    override fun frame(scene: Scene, index: Int) = byteArrayOf(scene.ordinal.toByte(), index.toByte())
}
