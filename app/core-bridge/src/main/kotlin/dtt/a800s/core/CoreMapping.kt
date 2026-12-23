package dtt.a800s.core

import dtt.a800s.camera.Activity
import dtt.a800s.camera.ApiError
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.Battery
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ClientCredentials
import dtt.a800s.camera.ClientInfo
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ClipVerification
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.DeleteResult
import dtt.a800s.camera.DeviceInfo
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Feed
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FilePage
import dtt.a800s.camera.FilesSummary
import dtt.a800s.camera.FragmentCheck
import dtt.a800s.camera.Gps
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.Hello
import dtt.a800s.camera.HomeWifi
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.NotEventResult
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingWindow
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.Power
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdCard
import dtt.a800s.camera.SdState
import dtt.a800s.camera.SettingOption
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.SpeedcamStatus
import dtt.a800s.camera.SpeedcamVoiceStatus
import dtt.a800s.camera.Thermal
import dtt.a800s.camera.TimeSource
import dtt.a800s.camera.UpdateBrief
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.camera.VoicePackInfo
import dtt.a800s.camera.VoiceStatus
import dtt.a800s.camera.WifiMode
import dtt.a800s.camera.WifiStatus
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.i18n.tr
import java.time.Instant
import java.time.LocalDateTime
import java.time.OffsetDateTime
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull
import uniffi.dtt_core.Camera as CoreCamera
import uniffi.dtt_core.CameraAction as CoreAction
import uniffi.dtt_core.ClientInfo as CoreClientInfo
import uniffi.dtt_core.ClipEntry as CoreClip
import uniffi.dtt_core.ClipIndex as CoreClipIndex
import uniffi.dtt_core.Confirmation as CoreConfirmation
import uniffi.dtt_core.DeleteResult as CoreDeleteResult
import uniffi.dtt_core.CursorStep
import uniffi.dtt_core.DttException
import uniffi.dtt_core.EventMessage
import uniffi.dtt_core.EventKind
import uniffi.dtt_core.FilesPage as CoreFilesPage
import uniffi.dtt_core.FolderSummary as CoreFolderSummary
import uniffi.dtt_core.GpsLogInfo as CoreGpsLog
import uniffi.dtt_core.GpsPoint as CoreGpsPoint
import uniffi.dtt_core.Hello as CoreHello
import uniffi.dtt_core.HistoryEntry
import uniffi.dtt_core.InternalException
import uniffi.dtt_core.ItemError
import uniffi.dtt_core.LiveMessage
import uniffi.dtt_core.MessageType
import uniffi.dtt_core.NotEventResult as CoreNotEventResult
import uniffi.dtt_core.PairingOutcome as CorePairingOutcome
import uniffi.dtt_core.Status as CoreStatus
import uniffi.dtt_core.UpdateStatus as CoreUpdateStatus
import uniffi.dtt_core.Verification
import uniffi.dtt_core.SpeedcamStatus as CoreSpeedcamStatus
import uniffi.dtt_core.SpeedcamVoiceStatus as CoreSpeedcamVoiceStatus
import uniffi.dtt_core.VoiceStatus as CoreVoiceStatus

/**
 * Pure mapping between the UniFFI records of dtt-core and the app's camera model. No native
 * calls: unit tests exercise it on the JVM without libdtt_core.
 */
object CoreMapping {

    /**
     * What this repository implements with the dtt-core client. Hello is filtered to it, so a
     * feature missing here hides its screens and sync on the real build even when the camera
     * offers it (A46: `speedcams` was missing, so no list or alert voice ever reached the camera).
     */
    val IMPLEMENTED: Set<Feature> = setOf(
        Feature.EVENTS, Feature.STILL, Feature.LIVE, Feature.FILES, Feature.GPS, Feature.THUMBS, Feature.MOMENTS,
        Feature.NOT_EVENT, Feature.INCIDENT, Feature.SETTINGS, Feature.ACTIONS, Feature.TIME, Feature.UPDATE,
        Feature.CLIENTS, Feature.NETWORK, Feature.PERFORMANCE, Feature.SPEEDCAMS, Feature.DIAGNOSTICS,
        Feature.CLIP_INDEX, Feature.NAV,
    )

