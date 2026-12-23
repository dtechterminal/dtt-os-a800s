package dtt.a800s.car

import android.annotation.SuppressLint
import android.app.Presentation
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.os.Build
import android.os.Handler
import android.os.Looper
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
import androidx.core.content.edit
import dtt.a800s.diag.AppLog
import dtt.a800s.live.LiveDiagnostics
import dtt.a800s.live.LivePlayer
import dtt.a800s.live.SurfaceJank
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * The car's map surface (Car App Library `SurfaceCallback`, `ACCESS_SURFACE`) used as a video
 * screen for the rear view (UI-11).
 *
 * The host's Surface becomes a private `VirtualDisplay` with a `Presentation` (the route the
 * draw-maps guide documents). In it a `SurfaceView` is laid out at the stream's aspect ratio,
 * centred in the host's **visible area**, or across our whole area in full screen ([RearLayout]);
 * [LivePlayer] renders to that SurfaceView
 * exactly as on the phone, so H.264/H.265 and the simulated camera's JPEGs are never stretched.
 * Black bars fill the rest.
 *
 * A cover (black, with a still picture and a line of text) hides the video whenever it is not
 * live, so a frozen last frame never passes for the current view behind the car. During a short
 * gap the stream is still live and its last picture stays, with the line of text over it
 * ([RearViewPolicy.WAITING]) instead of the black cover.
 *
 * The overlay ([CarOverlay]: speed, clock, recording) sits at the video's top left whenever the
 * video shows, for either camera.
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
    private var jank: Any? = null // SurfaceJank on Android 17 QPR2; Any so older phones never load the class
    private var cover: FrameLayout? = null
    private var mask: CornerMask? = null
    private var panelColor = HOST_SURFACE_DARK
    private var density = 1f
    private var coverImage: ImageView? = null
    private var coverLabel: TextView? = null
    private var overlayLabel: TextView? = null
    private var overlayText: String? = null
    private var visibleArea: Rect? = null
    private var widestRight = 0
    private var geometryKey: String? = null
    private val prefs by lazy { carContext.getSharedPreferences("car_surface", android.content.Context.MODE_PRIVATE) }

    /** Full screen: the video fills our area, no card ([RearLayout]). */
    var fullScreen: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            layout()
        }

    /** A tap on the surface (`onClick`, Car API 5; only with `Action.PAN` in the map action strip). */
    var onTap: (() -> Unit)? = null

    private var released = false
    private var pattern: TestPattern? = null
    private var patternFps = 0
    private var videoSurface: Triple<android.view.Surface, Int, Int>? = null
    private var live = false
    private var coverText: String? = null
    private var coverStill: ByteArray? = null

    override fun onSurfaceAvailable(surfaceContainer: SurfaceContainer) {
        tearDown()
        if (released) return
        val surface = surfaceContainer.surface ?: return
        if (surfaceContainer.width <= 0 || surfaceContainer.height <= 0) return
        container = surfaceContainer
        // The widest visible edge seen on a surface like this one, so full screen (the default)
        // starts at its full width instead of growing once the host hides its buttons.
        geometryKey = "widest_${surfaceContainer.width}x${surfaceContainer.height}@${surfaceContainer.dpi}"
        widestRight = prefs.getInt(geometryKey, 0)
        AppLog.i(TAG, "car surface ${surfaceContainer.width}x${surfaceContainer.height} @${surfaceContainer.dpi} dpi")
        val vd = carContext.getSystemService(DisplayManager::class.java).createVirtualDisplay(
            "dtt-rear-view", surfaceContainer.width, surfaceContainer.height, surfaceContainer.dpi, surface, 0,
        ) ?: return
        display = vd
        val dark = carContext.isDarkMode
        panelColor = if (dark) HOST_SURFACE_DARK else HOST_SURFACE_LIGHT
        density = surfaceContainer.dpi / 160f
        val root = FrameLayout(carContext).apply { setBackgroundColor(panelColor) }
        val sv = SurfaceView(carContext)
        sv.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                // Android 17 QPR2: the compositor's jank data for this SurfaceView, per session.
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN) jank = SurfaceJank.start(sv)
            }

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                if (released || video !== sv) return
                videoSurface = Triple(holder.surface, width, height)
                val tp = pattern
                if (tp != null) {
                    tp.stop()
                    pattern = TestPattern(patternFps).also { it.start(holder.surface, width, height) }
                } else {
                    player.setSurface(holder.surface, width, height)
                }
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                endJankSession()
                videoSurface = null
                pattern?.stop()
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
        val ov = TextView(carContext).apply {
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            gravity = Gravity.TOP or Gravity.START
            setShadowLayer(4f, 0f, 0f, Color.BLACK)
            val pad = (RearLayout.GAP_DP * density).toInt()
            setPadding(pad + (RearLayout.RADIUS_DP * density / 2).toInt(), pad, pad, pad)
        }
        root.addView(ov, FrameLayout.LayoutParams(0, 0))
        overlayLabel = ov
        val m = CornerMask(carContext, panelColor, if (dark) HOST_BORDER_DARK else HOST_BORDER_LIGHT, RearLayout.RADIUS_DP * density, 2f)
        root.addView(m, FrameLayout.LayoutParams(0, 0))
        mask = m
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
        AppLog.d(TAG, "visible area $visibleArea")
        this.visibleArea = Rect(visibleArea)
        if (visibleArea.right > widestRight) {
            widestRight = visibleArea.right
            geometryKey?.let { k -> prefs.edit { putInt(k, widestRight) } }
        }
        layout()
    }

    override fun onStableAreaChanged(stableArea: Rect) {
        AppLog.d(TAG, "stable area $stableArea")
    }

    override fun onSurfaceDestroyed(surfaceContainer: SurfaceContainer) = tearDown()

    override fun onClick(x: Float, y: Float) {
        AppLog.d(TAG, "surface tap $x,$y")
        onTap?.invoke()
    }

    /** The overlay line ([CarOverlay.text]); shown over the video whenever the video shows. */
    fun overlay(text: String?) {
        if (text == overlayText) return
        overlayText = text
        applyCover()
    }

    /**
     * Live: show the video, with [text] over it when the picture is held during a gap. Otherwise
     * cover it with [still] (a JPEG, or nothing) and [text].
     */
    fun show(live: Boolean, text: String?, still: ByteArray?) {
        this.live = live
        coverText = text
        coverStill = still
        applyCover()
    }

    /**
     * Debug builds only: replaces the video with a [TestPattern] at [fps] (0 gives the video back).
     * Shows how many frames per second really reach the car screen.
     */
    fun testPattern(fps: Int) {
        pattern?.stop()
        pattern = null
        patternFps = fps
        val vs = videoSurface
        if (fps > 0) {
            if (videoW == 0) { videoW = 1280; videoH = 720 }
            player.setSurface(null, 0, 0)
            vs?.let { (s, w, h) -> pattern = TestPattern(fps).also { it.start(s, w, h) } }
        } else {
            vs?.let { (s, w, h) -> player.setSurface(s, w, h) }
        }
        layout()
        applyCover()
    }

    /** Ends everything: the stream (via the caller), the Surface and the player's thread. */
    fun release() {
        released = true
        pattern?.stop()
        pattern = null
        tearDown()
        player.release()
    }

    private fun applyCover() {
        val cv = cover ?: return
        val video = live || patternFps > 0
        // Live with words: a held picture during a gap; the words go over it, no black cover.
        val held = live && patternFps == 0 && !coverText.isNullOrEmpty()
        cv.visibility = if (video && !held) View.GONE else View.VISIBLE
        cv.setBackgroundColor(if (held) Color.TRANSPARENT else Color.BLACK)
        coverLabel?.text = coverText ?: ""
        coverImage?.visibility = if (held) View.GONE else View.VISIBLE
        val jpeg = if (held) null else coverStill
        coverImage?.setImageBitmap(jpeg?.let { BitmapFactory.decodeByteArray(it, 0, it.size) })
        overlayLabel?.let { ov ->
            ov.text = overlayText.orEmpty()
            ov.visibility = if (video && !overlayText.isNullOrEmpty()) View.VISIBLE else View.GONE
        }
    }

    private fun layout() {
        val c = container ?: return
        val area = visibleArea ?: Rect(0, 0, c.width, c.height)
        val visible = Box(area.left, area.top, area.width(), area.height())
        val box = RearLayout.videoBox(
            fullScreen, c.width, c.height, visible, if (widestRight > 0) widestRight else c.width, videoW, videoH,
            inset = (RearLayout.GAP_DP * density).toInt(),
        )
        mask?.visibility = if (fullScreen) View.GONE else View.VISIBLE
        for (v in listOfNotNull(video, cover, overlayLabel, mask)) {
            v.layoutParams = FrameLayout.LayoutParams(box.width, box.height).apply {
                leftMargin = box.left
                topMargin = box.top
            }
        }
        AppLog.d(TAG, "video ${videoW}x$videoH in $area${if (fullScreen) " full screen" else ""} → $box")
    }

    private fun endJankSession() {
        val j = jank
        jank = null
        val summary = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN && j is SurfaceJank) j.stop() else null
        LiveDiagnostics.record(
            LiveDiagnostics.Session("car", player.latency(), summary, if (summary == null) LiveDiagnostics.NEEDS_37_2 else null, System.currentTimeMillis()),
        )
    }

    private fun tearDown() {
        if (jank != null) endJankSession()
        _available.value = false
        if (video != null && !released) player.setSurface(null, 0, 0)
        presentation?.dismiss()
        presentation = null
        display?.release()
        display = null
        video = null
        cover = null
        mask = null
        coverImage = null
        coverLabel = null
        overlayLabel = null
        container = null
    }

    private companion object {
        const val TAG = "DttCarVideo"

        // Android Auto's own tones, measured in the DHU (night, the phone's default): the app
        // panel and cards are #242529 with a #43444D border. The DHU stayed dark for `day`, so the
        // light pair is Material's neutral surface and outline (not measured on a host).
        val HOST_SURFACE_DARK = Color.rgb(0x24, 0x25, 0x29)
        val HOST_BORDER_DARK = Color.rgb(0x43, 0x44, 0x4D)
        val HOST_SURFACE_LIGHT = Color.rgb(0xF3, 0xF3, 0xF8)
        val HOST_BORDER_LIGHT = Color.rgb(0xC7, 0xC5, 0xD0)
    }
}

