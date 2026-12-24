package dtt.a800s.ui.map

import android.os.SystemClock
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import org.maplibre.android.camera.CameraUpdateFactory
import org.maplibre.android.geometry.LatLng
import org.maplibre.android.geometry.LatLngBounds
import org.maplibre.android.maps.MapLibreMap
import org.maplibre.android.maps.MapLibreMapOptions
import org.maplibre.android.maps.MapView
import org.maplibre.android.maps.Style
import org.maplibre.android.style.expressions.Expression
import org.maplibre.android.style.layers.CircleLayer
import org.maplibre.android.style.layers.FillLayer
import org.maplibre.android.style.layers.LineLayer
import org.maplibre.android.style.layers.Property
import org.maplibre.android.style.layers.PropertyFactory
import org.maplibre.android.style.sources.GeoJsonSource
import org.maplibre.android.tile.TileOperation
import org.maplibre.geojson.Feature
import org.maplibre.geojson.FeatureCollection
import org.maplibre.geojson.LineString
import org.maplibre.geojson.Point
import org.maplibre.geojson.Polygon

/** A point the map marks. Start and end of a trip, a hard brake, or where a clip was recorded. */
@Immutable
data class MapMarker(val lat: Double, val lon: Double, val kind: Kind) {
    enum class Kind { START, END, BRAKE, CLIP }
}

/**
 * What a [TrackMap] draws over the base map: [tracks] in the route colour (dimmed when a
 * [highlight] is given), the [highlight] (a clip's part of its trip) on top, and [markers].
 */
@Immutable
data class MapContent(
    val tracks: List<List<GpsLines.Line.Point>>,
    val highlight: List<GpsLines.Line.Point> = emptyList(),
    val markers: List<MapMarker> = emptyList(),
    /** The smallest area the camera shows, in metres each way. */
    val minSpanM: Double = TrackGeo.MIN_SPAN_M,
    /** What the camera shows at first instead of all that is drawn. */
    val focus: TrackGeo.Bounds? = null,
) {
    /** What the camera fits: the highlight if there is one, else every track. */
    val bounds: TrackGeo.Bounds?
        get() = focus ?: (if (highlight.size >= 2) TrackGeo.bounds(listOf(highlight)) else TrackGeo.bounds(tracks + listOf(markerPoints())))?.withMinSpan(minSpanM)

    private fun markerPoints() = markers.map { GpsLines.Line.Point(0, it.lat, it.lon, null, null, emptyList(), null) }
}

/** A place picked on the map: its middle as a dot and a ring of [radiusM] metres around it. */
@Immutable
data class MapArea(val lat: Double, val lon: Double, val radiusM: Double)

private const val VECTOR_SOURCE = "versatiles-shortbread" // the one source of light.json / dark.json
private const val RASTER_SOURCE = "osm-raster"
private const val TRACKS = "dtt-tracks"
private const val HIGHLIGHT = "dtt-highlight"
private const val MARKERS = "dtt-markers"
private const val MOVING = "dtt-moving"
private const val AREA = "dtt-area"

/** How close a map that follows its dot is: the streets around the car, moving visibly at town speed. */
private const val FOLLOW_ZOOM = 16.0

/**
 * How long the map takes to the dot's next place. A little longer than the player's steps come
 * apart (200 ms), so the map is still moving when the next one comes and never stands in between.
 */
private const val FOLLOW_MS = 260

/**
 * A map with a GPS track: MapLibre Native in a thin AndroidView wrapper (README "Maps").
 *
 * The base follows [MapBases.choose]: OpenStreetMap vector tiles in the Home Assistant palettes
 * (assets/map/{light,dark}.json, picked with the app theme), the OSM raster tiles if the vector map
 * fails, or no tiles at all when Settings → "Map tiles from OpenStreetMap" is off or the phone is
 * offline. The track and markers are style layers, so they look the same on every base.
 *
 * Non-[interactive] maps ignore touches, so a scrolling screen still scrolls over them.
 *
 * [moving]: latitude and longitude of a dot that moves over the [content] (a clip being played), or
 * null for none. Read outside composition: its steps compose nothing and leave the camera alone,
 * unless [follow] is set: then the map glides along under the dot, which stays in the middle.
 *
 * [area] is drawn over the content and leaves the camera alone too. [onTap] hears where the map was
 * tapped and how many metres a dp is there, to tell how exact a finger can be. [onLongPress] hears
 * where a finger was held.
 */