    /** Events-socket close codes (API §5.1). */
    const val CLOSE_REVOKED = 4002

    // ---- errors ----

    /** Anything thrown by a core call, as the app's error model. Never lets a camera error through unmapped. */
    fun error(t: Throwable): CameraApiException = when (t) {
        is CameraApiException -> t
        is DttException -> error(t)
        is InternalException -> CameraApiException("internal", "dtt-core failed: ${t.message}")
        is java.io.IOException -> CameraApiException(ErrorCodes.IO_ERROR, t.message ?: t.javaClass.simpleName)
        // A call that raced bind(): the client it used was closed (UniFFI's "already been destroyed").
        is IllegalStateException -> if (t.message?.endsWith("has already been destroyed") == true) {
            CameraApiException(ErrorCodes.NOT_CONNECTED, tr("The camera link was closed"))
        } else {
            throw t
        }
        else -> throw t
    }

    fun error(e: DttException): CameraApiException = when (e) {
        is DttException.Api -> CameraApiException(e.code, e.detail, e.status.toInt(), e.retryAfterS?.toInt())
        is DttException.Pairing -> CameraApiException(e.code, e.detail)
        is DttException.Auth -> CameraApiException(e.code, tr("Request signing failed ({0})", e.code), 401)
        is DttException.NotPaired -> CameraApiException(ErrorCodes.AUTH_REQUIRED, tr("No key for signed calls"))
        is DttException.Transport -> CameraApiException(ErrorCodes.NOT_CONNECTED, e.detail)
        is DttException.Timeout -> CameraApiException(ErrorCodes.NOT_CONNECTED, tr("The camera did not answer in time"))
        // 4002: this phone's key was revoked (unpaired here or from another client); reconnecting cannot help.
        is DttException.Closed -> if (e.code.toInt() == CLOSE_REVOKED) {
            CameraApiException(ErrorCodes.REVOKED, tr("This phone was unpaired from the camera"), 401)
        } else {
            CameraApiException(ErrorCodes.NOT_CONNECTED, "Closed (${e.code}) ${e.reason}".trim())
        }
        is DttException.Protocol -> CameraApiException("protocol", e.detail)
        is DttException.InvalidInput -> CameraApiException(ErrorCodes.INVALID_VALUE, e.detail)
        is DttException.File -> CameraApiException(if (e.full) ErrorCodes.PHONE_FULL else ErrorCodes.IO_ERROR, e.detail)
    }

    // ---- time ----

    fun instant(s: String?): Instant? = s?.let { runCatching { OffsetDateTime.parse(it).toInstant() }.getOrElse { _ -> runCatching { Instant.parse(s) }.getOrNull() } }

    /** Camera wall time without a zone (API §1, `local_time`). */
    fun localTime(s: String): LocalDateTime =
        runCatching { LocalDateTime.parse(s) }.getOrElse { OffsetDateTime.parse(s).toLocalDateTime() }

    // ---- hello and pairing ----

    fun hello(h: CoreHello): Hello = Hello(
        api = h.api.toInt(),
        apiRevision = h.apiRevision,
        product = h.product,
        model = h.model,
        cameraId = h.cameraId,
        ssid = h.ssid.orEmpty(),
        epoch = h.epoch,
        time = instant(h.time) ?: Instant.EPOCH,
        timeValid = h.timeValid,
        paired = h.paired ?: false,
        pairing = h.pairing?.let {
            PairingWindow(
                when (it.state) { "open" -> PairingWindowState.OPEN; "closed" -> PairingWindowState.CLOSED; else -> PairingWindowState.UNKNOWN },
                it.codeExpiresInS?.toInt(), it.attemptsLeft?.toInt(), it.approval,
            )
        } ?: PairingWindow(PairingWindowState.UNKNOWN),
        features = Feature.parse(h.features) intersect IMPLEMENTED,
    )