/**
 * Rounds the video's corners without touching the video path. MediaCodec and the JPEG path write
 * straight into the SurfaceView, which cannot clip its own content; this view sits on top and
 * paints the four corners in the panel's colour, plus a thin border in the host's card border tone.
 * No extra copy of each frame (a TextureView with `clipToOutline` would add one).
 */
@SuppressLint("ViewConstructor") // made in code only, never inflated
private class CornerMask(context: android.content.Context, private val fill: Int, stroke: Int, private val radius: Float, private val strokeW: Float) : View(context) {
    private val fillPaint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply { color = fill }
    private val strokePaint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply {
        color = stroke
        style = android.graphics.Paint.Style.STROKE
        strokeWidth = strokeW
    }
    private val path = android.graphics.Path()
    private val rect = android.graphics.RectF()

    override fun onDraw(canvas: android.graphics.Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        path.reset()
        path.fillType = android.graphics.Path.FillType.EVEN_ODD
        path.addRect(0f, 0f, w, h, android.graphics.Path.Direction.CW)
        rect.set(0f, 0f, w, h)
        path.addRoundRect(rect, radius, radius, android.graphics.Path.Direction.CW)
        canvas.drawPath(path, fillPaint)
        rect.inset(strokeW / 2, strokeW / 2)
        canvas.drawRoundRect(rect, radius, radius, strokePaint)
    }
}
