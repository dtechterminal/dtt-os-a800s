package dtt.a800s.ui.settings

import android.content.ContentResolver
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.graphics.Paint
import android.graphics.Rect
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.core.graphics.createBitmap
import androidx.core.net.toUri
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.PhotoCrop
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.data.SettingsKeeper
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import java.io.IOException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

data class StartPictureUi(
    val connected: Boolean = false,
    val offline: OfflineNote? = null,
    val supported: Boolean = false,
    /** The camera answered; [id] then says what it shows. */
    val known: Boolean = false,
    /** The owner's picture on the camera; null: the DTT OS start screen. */
    val id: String? = null,
    /** [id]'s file, when it was sent from this phone. */
    val file: ByteArray? = null,
    val busy: Boolean = false,
    val message: String? = null,
)

class StartPictureViewModel(
    private val repo: CameraRepository,
    session: CameraSession,
    private val keeper: SettingsKeeper,
    private val work: CoroutineDispatcher = Dispatchers.Default,
) : ViewModel() {
    private val _ui = MutableStateFlow(StartPictureUi())
    val ui: StateFlow<StartPictureUi> = _ui.asStateFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    init {
        viewModelScope.launch {
            combine(session.connection, session.features) { c, f -> c to (Feature.START_PICTURE in f) }.distinctUntilChanged().collect { (c, can) ->
                val up = c is ConnectionState.Connected
                _ui.update { it.copy(connected = up, offline = Offline.note(c), supported = can) }
                if (up && can && !_ui.value.known) ask { show(repo.startPicture().id) }
            }
        }
    }

    /** Sends a picture of [StartPictureFile.WIDTH] × [StartPictureFile.HEIGHT] pixels; [then] once the camera has it. */
    fun use(pixels: () -> IntArray, then: () -> Unit) = ask {
        val file = withContext(work) { StartPictureFile.encode(pixels()) }
        val id = repo.setStartPicture(file).id
        keeper.pictureChanged(file)
        show(id, tr("The camera has it. It shows from the next start."))
        _outcomes.tryEmit(HapticEvent.Success)
        then()
    }

    fun reset() = ask {
        val id = repo.resetStartPicture().id
        keeper.pictureChanged(null)
        show(id, tr("The camera shows the DTT OS start screen again."))
        _outcomes.tryEmit(HapticEvent.Success)
    }

    fun say(message: String) = _ui.update { it.copy(message = message) }

    private suspend fun show(id: String?, message: String? = null) {
        val file = keeper.picture(id)
        _ui.update { it.copy(known = true, id = id, file = file, message = message) }
    }

    private fun ask(what: suspend () -> Unit) {
        if (_ui.value.busy) return
        _ui.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            try {
                what()
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = tr("The camera didn't take it: {0}", e.message ?: e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            } catch (e: IOException) {
                _ui.update { it.copy(message = tr("This phone couldn't keep its copy: {0}", e.message ?: "")) }
                _outcomes.tryEmit(HapticEvent.Error)
            } finally {
                _ui.update { it.copy(busy = false) }
            }
        }
    }
}