    fun bundle(o: CorePairingOutcome): PairingBundle = PairingBundle(
        credentials = ClientCredentials(o.kid, o.apiKey),
        cameraId = o.bundle.cameraId,
        cameraName = o.bundle.cameraName,
        ssid = o.bundle.ssid,
        passphrase = o.bundle.passphrase,
        security = HotspotSecurity.fromWire(o.bundle.security),
        bssid = o.bundle.bssid,
        address = o.bundle.address,
        port = o.bundle.port.toInt(),
        deviceKey = o.deviceKey,
        deviceKeyId = o.bundle.deviceKeyId,
        checkCode = o.checkCode,
    )

    fun confirmation(c: CoreConfirmation): Confirmation = when (c) {
        is CoreConfirmation.Pending -> Confirmation.Pending(c.expiresInS?.toInt())
        CoreConfirmation.Approved -> Confirmation.Approved
    }

    fun voice(v: CoreVoiceStatus): VoiceStatus = VoiceStatus(
        active = VoicePackInfo(v.active.id, v.active.language, v.active.label, v.active.source, v.active.builtin, v.active.clips.toInt()),
        builtin = VoicePackInfo(v.builtin.id, v.builtin.language, v.builtin.label, builtin = true),
        required = v.required,
        maxBytes = v.maxBytes.toLong(),
    )

    fun speedcams(s: CoreSpeedcamStatus): SpeedcamStatus = SpeedcamStatus(
        version = s.version,
        count = s.count.coerceAtMost(Int.MAX_VALUE.toULong()).toInt(),
        fetchedAt = instant(s.fetchedAt),
        sources = s.sources.map { SpeedcamSource(it.name, it.licence, it.attribution, it.updated) },
    )

    fun speedcamVoice(v: CoreSpeedcamVoiceStatus): SpeedcamVoiceStatus = SpeedcamVoiceStatus(
        active = v.active?.let { VoicePackInfo(it.id, it.language, it.label, builtin = false, clips = it.clips.toInt()) },
        required = v.required,
        maxBytes = v.maxBytes.toLong(),
    )

    fun client(c: CoreClientInfo): ClientInfo = ClientInfo(
        kid = c.kid,
        kind = c.kind ?: "phone",
        name = c.name ?: c.kid,
        createdAt = instant(c.createdAt),
        lastSeenAt = instant(c.lastSeenAt),
        current = c.current,
    )

    // ---- status (API §5.2) ----

    /** `state` message: each section present in [changed] replaces the old one. */
    fun merge(old: CoreStatus?, changed: CoreStatus): CoreStatus = if (old == null) changed else CoreStatus(
        device = changed.device ?: old.device,
        recording = changed.recording ?: old.recording,
        cameras = changed.cameras ?: old.cameras,
        sd = changed.sd ?: old.sd,
        gps = changed.gps ?: old.gps,
        thermal = changed.thermal ?: old.thermal,
        power = changed.power ?: old.power,
        wifi = changed.wifi ?: old.wifi,
        activity = changed.activity ?: old.activity,
        update = changed.update ?: old.update,
        performance = changed.performance ?: old.performance,
    )

