package dtt.a800s.car

import android.app.Presentation
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.TextView
import androidx.car.app.CarContext
import androidx.car.app.SurfaceCallback
import androidx.car.app.SurfaceContainer
import dtt.a800s.live.LivePlayer
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * The car's map surface (Car App Library `SurfaceCallback`, `ACCESS_SURFACE`) used as a video
 * screen for the rear view (UI-11).
 *
 * The host's Surface becomes a private `VirtualDisplay` with a `Presentation` (the route the
 * draw-maps guide documents). In it a `SurfaceView` is laid out at the stream's aspect ratio,
 * centred in the host's **visible area** ([Letterbox]); [LivePlayer] renders to that SurfaceView
 * exactly as on the phone, so H.264/H.265 and the simulated camera's JPEGs are never stretched.
 * Black bars fill the rest.
 *
 * A cover (black, with a still picture and a line of text) hides the video whenever it is not
 * live, so a frozen last frame never passes for the current view behind the car.
 *
 * Main thread only (the host calls the callback on the main looper).
 */
class CarVideoSurface(private val carContext: CarContext) : SurfaceCallback {
    private val main = Handler(Looper.getMainLooper())
    private val _available = MutableStateFlow(false)

    /** True while the host has given us its Surface. The stream runs only then. */
    val available: StateFlow<Boolean> = _available.asStateFlow()

    private var videoW = 0
    private var videoH = 0

    val player = LivePlayer(object : LivePlayer.Listener {
        override fun onVideoSize(width: Int, height: Int) {
            main.post {
                videoW = width
                videoH = height
                layout()
            }
        }

        override fun onError(message: String) {
            main.post { coverText = message; applyCover() }
        }
    })

    private var container: SurfaceContainer? = null
    private var display: VirtualDisplay? = null
    private var presentation: Presentation? = null
    private var video: SurfaceView? = null
    private var cover: FrameLayout? = null
    private var coverImage: ImageView? = null
    private var coverLabel: TextView? = null
    private var visibleArea: Rect? = null

    private var released = false
    private var live = false
    private var coverText: String? = null
    private var coverStill: ByteArray? = null

    override fun onSurfaceAvailable(surfaceContainer: SurfaceContainer) {
        tearDown()
        if (released) return
        val surface = surfaceContainer.surface ?: return
        if (surfaceContainer.width <= 0 || surfaceContainer.height <= 0) return
        container = surfaceContainer
        Log.i(TAG, "car surface ${surfaceContainer.width}x${surfaceContainer.height} @${surfaceContainer.dpi} dpi")
        val vd = carContext.getSystemService(DisplayManager::class.java).createVirtualDisplay(
            "dtt-rear-view", surfaceContainer.width, surfaceContainer.height, surfaceContainer.dpi, surface, 0,
        ) ?: return
        display = vd
        val root = FrameLayout(carContext).apply { setBackgroundColor(Color.BLACK) }
        val sv = SurfaceView(carContext)
        sv.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = Unit

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                if (!released && video === sv) player.setSurface(holder.surface, width, height)
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                if (!released) player.setSurface(null, 0, 0)
            }
        })
        root.addView(sv, FrameLayout.LayoutParams(0, 0))
        val img = ImageView(carContext).apply { scaleType = ImageView.ScaleType.FIT_CENTER }
        val label = TextView(carContext).apply {
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
            gravity = Gravity.CENTER
            setShadowLayer(4f, 0f, 0f, Color.BLACK)
            setPadding(24, 12, 24, 12)
        }
        val cv = FrameLayout(carContext).apply {
            setBackgroundColor(Color.BLACK)
            addView(img, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
            addView(label, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))
        }
        root.addView(cv, FrameLayout.LayoutParams(0, 0))
        video = sv
        cover = cv
        coverImage = img
        coverLabel = label
        presentation = Presentation(carContext, vd.display, android.R.style.Theme_Black_NoTitleBar_Fullscreen).apply {
            setContentView(root)
            show()
        }
        layout()
        applyCover()
        _available.value = true
    }

    override fun onVisibleAreaChanged(visibleArea: Rect) {
        if (visibleArea.isEmpty) return
        Log.d(TAG, "visible area $visibleArea")
        this.visibleArea = Rect(visibleArea)
        layout()
    }

    override fun onStableAreaChanged(stableArea: Rect) {
        Log.d(TAG, "stable area $stableArea")
    }

    override fun onSurfaceDestroyed(surfaceContainer: SurfaceContainer) = tearDown()

    /** Live: show the video. Otherwise cover it with [still] (a JPEG, or nothing) and [text]. */
    fun show(live: Boolean, text: String?, still: ByteArray?) {
        this.live = live
        coverText = text
        coverStill = still
        applyCover()
    }

    /** Ends everything: the stream (via the caller), the Surface and the player's thread. */
    fun release() {
        released = true
        tearDown()
        player.release()
    }

    private fun applyCover() {
        val cv = cover ?: return
        cv.visibility = if (live) View.GONE else View.VISIBLE
        coverLabel?.text = coverText ?: ""
        val jpeg = coverStill
        coverImage?.setImageBitmap(jpeg?.let { BitmapFactory.decodeByteArray(it, 0, it.size) })
    }

    private fun layout() {
        val c = container ?: return
        val area = visibleArea ?: Rect(0, 0, c.width, c.height)
        val box = Letterbox.fit(Box(area.left, area.top, area.width(), area.height()), videoW, videoH)
        for (v in listOfNotNull(video, cover)) {
            v.layoutParams = FrameLayout.LayoutParams(box.width, box.height).apply {
                leftMargin = box.left
                topMargin = box.top
            }
        }
        Log.d(TAG, "video ${videoW}x$videoH in $area → $box")
    }

    private fun tearDown() {
        _available.value = false
        if (video != null && !released) player.setSurface(null, 0, 0)
        presentation?.dismiss()
        presentation = null
        display?.release()
        display = null
        video = null
        cover = null
        coverImage = null
        coverLabel = null
        container = null
    }

    private companion object {
        const val TAG = "DttCarVideo"
    }
}
