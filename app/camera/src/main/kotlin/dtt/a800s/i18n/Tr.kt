package dtt.a800s.i18n

/**
 * The app's texts in the user's language. The English text in the code is the key:
 * `tr("Format card")`, `tr("{0} of {1} clips", a, b)`, `trn(n, "{0} clip", "{0} clips")`.
 * A text without a translation stays English. The tables are app/phone/src/main/assets/i18n/
 * LANG/AREA.json (docs: app/README.md "Languages").
 */
object I18n {
    /** Code, own name. English first, then as the picker shows them. */
    val LANGUAGES: List<Pair<String, String>> = listOf(
        "en" to "English", "hi" to "हिन्दी", "es" to "Español", "pt" to "Português (Brasil)",
        "ru" to "Русский", "tr" to "Türkçe", "pl" to "Polski", "fa" to "فارسی",
    )

    /** What separates the plural forms of a [trn] key and of its translation. */
    const val FORMS = "||"

    private class Table(val lang: String, val texts: Map<String, String>)

    @Volatile private var table = Table("en", emptyMap())

    /** The language of the texts now, one of [LANGUAGES]. */
    val lang: String get() = table.lang

    fun set(lang: String, texts: Map<String, String>) { table = Table(lang, texts) }

    /** The supported language for a BCP 47 tag such as `pt-PT` or `ru`; English when there is none. */
    fun match(tag: String): String =
        tag.substringBefore('-').substringBefore('_').lowercase().let { l -> LANGUAGES.firstOrNull { it.first == l }?.first ?: "en" }

    internal fun text(key: String): String = table.texts[key] ?: key

    internal fun plural(n: Long, one: String, other: String): String {
        val t = table
        val forms = t.texts[one + FORMS + other]?.split(FORMS) ?: return if (n == 1L) one else other
        return forms[pluralForm(t.lang, n).coerceAtMost(forms.lastIndex)]
    }

    /**
     * Which form of a translation [n] takes (CLDR, whole numbers). es, tr, en: one, other.
     * hi, pt, fa: 0 and 1 are one. ru, pl: one, few, many.
     */
    fun pluralForm(lang: String, n: Long): Int {
        val n10 = n % 10
        val n100 = n % 100
        val few = n10 in 2..4 && n100 !in 12..14
        return when (lang) {
            "ru" -> if (n10 == 1L && n100 != 11L) 0 else if (few) 1 else 2
            "pl" -> if (n == 1L) 0 else if (few) 1 else 2
            "hi", "pt", "fa" -> if (n in 0..1) 0 else 1
            else -> if (n == 1L) 0 else 1
        }
    }

    /** `{0}`, `{1}` … replaced by [args]; everything else, braces too, stays. */
    internal fun fill(text: String, args: Array<out Any?>): String {
        if (args.isEmpty() || '{' !in text) return text
        val out = StringBuilder(text.length + 16)
        var i = 0
        while (i < text.length) {
            val c = text[i]
            if (c == '{' && i + 2 < text.length && text[i + 2] == '}' && text[i + 1] in '0'..'9' && text[i + 1] - '0' < args.size) {
                out.append(args[text[i + 1] - '0'])
                i += 3
            } else {
                out.append(c)
                i++
            }
        }
        return out.toString()
    }
}

/** [text] in the user's language, `{0}` … filled with [args]. [text] must be a literal. */
fun tr(text: String, vararg args: Any?): String = I18n.fill(I18n.text(text), args)

/** The form of a text for [n]; `{0}` is [n], `{1}` … are [args]. */
fun trn(n: Number, one: String, other: String, vararg args: Any?): String =
    I18n.fill(I18n.plural(n.toLong(), one, other), arrayOf(n, *args))