    fun state(s: CoreStatus): CameraState = CameraState(
        device = s.device?.let { d ->
            DeviceInfo(
                cameraId = d.cameraId.orEmpty(), model = d.model ?: "A800S", osVersion = d.osVersion.orEmpty(),
                apiRevision = d.apiRevision.orEmpty(), uptimeS = d.uptimeS?.toLong() ?: 0, time = instant(d.time) ?: Instant.EPOCH,
                timeValid = d.timeValid ?: false, timeSource = enumOf(d.timeSource, TimeSource.UNKNOWN), utcOffsetS = d.utcOffsetS?.toInt() ?: 0,
                epoch = d.epoch.orEmpty(), country = d.country,
            )
        },
        recording = s.recording?.let { r ->
            Recording(enumOf(r.state, RecordingState.UNKNOWN), enumOf(r.mode, RecordingMode.UNKNOWN), r.audio ?: false, instant(r.since), r.eventActive ?: false)
        },
        cameras = buildMap {
            s.cameras?.front?.let { put(CameraSide.FRONT, feed(it)) }
            s.cameras?.rear?.let { put(CameraSide.REAR, feed(it)) }
        },
        sd = s.sd?.let { d ->
            SdCard(
                enumOf(d.state, SdState.UNKNOWN), d.totalBytes?.toLong() ?: 0, d.freeBytes?.toLong() ?: 0, d.protectedBytes?.toLong() ?: 0,
                d.writeLatencyMs?.toInt(), d.loopOk,
            )
        },
        gps = s.gps?.let { g ->
            Gps(
                when (g.fix) { "3d" -> GpsFix.FIX_3D; "2d" -> GpsFix.FIX_2D; "none" -> GpsFix.NONE; else -> GpsFix.UNKNOWN },
                g.satellites?.toInt() ?: 0, g.lat, g.lon, g.speedMps, g.headingDeg, g.hdop,
            )
        },
        thermal = s.thermal?.let { t ->
            Thermal(t.step?.toInt(), t.stepName, t.socC, t.batteryC, t.actions.orEmpty().toSet())
        },
        power = s.power?.let { p ->
            Power(
                enumOf(p.source, PowerSource.UNKNOWN), p.acc ?: false, p.parking ?: false,
                Battery(p.battery?.mv?.toInt() ?: 0, p.battery?.charging ?: false, p.battery?.pct?.toInt()),
                p.shutdownInS?.toInt(),
            )
        },
        wifi = s.wifi?.let { w ->
            WifiStatus(
                enumOf(w.mode, WifiMode.UNKNOWN), w.band.orEmpty(), w.channel?.toInt() ?: 0, w.clients?.toInt() ?: 0,
                HomeWifi(w.home?.configured ?: false, w.home?.connected ?: false, w.home?.ssid),
            )
        },
        activity = s.activity?.let { a ->
            Activity(a.liveViewers?.toInt() ?: 0, a.downloads?.toInt() ?: 0, a.downloadsThrottled ?: false, a.eventClients?.toInt() ?: 0)
        },
        update = s.update?.let { u -> UpdateBrief(enumOf(u.state, UpdateState.UNKNOWN), u.version, u.progressPct?.toInt()) },
        performance = s.performance?.let(CorePerfMapping::section),
    )

    private fun feed(c: uniffi.dtt_core.CameraSection) = Feed(
        when (c.state) { "ok" -> FeedState.OK; "absent" -> FeedState.ABSENT; "no_signal" -> FeedState.NO_SIGNAL; "error" -> FeedState.ERROR; else -> FeedState.UNKNOWN },
        c.resolution, c.fps?.toInt(), c.codec,
    )

    /** Wire values are snake_case of the enum names; anything unknown maps to [unknown] (API §1). */
    private inline fun <reified E : Enum<E>> enumOf(wire: String?, unknown: E): E =
        wire?.let { w -> enumValues<E>().firstOrNull { it.name.equals(w.replace('-', '_'), ignoreCase = true) } } ?: unknown

    // ---- events (API §5.3) ----