@Composable
fun TrackMap(
    content: MapContent,
    contentDescription: String,
    modifier: Modifier = Modifier,
    interactive: Boolean = true,
    fitPadding: PaddingValues = PaddingValues(32.dp),
    attributionPadding: PaddingValues = PaddingValues(8.dp),
    moving: () -> Pair<Double, Double>? = { null },
    follow: Boolean = false,
    area: MapArea? = null,
    onTap: ((lat: Double, lon: Double, metresPerDp: Double) -> Unit)? = null,
    onLongPress: ((lat: Double, lon: Double) -> Unit)? = null,
) {
    val env = LocalMapEnv.current
    val scheme = MaterialTheme.colorScheme
    val colors = MapColors(
        background = scheme.surfaceContainerHigh.toArgb(),
        track = scheme.primary.toArgb(),
        casing = (if (env.dark) Color(0xFF0D0E13) else Color.White).toArgb(),
        start = scheme.surface.toArgb(),
        end = scheme.primary.toArgb(),
        brake = scheme.tertiary.toArgb(),
        markerStroke = scheme.onSurface.toArgb(),
    )

    var vectorFailed by remember { mutableStateOf(false) }
    var rasterFailed by remember { mutableStateOf(false) }
    val base = MapBases.choose(env.tilesAllowed, env.online, vectorFailed, rasterFailed)
    val currentBase by rememberUpdatedState(base)

    val mapView = rememberMapView(interactive, colors.background)
    var map by remember { mutableStateOf<MapLibreMap?>(null) }
    var style by remember { mutableStateOf<Style?>(null) }
    var size by remember { mutableStateOf(IntSize.Zero) }
    var sourceAttribution by remember { mutableStateOf<String?>(null) }
    val probe = remember { VectorProbe() }

    DisposableEffect(mapView) {
        val fail = MapView.OnDidFailLoadingMapListener {
            when (currentBase) {
                MapBase.VECTOR -> probe.styleError = true
                MapBase.RASTER -> rasterFailed = true
                MapBase.PLAIN -> Unit
            }
        }
        val tiles = MapView.OnTileActionListener { op, _, _, _, _, _, source ->
            if (source == VECTOR_SOURCE) {
                if (op == TileOperation.Error) probe.tileErrors++
                if (op == TileOperation.EndParse) probe.tilesLoaded++
            }
        }
        mapView.addOnDidFailLoadingMapListener(fail)
        mapView.addOnTileActionListener(tiles)
        mapView.getMapAsync { m ->
            m.uiSettings.apply {
                isAttributionEnabled = false // drawn by this composable, compactly
                isLogoEnabled = false
                isCompassEnabled = false
                setAllGesturesEnabled(interactive)
                // Pan and zoom only: north stays up, no tilt.
                isRotateGesturesEnabled = false
                isTiltGesturesEnabled = false
            }
            m.setMaxZoomPreference(19.0)
            map = m
        }
        onDispose {
            mapView.removeOnDidFailLoadingMapListener(fail)
            mapView.removeOnTileActionListener(tiles)
        }
    }

    // The base map: set again when the base, the theme or the colours change.
    LaunchedEffect(map, base, env.dark, colors) {
        val m = map ?: return@LaunchedEffect
        style = null
        sourceAttribution = null
        probe.reset()
        m.setStyle(styleFor(base, env.dark, colors)) { s ->
            addOverlay(s, colors)
            probe.styleLoadedAt = SystemClock.elapsedRealtime()
            if (base == MapBase.RASTER) sourceAttribution = s.getSource(RASTER_SOURCE)?.attribution
            style = s
        }
    }

    // The vector map gives way to the raster one if its TileJSON or its tiles don't come.
    LaunchedEffect(style, base) {
        val s = style ?: return@LaunchedEffect
        if (base != MapBase.VECTOR) return@LaunchedEffect
        while (true) {
            val attribution = runCatching { s.getSource(VECTOR_SOURCE)?.attribution }.getOrNull()
            if (!attribution.isNullOrBlank()) sourceAttribution = attribution
            val failed = MapBases.vectorFailed(
                styleError = probe.styleError,
                tileJsonLoaded = !attribution.isNullOrBlank(),
                msSinceStyle = SystemClock.elapsedRealtime() - probe.styleLoadedAt,
                tileErrors = probe.tileErrors,
                tilesLoaded = probe.tilesLoaded,
            )
            if (failed) {
                vectorFailed = true
                return@LaunchedEffect
            }
            if (!attribution.isNullOrBlank() && probe.tilesLoaded > 0) return@LaunchedEffect
            delay(500)
        }
    }

    // A style error reported before the probe loop runs (the style itself didn't load).
    LaunchedEffect(map, base) {
        if (base != MapBase.VECTOR) return@LaunchedEffect
        while (style == null) {
            if (probe.styleError) {
                vectorFailed = true
                return@LaunchedEffect
            }
            delay(250)
        }
    }

    val density = LocalDensity.current
    val dir = LocalLayoutDirection.current
    LaunchedEffect(style, content, size, follow) {
        val s = style ?: return@LaunchedEffect
        val m = map ?: return@LaunchedEffect
        if (size.width == 0 || size.height == 0) return@LaunchedEffect
        updateOverlay(s, content)
        if (follow) return@LaunchedEffect // The dot leads the camera (below).
        val b = content.bounds ?: return@LaunchedEffect
        with(density) {
            val l = fitPadding.calculateStartPadding(dir).roundToPx()
            val t = fitPadding.calculateTopPadding().roundToPx()
            val r = fitPadding.calculateEndPadding(dir).roundToPx()
            val bo = fitPadding.calculateBottomPadding().roundToPx()
            // Padding larger than the view would make the fit fail; keep at least a third of each side.
            val pl = l.coerceAtMost(size.width / 3)
            val pr = r.coerceAtMost(size.width / 3)
            val pt = t.coerceAtMost(size.height / 2)
            val pb = bo.coerceAtMost(size.height / 2)
            m.moveCamera(CameraUpdateFactory.newLatLngBounds(LatLngBounds.from(b.north, b.east, b.south, b.west), pl, pt, pr, pb))
            if (m.cameraPosition.zoom > 16.5) m.moveCamera(CameraUpdateFactory.zoomTo(16.5))
        }
    }

    val dot by rememberUpdatedState(moving)
    LaunchedEffect(style, follow) {
        val s = style ?: return@LaunchedEffect
        val m = map ?: return@LaunchedEffect
        var there = false
        snapshotFlow { dot() }.distinctUntilChanged().collect { at ->
            if (follow && at != null) {
                val to = LatLng(at.first, at.second)
                if (there) m.easeCamera(CameraUpdateFactory.newLatLng(to), FOLLOW_MS, false)
                else m.moveCamera(CameraUpdateFactory.newLatLngZoom(to, FOLLOW_ZOOM))
                there = true
            }
            val f = at?.takeIf { !follow }?.let { (lat, lon) -> listOf(Feature.fromGeometry(Point.fromLngLat(lon, lat)).apply { addStringProperty("kind", MapMarker.Kind.CLIP.name) }) }
            s.getSourceAs<GeoJsonSource>(MOVING)?.setGeoJson(FeatureCollection.fromFeatures(f.orEmpty()))
        }
    }

    LaunchedEffect(style, area) {
        val s = style ?: return@LaunchedEffect
        s.getSourceAs<GeoJsonSource>(AREA)?.setGeoJson(FeatureCollection.fromFeatures(area?.let(::areaFeatures).orEmpty()))
    }

    val tapped by rememberUpdatedState(onTap)
    if (onTap != null) DisposableEffect(map) {
        val m = map ?: return@DisposableEffect onDispose {}
        val click = MapLibreMap.OnMapClickListener { at ->
            // Metres per pixel of the screen.
            tapped?.invoke(at.latitude, at.longitude, m.projection.getMetersPerPixelAtLatitude(at.latitude) * density.density)
            true
        }
        m.addOnMapClickListener(click)
        onDispose { m.removeOnMapClickListener(click) }
    }

    val held by rememberUpdatedState(onLongPress)
    if (onLongPress != null) DisposableEffect(map) {
        val m = map ?: return@DisposableEffect onDispose {}
        val hold = MapLibreMap.OnMapLongClickListener { at ->
            held?.invoke(at.latitude, at.longitude)
            true
        }
        m.addOnMapLongClickListener(hold)
        onDispose { m.removeOnMapLongClickListener(hold) }
    }

    val uri = LocalUriHandler.current
    val haptics = rememberHaptics()
    Box(modifier.semantics { this.contentDescription = contentDescription }.onSizeChanged { size = it }) {
        AndroidView(factory = { mapView }, modifier = Modifier.matchParentSize())
        // Drawn here and not on the map: it stands still while the map moves. As the CLIP marker looks.
        if (follow) Canvas(Modifier.align(Alignment.Center).size(24.dp)) {
            drawCircle(Color(colors.end), radius = 9.dp.toPx())
            drawCircle(Color(colors.markerStroke), radius = 10.5.dp.toPx(), style = Stroke(3.dp.toPx()))
        }
        if (!interactive) {
            // Takes the touches without consuming them: the screen around keeps scrolling.
            Box(Modifier.matchParentSize().pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } })
        }
        MapBases.attribution(base, sourceAttribution)?.let { text ->
            Surface(
                color = MaterialTheme.colorScheme.surfaceContainerHighest.copy(alpha = 0.85f),
                shape = RoundedCornerShape(8.dp),
                modifier = Modifier.align(Alignment.BottomEnd).padding(attributionPadding)
                    .clickable(onClickLabel = tr("OpenStreetMap copyright")) { haptics.perform(HapticEvent.Press); uri.openUri(MapBases.COPYRIGHT_URL) },
            ) {
                Text(
                    text, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurface,
                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
        }
    }
}

