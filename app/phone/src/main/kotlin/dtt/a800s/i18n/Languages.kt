package dtt.a800s.i18n

import android.content.res.AssetManager
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/** Reads the translation tables of [I18n] from the app's assets: i18n/LANG/AREA.json, `{"English": "translation"}`. */
object Languages {
    fun load(assets: AssetManager, lang: String): Map<String, String> = buildMap {
        for (f in assets.list("i18n/$lang").orEmpty()) {
            if (f.endsWith(".json")) putAll(parse(assets.open("i18n/$lang/$f").use { it.readBytes().decodeToString() }))
        }
    }

    fun parse(json: String): Map<String, String> =
        Json.parseToJsonElement(json).jsonObject.mapValues { it.value.jsonPrimitive.content }

    /** Sets the texts to [lang] (one of [I18n.LANGUAGES]); reads nothing for English. */
    fun use(assets: AssetManager, lang: String) {
        if (lang != I18n.lang) I18n.set(lang, if (lang == "en") emptyMap() else load(assets, lang))
    }
}