    fun event(kind: EventKind, time: Instant, historyId: Long?): CameraEvent = when (kind) {
        is EventKind.Gsensor -> CameraEvent.GSensor(time, historyId, kind.gPeak, kind.parking, kind.clipIds)
        is EventKind.MomentMarked -> CameraEvent.MomentMarked(time, historyId, kind.momentId.toLong(), kind.clipIds)
        is EventKind.NotEvent -> CameraEvent.NotEvent(time, historyId, kind.moved)
        is EventKind.ClipSaved -> CameraEvent.ClipSaved(time, historyId, kind.clipId, kind.category)
        is EventKind.Storage -> CameraEvent.Storage(time, historyId, kind.level, kind.reason, kind.freeBytes?.toLong())
        is EventKind.Heat -> CameraEvent.Heat(time, historyId, kind.step.toInt(), kind.previousStep.toInt(), kind.actions.toSet())
        is EventKind.Power -> CameraEvent.PowerChange(time, historyId, kind.change, kind.shutdownInS?.toInt())
        is EventKind.RecordingError -> CameraEvent.RecordingError(time, historyId, kind.message)
        is EventKind.Client -> CameraEvent.Client(time, historyId, kind.change, kind.kid, kind.name, kind.clientKind)
        is EventKind.EpochChanged -> CameraEvent.EpochChanged(time, historyId, kind.epoch, kind.reason)
        is EventKind.Update -> CameraEvent.Update(time, historyId, enumOf(kind.state, UpdateState.UNKNOWN), kind.version, kind.code)
        is EventKind.PerformanceResult -> CameraEvent.PerformanceResult(time, historyId, kind.resultId, kind.resultKind, kind.timeS, kind.quality)
        EventKind.Unknown -> CameraEvent.Unknown(time, historyId, "unknown")
    }

    /** The status before any section arrived. */
    val EMPTY_STATUS = CoreStatus(null, null, null, null, null, null, null, null, null, null, null)

    /**
     * What one events-socket message does, given the [step] `cursorOnMessage` returned for it: the
     * status after it and the update to emit (null: nothing). Heartbeats and gaps are the caller's
     * (they reconnect); every other step lands here.
     */
    fun onMessage(step: CursorStep, m: EventMessage, status: CoreStatus?, now: () -> Instant): Pair<CoreStatus?, CameraUpdate?> = when (step) {
        is CursorStep.Snapshot -> (m.status ?: EMPTY_STATUS).let { s -> s to CameraUpdate.State(state(s), lost = step.lost) }
        CursorStep.Apply -> when (m.msgType) {
            MessageType.STATE -> m.status?.let { merge(status, it) }?.let { s -> s to CameraUpdate.State(state(s)) } ?: (status to null)
            MessageType.EVENT -> status to m.event?.let { e ->
                CameraUpdate.Event(event(e.kind, instant(m.time) ?: now(), e.historyId?.toLong()), status?.let(::state) ?: CameraState())
            }
            else -> status to null
        }
        // A47: live samples (§17.2) carry no sequence number; the cursor says Sample, not Apply.
        CursorStep.Sample -> status to m.performance?.let { p ->
            CameraUpdate.Performance(CorePerfMapping.sample(p), status?.let(::state) ?: CameraState())
        }
        is CursorStep.Resumed, CursorStep.Duplicate, CursorStep.Ignore, is CursorStep.Heartbeat, CursorStep.Gap -> status to null
    }

    fun history(e: HistoryEntry): CameraEvent = event(e.event.kind, instant(e.time) ?: Instant.EPOCH, e.event.historyId?.toLong())

    // ---- live (API §7) ----

    fun liveFrame(m: LiveMessage): LiveFrame = when (m) {
        is LiveMessage.Meta -> LiveFrame.Meta(m.codec, m.width.toInt(), m.height.toInt(), m.format)
        is LiveMessage.Init -> LiveFrame.Init(m.bytes)
        is LiveMessage.Fragment -> LiveFrame.Media(m.bytes, m.key)
        is LiveMessage.Stopped -> LiveFrame.End(m.code, m.detail)
    }

    // ---- files (API §8) ----

    fun side(c: CameraSide): CoreCamera = if (c == CameraSide.FRONT) CoreCamera.FRONT else CoreCamera.REAR

    fun page(p: CoreFilesPage): FilePage = FilePage(p.items.mapNotNull(::clip), p.nextCursor)

    fun clipIndex(ix: CoreClipIndex): ClipIndex = ClipIndex(
        ix.size.toLong(), ix.etag, ix.initSize.toLong(), ix.trackId.toLong(), ix.timescale.toLong(),
        ix.fragments.map { Fmp4Index.Fragment(it.offset.toLong(), it.size.toLong(), it.start.toLong(), it.duration.toLong(), it.key?.toLong()) },
    )