@Immutable
private data class MapColors(
    val background: Int,
    val track: Int,
    val casing: Int,
    val start: Int,
    val end: Int,
    val brake: Int,
    val markerStroke: Int,
)

/** What the vector map has done since its style loaded; read by the fallback check. */
private class VectorProbe {
    var styleError = false
    var styleLoadedAt = Long.MAX_VALUE
    var tileErrors = 0
    var tilesLoaded = 0

    fun reset() {
        styleError = false
        styleLoadedAt = Long.MAX_VALUE
        tileErrors = 0
        tilesLoaded = 0
    }
}

private fun hex(argb: Int) = "#%06X".format(argb and 0xFFFFFF)

private fun styleFor(base: MapBase, dark: Boolean, c: MapColors): Style.Builder = when (base) {
    MapBase.VECTOR -> Style.Builder().fromUri("asset://map/${if (dark) "dark" else "light"}.json")
    // OSM's raster tiles; dark themes invert them, as the admin panel (and Home Assistant) do in CSS.
    MapBase.RASTER -> Style.Builder().fromJson(
        """
        {"version":8,
         "sources":{"$RASTER_SOURCE":{"type":"raster","tiles":["https://tile.openstreetmap.org/{z}/{x}/{y}.png"],
           "tileSize":256,"maxzoom":19,
           "attribution":"<a href=\"${MapBases.COPYRIGHT_URL}\">&copy; OpenStreetMap</a>"}},
         "layers":[{"id":"background","type":"background","paint":{"background-color":"${hex(c.background)}"}},
           {"id":"osm","type":"raster","source":"$RASTER_SOURCE","paint":${
            if (dark) """{"raster-brightness-min":0.9,"raster-brightness-max":0.08,"raster-hue-rotate":180,"raster-saturation":-0.3}""" else "{}"
        }}]}
        """.trimIndent(),
    )
    // No tiles, nothing fetched: the track on a plain background (the camweb approach).
    MapBase.PLAIN -> Style.Builder().fromJson(
        """{"version":8,"sources":{},"layers":[{"id":"background","type":"background","paint":{"background-color":"${hex(c.background)}"}}]}""",
    )
}