/** *Start picture*: a photo of the owner's on the camera's screen while it starts. */
@Composable
fun StartPictureScreen(vm: StartPictureViewModel, back: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val gate = rememberUserGate()
    val resolver = LocalContext.current.contentResolver
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    var photo by remember { mutableStateOf<Bitmap?>(null) }
    var crop by remember { mutableStateOf<PhotoCrop?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri -> if (uri != null) chosen = uri.toString() }
    HapticOutcomes(vm.outcomes)
    LaunchedEffect(chosen) {
        photo = null
        crop = null
        val uri = chosen?.toUri() ?: return@LaunchedEffect
        val b = withContext(Dispatchers.Default) { readPhoto(resolver, uri) }
        if (b == null) {
            chosen = null
            vm.say(tr("This photo can't be opened."))
        } else {
            photo = b
            crop = PhotoCrop(b.width, b.height)
        }
    }

    SubScreen(tr("Start picture"), back) {
        Note(tr("Your own picture on the camera's screen while it starts, instead of the DTT OS start screen."))
        ui.offline?.let { OfflineCard(it, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            val p = photo
            val c = crop
            when {
                p != null && c != null -> {
                    CropFrame(p, c) { crop = it }
                    Note(tr("Move the photo with one finger, zoom with two."), 4.dp)
                    BigButton(tr("Use this picture"), enabled = ui.connected && ui.supported && !ui.busy, onClick = {
                        gate.check(tr("Change the start picture")) { vm.use({ render(p, c) }) { chosen = null } }
                    })
                    BigButton(tr("Cancel"), tonal = true, enabled = !ui.busy, onClick = { chosen = null })
                }
                ui.connected && !ui.supported -> Note(tr("This camera's software can't show your own picture yet."), 4.dp)
                else -> {
                    if (ui.known) Current(ui)
                    BigButton(tr("Choose a photo"), icon = BoardIcons.Photo, enabled = ui.connected && !ui.busy, onClick = {
                        pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    })
                    if (ui.id != null) {
                        BigButton(tr("Use the DTT OS start screen"), tonal = true, enabled = ui.connected && !ui.busy, onClick = {
                            gate.check(tr("Change the start picture")) { vm.reset() }
                        })
                    }
                }
            }
            if (ui.busy) CircularWavyProgressIndicator()
        }
        ui.message?.let { Note(it) }
        Note(tr("The camera's fixed start logo comes first. Your picture follows for a few seconds, once the camera is recording, so it doesn't delay the recording."))
        Spacer(Modifier.height(20.dp))
    }
}

/** What the camera shows now. */
@Composable
private fun Current(ui: StartPictureUi) {
    val file = ui.file
    val bitmap by produceState<ImageBitmap?>(null, file) {
        value = withContext(Dispatchers.Default) {
            file?.let(StartPictureFile::decode)?.let { Bitmap.createBitmap(it, StartPictureFile.WIDTH, StartPictureFile.HEIGHT, Bitmap.Config.ARGB_8888).asImageBitmap() }
        }
    }
    val b = bitmap
    when {
        ui.id == null -> Note(tr("Now: the DTT OS start screen."), 4.dp)
        file == null -> Note(tr("Now: a picture that was sent from another phone."), 4.dp)
        // Stretched to the panel's shape, as the camera's screen does.
        b != null -> Image(b, tr("The camera's start picture"), Modifier.fillMaxWidth().aspectRatio(StartPictureFile.ASPECT).clip(FRAME), contentScale = ContentScale.FillBounds)
    }
}

private val FRAME = RoundedCornerShape(12.dp)

/** The photo behind a frame of the camera screen's shape. */
@Composable
private fun CropFrame(photo: Bitmap, crop: PhotoCrop, onCrop: (PhotoCrop) -> Unit) {
    val image = remember(photo) { photo.asImageBitmap() }
    val now by rememberUpdatedState(crop)
    val label = tr("The part of the photo the camera will show")
    Box(Modifier.fillMaxWidth().aspectRatio(StartPictureFile.ASPECT).clip(FRAME).background(Color.Black), contentAlignment = Alignment.Center) {
        Canvas(
            Modifier.matchParentSize().semantics { contentDescription = label }
                .pointerInput(photo) { detectTransformGestures { _, pan, zoom, _ -> onCrop(now.moved(pan.x, pan.y, zoom, size.width.toFloat())) } },
        ) {
            val r = source(crop)
            drawImage(
                image, IntOffset(r.left, r.top), IntSize(r.width(), r.height()), dstSize = IntSize(size.width.toInt(), size.height.toInt()),
                filterQuality = FilterQuality.Medium,
            )
        }
    }
}

private fun source(c: PhotoCrop) = Rect(c.left.toInt(), c.top.toInt(), (c.left + c.w).toInt().coerceAtMost(c.width), (c.top + c.h).toInt().coerceAtMost(c.height))

/** The chosen part, [StartPictureFile.WIDTH] × [StartPictureFile.HEIGHT] pixels. */
private fun render(photo: Bitmap, crop: PhotoCrop): IntArray {
    val out = createBitmap(StartPictureFile.WIDTH, StartPictureFile.HEIGHT)
    val canvas = android.graphics.Canvas(out)
    canvas.drawColor(android.graphics.Color.BLACK)
    canvas.drawBitmap(photo, source(crop), Rect(0, 0, out.width, out.height), Paint(Paint.FILTER_BITMAP_FLAG))
    return IntArray(out.width * out.height).also { out.getPixels(it, 0, out.width, 0, 0, out.width, out.height) }
}

/** The photo the right way up, at most [MAX_SIDE] pixels a side; null when it is none. */
private fun readPhoto(resolver: ContentResolver, uri: Uri): Bitmap? = try {
    ImageDecoder.decodeBitmap(ImageDecoder.createSource(resolver, uri)) { d, info, _ ->
        d.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        val long = maxOf(info.size.width, info.size.height)
        if (long > MAX_SIDE) d.setTargetSize(maxOf(1, info.size.width * MAX_SIDE / long), maxOf(1, info.size.height * MAX_SIDE / long))
    }
} catch (_: IOException) {
    null
} catch (_: SecurityException) {
    // The permission for a photo picked before the app was closed.
    null
}

private const val MAX_SIDE = 2048