    /**
     * Whether a file name from the camera can name a file on the phone too (saving, the play cache,
     * Incident packs): one plain, visible name. The answers are not authenticated, so a name such as
     * `../../x` must not lead out of the folder it is saved in.
     */
    fun plainName(name: String): Boolean =
        name.isNotEmpty() && !name.startsWith('.') && name.none { it == '/' || it == '\\' || it.isISOControl() }

    /** Null for a clip with no usable file: an unknown camera, or a name that is not a [plainName]. */
    fun clip(c: CoreClip): Clip? = Clip(
        id = c.id,
        category = ClipCategory.fromWire(c.category) ?: ClipCategory.NORMAL,
        type = c.typeCode,
        localTime = localTime(c.localTime),
        index = c.index.toInt(),
        durationS = c.durationS,
        protected = c.protected ?: false,
        reason = c.reason,
        hashed = c.hashed ?: false,
        files = c.files.mapNotNull { f ->
            val side = CameraSide.fromWire(f.camera) ?: return@mapNotNull null
            if (!plainName(f.name)) return@mapNotNull null
            ClipFile(
                side, f.name, f.path, f.sizeBytes.toLong(), instant(f.modifiedAt) ?: Instant.EPOCH,
                if (f.kind == "photo") FileKind.PHOTO else FileKind.VIDEO, f.growing ?: false, f.thumb ?: false, f.lowResPath,
            )
        },
    ).takeIf { it.files.isNotEmpty() }

    /** Folders the app does not know (or cameras other than front/rear) are left out. */
    fun summary(s: List<CoreFolderSummary>): List<FilesSummary> = s.mapNotNull { f ->
        val cat = ClipCategory.fromWire(f.category) ?: return@mapNotNull null
        val cam = CameraSide.fromWire(f.camera) ?: return@mapNotNull null
        FilesSummary(cat, cam, f.count.toInt(), f.bytes.toLong(), f.lowBytes.toLong())
    }

    private fun itemErrors(m: Map<String, ItemError>): Map<String, ApiError> = m.mapValues { (_, e) -> ApiError(e.code, e.message) }

    fun deleted(r: CoreDeleteResult): DeleteResult = DeleteResult(r.deleted, itemErrors(r.failed))

    fun notEvent(r: CoreNotEventResult): NotEventResult = NotEventResult(r.moved, itemErrors(r.failed))

    fun gpsLog(g: CoreGpsLog): GpsLog = GpsLog(g.name, g.sizeBytes.toLong(), instant(g.modifiedAt) ?: Instant.EPOCH)

    /**
     * Core's parser already converts the A800S's columns (API §8.6, Q8): `speed` is km/h and
     * `heading` degrees, as [GpsLines.Line.Point] wants, so nothing is converted here.
     */
    fun gpsPoint(p: CoreGpsPoint): GpsLines.Line.Point =
        GpsLines.Line.Point(p.t, p.lat, p.lon, p.speed, p.heading, p.aux, p.clip)

    // ---- Incident packs (API §9.3) ----

    /** Core's §8 verification steps as the app's per-file result; a bad manifest or layout fails the file. */
    fun verification(path: String, v: Verification): ClipVerification = ClipVerification(
        path = path,
        signatureValid = v.signatureOk,
        fragments = if (v.fragmentsOk.isEmpty() && !v.layoutOk) listOf(FragmentCheck.MISSING) else v.fragmentsOk.map { if (it) FragmentCheck.OK else FragmentCheck.MISMATCH },
        wholeFileMatches = v.manifestOk && v.layoutOk && v.fileOk,
    )

    // ---- actions and updates (API §10.2, §11) ----

