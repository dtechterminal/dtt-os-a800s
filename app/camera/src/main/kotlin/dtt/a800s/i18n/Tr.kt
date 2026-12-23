package dtt.a800s.i18n

import java.util.Locale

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

    /** Languages written from right to left. */
    private val RIGHT_TO_LEFT = setOf("fa")

    private class Table(val lang: String, val texts: Map<String, String>)

    @Volatile private var table = Table("en", emptyMap())

    /** The language of the texts now, one of [LANGUAGES]. */
    val lang: String get() = table.lang

    val rightToLeft: Boolean get() = lang in RIGHT_TO_LEFT

    fun set(lang: String, texts: Map<String, String>) { table = Table(lang, texts) }

    /** For dates and numbers in the app's texts: the app makes [localeFor] the process's default with [set]. */
    val locale: Locale get() = Locale.getDefault()

    /**
     * The locale for dates and numbers beside texts in [lang]. [phone]: the phone's locales in its
     * order. Its own for that language where it has one (the region decides 12 or 24 hours), else
     * [lang] in the phone's region. Persian with the digits 0-9, which is what the camera, its clip
     * names and the drawn figures use.
     */
    fun localeFor(lang: String, phone: List<Locale>): Locale {
        val region = phone.map { it.country }.firstOrNull { it.length == 2 }.orEmpty()
        val l = phone.firstOrNull { it.language == lang && it.country.isNotEmpty() } ?: Locale.Builder().setLanguage(lang).setRegion(region).build()
        return if (lang == "fa") Locale.Builder().setLocale(l.stripExtensions()).setUnicodeLocaleKeyword("nu", "latn").build() else l
    }

    /** The first of [tags] (the phone's languages, in its order) the app has; English when there is none. */
    fun firstOf(tags: List<String>): String = tags.map { base(it) }.firstOrNull { l -> LANGUAGES.any { it.first == l } } ?: "en"

    private fun base(tag: String) = tag.substringBefore('-').substringBefore('_').lowercase(Locale.ROOT)

    /** The supported language for a BCP 47 tag such as `pt-PT` or `ru`; English when there is none. */
    fun match(tag: String): String = firstOf(listOf(tag))

    /** What separates an English text from a note that tells it from the same words elsewhere: `Drive##drivetrain`. */
    const val NOTE = "##"

    internal fun text(key: String): String = table.texts[key] ?: key.substringBefore(NOTE)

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

/**
 * Marks a literal as a text to translate where [tr] can't be called yet because the language is
 * set later: an enum's constructor, a list made once. Show it with [trOf].
 */
fun trKey(text: String): String = text

/**
 * A text known only at run time in the user's language: one marked with [trKey], or the camera's
 * own English (errors, heat steps: app/i18n/camera.txt). Unknown texts stay as they are.
 */
fun trOf(text: String): String = I18n.text(text)

/** An error's words, "code: sentence" as [dtt.a800s.camera.CameraApiException] makes them: the sentence in the user's language, the code as it is. */
fun trError(message: String): String {
    val code = message.substringBefore(": ", "")
    return if (code.isNotEmpty() && code.all { it in 'a'..'z' || it == '_' }) "$code: ${trOf(message.substringAfter(": "))}" else trOf(message)
}