private fun addOverlay(s: Style, c: MapColors) {
    s.addSource(GeoJsonSource(TRACKS))
    s.addSource(GeoJsonSource(HIGHLIGHT))
    s.addSource(GeoJsonSource(MARKERS))
    s.addSource(GeoJsonSource(MOVING))
    s.addSource(GeoJsonSource(AREA))
    val round = arrayOf(PropertyFactory.lineCap(Property.LINE_CAP_ROUND), PropertyFactory.lineJoin(Property.LINE_JOIN_ROUND))
    s.addLayer(LineLayer("$TRACKS-casing", TRACKS).withProperties(*round, PropertyFactory.lineColor(c.casing), PropertyFactory.lineWidth(7f), PropertyFactory.lineOpacity(Expression.get("casing"))))
    s.addLayer(LineLayer(TRACKS, TRACKS).withProperties(*round, PropertyFactory.lineColor(c.track), PropertyFactory.lineWidth(4f), PropertyFactory.lineOpacity(Expression.get("opacity"))))
    s.addLayer(LineLayer("$HIGHLIGHT-casing", HIGHLIGHT).withProperties(*round, PropertyFactory.lineColor(c.casing), PropertyFactory.lineWidth(10f)))
    s.addLayer(LineLayer(HIGHLIGHT, HIGHLIGHT).withProperties(*round, PropertyFactory.lineColor(c.track), PropertyFactory.lineWidth(6f)))
    fun markers(kind: MapMarker.Kind, radius: Float, fill: Int, stroke: Int, strokeWidth: Float, source: String = MARKERS) =
        CircleLayer("$source-${kind.name.lowercase()}", source)
            .withFilter(Expression.eq(Expression.get("kind"), Expression.literal(kind.name)))
            .withProperties(
                PropertyFactory.circleRadius(radius), PropertyFactory.circleColor(fill),
                PropertyFactory.circleStrokeColor(stroke), PropertyFactory.circleStrokeWidth(strokeWidth),
            )
    s.addLayer(markers(MapMarker.Kind.START, 6f, c.start, c.track, 3f))
    s.addLayer(markers(MapMarker.Kind.END, 7f, c.end, c.casing, 2.5f))
    s.addLayer(markers(MapMarker.Kind.BRAKE, 6f, c.brake, c.casing, 2f))
    s.addLayer(FillLayer(AREA, AREA).withProperties(PropertyFactory.fillColor(c.track), PropertyFactory.fillOpacity(0.18f)))
    s.addLayer(LineLayer("$AREA-ring", AREA).withProperties(*round, PropertyFactory.lineColor(c.track), PropertyFactory.lineWidth(2f)))
    for (source in listOf(MARKERS, MOVING, AREA)) s.addLayer(markers(MapMarker.Kind.CLIP, 9f, c.end, c.markerStroke, 3f, source))
}

