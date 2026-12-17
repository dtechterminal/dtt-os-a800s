package dtt.spike.connect.logic

/**
 * A tiny ordered JSON model with two renderers: JSON and an indented plain-text form.
 * Kept here (instead of org.json) so it runs and is tested on a plain JVM.
 */
sealed interface JV {
    data class Str(val v: String) : JV
    data class Num(val v: Number) : JV
    data class Bool(val v: Boolean) : JV
    data object Null : JV
    data class Obj(val fields: List<Pair<String, JV>>) : JV
    data class Arr(val items: List<JV>) : JV
}

class ObjBuilder {
    private val fields = mutableListOf<Pair<String, JV>>()

    /** Adds a field. Values are converted with [jv]. */
    fun put(key: String, value: Any?) {
        fields += key to jv(value)
    }

    /** Adds a field only when the value is not null. */
    fun putIfNotNull(key: String, value: Any?) {
        if (value != null) put(key, value)
    }

    fun build(): JV.Obj = JV.Obj(fields.toList())
}

fun obj(block: ObjBuilder.() -> Unit): JV.Obj = ObjBuilder().apply(block).build()

fun jv(value: Any?): JV = when (value) {
    null -> JV.Null
    is JV -> value
    is String -> JV.Str(value)
    is Boolean -> JV.Bool(value)
    is Double -> if (value.isNaN() || value.isInfinite()) JV.Null else JV.Num(value)
    is Float -> if (value.isNaN() || value.isInfinite()) JV.Null else JV.Num(value)
    is Number -> JV.Num(value)
    is Enum<*> -> JV.Str(value.name.lowercase())
    is Map<*, *> -> JV.Obj(value.entries.map { (k, v) -> k.toString() to jv(v) })
    is Iterable<*> -> JV.Arr(value.map { jv(it) })
    is Array<*> -> JV.Arr(value.map { jv(it) })
    else -> JV.Str(value.toString())
}

fun jsonString(s: String): String {
    val sb = StringBuilder(s.length + 2)
    sb.append('"')
    for (c in s) {
        when (c) {
            '"' -> sb.append("\\\"")
            '\\' -> sb.append("\\\\")
            '\n' -> sb.append("\\n")
            '\r' -> sb.append("\\r")
            '\t' -> sb.append("\\t")
            '\b' -> sb.append("\\b")
            '\u000C' -> sb.append("\\f")
            ' ', ' ' -> sb.append("\\u").append(c.code.toString(16).padStart(4, '0'))
            else -> if (c.code < 0x20) {
                sb.append("\\u").append(c.code.toString(16).padStart(4, '0'))
            } else {
                sb.append(c)
            }
        }
    }
    sb.append('"')
    return sb.toString()
}

private fun numString(n: Number): String = when (n) {
    is Double, is Float -> {
        val d = n.toDouble()
        if (d == Math.rint(d) && kotlin.math.abs(d) < 1e15) d.toLong().toString() else d.toString()
    }
    else -> n.toString()
}

/** Pretty JSON with two-space indentation. */
fun JV.toJson(indent: Int = 0): String {
    val pad = "  ".repeat(indent)
    val inner = "  ".repeat(indent + 1)
    return when (this) {
        is JV.Str -> jsonString(v)
        is JV.Num -> numString(v)
        is JV.Bool -> v.toString()
        JV.Null -> "null"
        is JV.Obj -> if (fields.isEmpty()) "{}" else fields.joinToString(
            separator = ",\n", prefix = "{\n", postfix = "\n$pad}",
        ) { (k, v) -> "$inner${jsonString(k)}: ${v.toJson(indent + 1)}" }
        is JV.Arr -> if (items.isEmpty()) "[]" else items.joinToString(
            separator = ",\n", prefix = "[\n", postfix = "\n$pad]",
        ) { "$inner${it.toJson(indent + 1)}" }
    }
}

private fun JV.scalarText(): String? = when (this) {
    is JV.Str -> v
    is JV.Num -> numString(v)
    is JV.Bool -> if (v) "yes" else "no"
    JV.Null -> "-"
    is JV.Obj -> if (fields.isEmpty()) "(none)" else null
    is JV.Arr -> if (items.isEmpty()) "(none)" else null
}

/** Indented, human-readable text (YAML-like, but not meant to be parsed). */
fun JV.toText(): String = buildString { renderText(this@toText, 0) }.trimEnd()

private fun StringBuilder.renderText(v: JV, indent: Int) {
    val pad = "  ".repeat(indent)
    when (v) {
        is JV.Obj -> for ((k, child) in v.fields) {
            val s = child.scalarText()
            if (s != null) {
                append(pad).append(k).append(": ").append(s.replace("\n", "\n$pad  ")).append('\n')
            } else {
                append(pad).append(k).append(":\n")
                renderText(child, indent + 1)
            }
        }
        is JV.Arr -> for (child in v.items) {
            val s = child.scalarText()
            if (s != null) {
                append(pad).append("- ").append(s).append('\n')
            } else {
                // Render the child one level deeper, then turn its first indent into "- ".
                val sub = StringBuilder().apply { renderText(child, indent + 1) }.toString()
                val inner = "  ".repeat(indent + 1)
                append(pad).append("- ").append(sub.removePrefix(inner))
            }
        }
        else -> append(pad).append(v.scalarText()).append('\n')
    }
}
