package dtt.a800s.ui.pair

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.view.CameraController
import androidx.camera.view.LifecycleCameraController
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import java.util.concurrent.Executors

/**
 * Decodes a QR code from the luminance plane of a camera frame with ZXing core (Apache-2.0).
 * Pure JVM, so the unit tests feed it frames drawn with ZXing's own encoder.
 */
class QrDecoder {
    private val reader = MultiFormatReader().apply { setHints(HINTS) }

    /** [luma]: one byte per pixel, rows [rowStride] bytes apart (the Y plane of YUV_420_888). */
    fun decode(luma: ByteArray, rowStride: Int, width: Int, height: Int): String? {
        if (width <= 0 || height <= 0 || rowStride < width || luma.size < (height - 1) * rowStride + width) return null
        val source = PlanarYUVLuminanceSource(luma, rowStride, height, 0, 0, width, height, false)
        return try {
            reader.decodeWithState(BinaryBitmap(HybridBinarizer(source))).text
        } catch (_: ReaderException) {
            null
        } finally {
            reader.reset()
        }
    }

    private companion object {
        val HINTS = mapOf(
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
            DecodeHintType.TRY_HARDER to true,
            // The camera display may draw light modules on dark (camweb's text rendering does).
            DecodeHintType.ALSO_INVERTED to true,
        )
    }
}

/** CameraX frames → [QrDecoder]. Runs on the analysis thread; [onText] is called there. */
private class QrAnalyzer(private val onText: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val decoder = QrDecoder()
    private var buffer = ByteArray(0)

    override fun analyze(image: ImageProxy) {
        image.use {
            val y = it.planes[0]
            val b = y.buffer
            if (buffer.size != b.remaining()) buffer = ByteArray(b.remaining())
            b.get(buffer)
            decoder.decode(buffer, y.rowStride, it.width, it.height)?.let(onText)
        }
    }
}

/**
 * The scanner: asks for the camera permission here and only here, then shows the preview and
 * reports every decoded text to [onText] on the main thread. Without the permission it shows
 * [denied] (the screen offers typing the code instead).
 */
@Composable
fun QrScanner(onText: (String) -> Unit, modifier: Modifier = Modifier, denied: @Composable () -> Unit) {
    val context = LocalContext.current
    var granted by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    var asked by remember { mutableStateOf(false) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it; asked = true }
    LaunchedEffect(Unit) { if (!granted) permission.launch(Manifest.permission.CAMERA) }
    if (!granted) {
        if (asked) {
            Column {
                denied()
                Button(onClick = rememberHaptics().onClick { permission.launch(Manifest.permission.CAMERA) }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                    Text(tr("Allow the camera"))
                }
            }
        } else {
            Text(tr("Waiting for camera permission…"), style = MaterialTheme.typography.bodyMedium)
        }
        return
    }
    val owner = LocalLifecycleOwner.current
    val latest by rememberUpdatedState(onText)
    val controller = remember(context) { LifecycleCameraController(context) }
    DisposableEffect(controller, owner) {
        val analysis = Executors.newSingleThreadExecutor()
        val main = ContextCompat.getMainExecutor(context)
        controller.setEnabledUseCases(CameraController.IMAGE_ANALYSIS)
        controller.imageAnalysisBackpressureStrategy = ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST
        controller.setImageAnalysisAnalyzer(analysis, QrAnalyzer { text -> main.execute { latest(text) } })
        controller.bindToLifecycle(owner)
        onDispose {
            controller.unbind()
            controller.clearImageAnalysisAnalyzer()
            analysis.shutdown()
        }
    }
    AndroidView(
        factory = { PreviewView(it).apply { scaleType = PreviewView.ScaleType.FILL_CENTER; this.controller = controller } },
        modifier = modifier,
    )
}