private fun updateOverlay(s: Style, content: MapContent) {
    val dim = content.highlight.size >= 2
    val lines = content.tracks.filter { it.size >= 2 }.map { t ->
        Feature.fromGeometry(LineString.fromLngLats(t.map { Point.fromLngLat(it.lon, it.lat) })).apply {
            addNumberProperty("opacity", if (dim) 0.45 else 0.9)
            addNumberProperty("casing", if (dim) 0.3 else 0.8)
        }
    }
    s.getSourceAs<GeoJsonSource>(TRACKS)?.setGeoJson(FeatureCollection.fromFeatures(lines))
    val hl = if (dim) listOf(Feature.fromGeometry(LineString.fromLngLats(content.highlight.map { Point.fromLngLat(it.lon, it.lat) }))) else emptyList()
    s.getSourceAs<GeoJsonSource>(HIGHLIGHT)?.setGeoJson(FeatureCollection.fromFeatures(hl))
    val pts = content.markers.map { mk ->
        Feature.fromGeometry(Point.fromLngLat(mk.lon, mk.lat)).apply { addStringProperty("kind", mk.kind.name) }
    }
    s.getSourceAs<GeoJsonSource>(MARKERS)?.setGeoJson(FeatureCollection.fromFeatures(pts))
}

private fun areaFeatures(a: MapArea): List<Feature> {
    val ring = TrackGeo.ring(a.lat, a.lon, a.radiusM).map { (lat, lon) -> Point.fromLngLat(lon, lat) }
    return listOf(
        Feature.fromGeometry(Polygon.fromLngLats(listOf(ring))),
        Feature.fromGeometry(Point.fromLngLat(a.lon, a.lat)).apply { addStringProperty("kind", MapMarker.Kind.CLIP.name) },
    )
}

/** A MapView tied to the screen's lifecycle and destroyed with the composable. */
@Composable
private fun rememberMapView(interactive: Boolean, background: Int): MapView {
    val context = LocalContext.current
    val mapView = remember {
        Maps.start(context)
        MapView(
            context,
            MapLibreMapOptions.createFromAttributes(context)
                // TextureView: clips to rounded corners and scrolls with the screen.
                .textureMode(true)
                .attributionEnabled(false).logoEnabled(false).compassEnabled(false)
                .rotateGesturesEnabled(false).tiltGesturesEnabled(false)
                .scrollGesturesEnabled(interactive).zoomGesturesEnabled(interactive)
                .doubleTapGesturesEnabled(interactive).quickZoomGesturesEnabled(interactive)
                .foregroundLoadColor(background),
        )
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, mapView) {
        mapView.onCreate(null)
        var state = Lifecycle.State.CREATED
        val observer = LifecycleEventObserver { _, e ->
            when (e) {
                Lifecycle.Event.ON_START -> { mapView.onStart(); state = Lifecycle.State.STARTED }
                Lifecycle.Event.ON_RESUME -> { mapView.onResume(); state = Lifecycle.State.RESUMED }
                Lifecycle.Event.ON_PAUSE -> { mapView.onPause(); state = Lifecycle.State.STARTED }
                Lifecycle.Event.ON_STOP -> { mapView.onStop(); state = Lifecycle.State.CREATED }
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            if (state == Lifecycle.State.RESUMED) mapView.onPause()
            if (state.isAtLeast(Lifecycle.State.STARTED)) mapView.onStop()
            mapView.onDestroy()
        }
    }
    return mapView
}