    fun action(a: CameraAction): CoreAction = when (a) {
        CameraAction.RECORD_START -> CoreAction.RECORD_START
        CameraAction.RECORD_STOP -> CoreAction.RECORD_STOP
        CameraAction.PHOTO -> CoreAction.PHOTO
        CameraAction.REBOOT -> CoreAction.REBOOT
        CameraAction.FORMAT_SD -> CoreAction.FORMAT_SD
        CameraAction.FACTORY_RESET -> CoreAction.FACTORY_RESET
    }

    fun update(u: CoreUpdateStatus): UpdateStatus = UpdateStatus(
        state = enumOf(u.state, UpdateState.UNKNOWN),
        currentVersion = u.current?.version.orEmpty(),
        currentCounter = u.current?.counter?.toInt() ?: 0,
        stagedVersion = u.staged?.version,
        stagedSha256 = u.staged?.sha256,
        progressPct = u.progressPct?.toInt(),
        code = u.code,
        armed = u.armed,
    )

    // ---- settings (API §10.1) ----

    private val json = Json { ignoreUnknownKeys = true }

    fun settings(text: String): SettingsDoc {
        val root = json.parseToJsonElement(text).jsonObject
        val schema = root["schema"]?.jsonArray.orEmpty().map { it.jsonObject }.map { o ->
            val options = (o["options"] as? JsonArray).orEmpty().map { it.jsonObject }
            SettingSpec(
                id = o.str("id").orEmpty(),
                group = o.str("group") ?: "Camera",
                label = o.str("label") ?: o.str("id").orEmpty(),
                help = o.str("help"),
                type = when (o.str("type")) { "enum" -> SettingType.ENUM; "bool" -> SettingType.BOOL; "int" -> SettingType.INT; "string" -> SettingType.STRING; else -> SettingType.UNKNOWN },
                options = options.map { SettingOption(it.str("value").orEmpty(), it.str("label") ?: it.str("value").orEmpty()) },
                min = (o["min"] as? JsonPrimitive)?.intOrNull,
                max = (o["max"] as? JsonPrimitive)?.intOrNull,
                apply = applyMode(o.str("apply")),
                numericOptions = options.isNotEmpty() && options.all { (it["value"] as? JsonPrimitive)?.let { v -> !v.isString && v.longOrNull != null } == true },
            )
        }
        val values = (root["values"] as? JsonObject).orEmpty().mapValues { (_, v) -> scalar(v) }
        return SettingsDoc(schema, values)
    }

    /** The PATCH body: values typed by the schema (bool, int and options the camera gave as numbers as JSON, the rest as strings). */
    fun settingsPatch(values: Map<String, String>, schema: List<SettingSpec>): String {
        val specs = schema.associateBy { it.id }
        val obj = JsonObject(
            values.mapValues { (id, v) ->
                val spec = specs[id]
                when {
                    spec?.type == SettingType.BOOL -> v.toBooleanStrictOrNull()?.let(::JsonPrimitive) ?: JsonPrimitive(v)
                    spec?.type == SettingType.INT || spec?.numericOptions == true -> v.toLongOrNull()?.let(::JsonPrimitive) ?: JsonPrimitive(v)
                    else -> JsonPrimitive(v)
                }
            },
        )
        return obj.toString()
    }

    fun applied(text: String): Map<String, ApplyMode> =
        (json.parseToJsonElement(text) as? JsonObject).orEmpty().mapValues { (_, v) -> applyMode((v as? JsonPrimitive)?.contentOrNull) }

    private fun applyMode(s: String?) = when (s) { "live" -> ApplyMode.LIVE; "restart" -> ApplyMode.RESTART; else -> ApplyMode.UNKNOWN }

    private fun JsonObject.str(k: String): String? = (this[k] as? JsonPrimitive)?.takeIf { it !is JsonNull }?.contentOrNull

    private fun scalar(v: JsonElement): String = when (v) {
        is JsonPrimitive -> v.booleanOrNull?.toString() ?: v.longOrNull?.toString() ?: v.contentOrNull.orEmpty()
        else -> v.toString()
    }

}
