package dtt.a800s.ui.library

import dtt.a800s.camera.Clip

/**
 * The items of Library's list from top to bottom: [above] (keys of what stands before the clips),
 * then each group's header and its clips in rows of three.
 *
 * A new list can cut every row differently (each trip starts its own rows, a new clip moves the
 * others on by one), so a row's key alone does not hold the place on screen: [place] follows the clip.
 */
internal class LibraryRows(groups: List<LibraryGrouping.Group>, above: List<String> = emptyList()) {
    data class Section(val group: LibraryGrouping.Group, val header: String, val rows: List<List<Clip>>)

    /** An item on screen: its key, and px from the top of the list (negative: partly scrolled out). */
    data class Visible(val key: Any, val offset: Int)

    /** For `LazyListState.requestScrollToItem`. */
    data class Place(val item: Int, val offset: Int)

    val sections = groups.map { Section(it, "h:" + it.key, it.clips.chunked(3)) }

    private val items = HashMap<Any, Int>()
    private val rows = HashMap<Any, List<Clip>>()
    private val itemOfClip = HashMap<String, Int>()

    init {
        above.forEach { items[it] = items.size }
        for (s in sections) {
            items[s.header] = items.size
            for (row in s.rows) {
                val item = items.size
                items[rowKey(row)] = item
                rows[rowKey(row)] = row
                row.forEach { itemOfClip[it.id] = item }
            }
        }
    }

    /**
     * Where the list has to be when this takes the place of [old], of which [visible] is on screen:
     * at the top it stays there, else the topmost clip that is still listed stays where it is.
     * Null: it gets there by itself, as the first item's key holds its place.
     */
    fun place(old: LibraryRows, visible: List<Visible>): Place? {
        val first = visible.firstOrNull() ?: return null
        val oldFirst = old.items[first.key] ?: return null
        val newFirst = items[first.key]
        if (oldFirst == 0 && first.offset >= 0) return if (newFirst == 0) null else Place(0, 0)
        for (v in visible) {
            val item = old.rows[v.key]?.firstNotNullOfOrNull { itemOfClip[it.id] } ?: continue
            if (newFirst != null && item - newFirst == old.items.getValue(v.key) - oldFirst) return null
            return Place(item, -v.offset)
        }
        return null
    }

    companion object {
        const val OFFLINE = "offline"
        const val SAVED = "saved"
        fun savedKey(name: String) = "s:$name"
        fun rowKey(row: List<Clip>) = "r:" + row.first().id

        /** What stands above the clips without the camera: the note, and the files saved on the phone. */
        fun offline(saved: List<String>): List<String> = if (saved.isEmpty()) listOf(OFFLINE) else listOf(OFFLINE, SAVED) + saved.map(::savedKey)
    }
}
