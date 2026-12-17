package dtt.a800s.ui.map

/**
 * What a map draws under the track, decided the way the admin panel's kc-map.js does, plus the
 * privacy switch:
 * - [VECTOR]: OpenStreetMap's vector tiles (Shortbread) in the Home Assistant palettes;
 * - [RASTER]: tile.openstreetmap.org, when the vector map can't start;
 * - [PLAIN]: no tiles at all (switch off, offline, or both tile sources failed); the track is drawn
 *   on a plain background, as camweb does. Nothing is fetched.
 */
enum class MapBase { VECTOR, RASTER, PLAIN }

object MapBases {
    /**
     * @param tilesAllowed Settings → "Map tiles from OpenStreetMap".
     * @param online the phone's default network has validated internet (never the camera link,
     *   which has no internet capability and never becomes the default network).
     */
    fun choose(tilesAllowed: Boolean, online: Boolean, vectorFailed: Boolean, rasterFailed: Boolean): MapBase = when {
        !tilesAllowed || !online -> MapBase.PLAIN
        !vectorFailed -> MapBase.VECTOR
        !rasterFailed -> MapBase.RASTER
        else -> MapBase.PLAIN
    }

    /** How long the vector source may take to load its TileJSON before the raster fallback. */
    const val TILEJSON_TIMEOUT_MS = 10_000L

    /** Tile errors with no tile loaded that count as "the vector tiles don't work here". */
    const val TILE_ERRORS_TO_FAIL = 6

    /**
     * Whether a vector map that did start should give way to the raster fallback: the style failed
     * to load, the TileJSON never arrived, or tiles keep failing while none loads.
     */
    fun vectorFailed(styleError: Boolean, tileJsonLoaded: Boolean, msSinceStyle: Long, tileErrors: Int, tilesLoaded: Int): Boolean =
        styleError ||
            (!tileJsonLoaded && msSinceStyle >= TILEJSON_TIMEOUT_MS) ||
            (tilesLoaded == 0 && tileErrors >= TILE_ERRORS_TO_FAIL)

    /** "© OpenStreetMap" plus the TileJSON's attribution, without HTML and without repeating itself. */
    fun attribution(base: MapBase, sourceAttribution: String?): String? {
        if (base == MapBase.PLAIN) return null
        val parts = mutableListOf(OSM)
        sourceAttribution
            ?.replace(Regex("<[^>]*>"), "")?.replace("&copy;", "©")?.replace("&amp;", "&")
            ?.split('|', '·')?.map { it.trim() }?.filter { it.isNotEmpty() }
            ?.forEach { p -> if (parts.none { it.equals(p, ignoreCase = true) }) parts += p }
        return parts.joinToString(" · ")
    }

    const val OSM = "© OpenStreetMap"
    const val COPYRIGHT_URL = "https://www.openstreetmap.org/copyright"
}
