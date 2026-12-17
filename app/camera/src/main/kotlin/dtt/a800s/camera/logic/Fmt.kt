package dtt.a800s.camera.logic

import java.util.Locale

/** `String.format` in the root locale: wire formats and file names must not follow the device locale. */
fun String.fmt(vararg args: Any?): String = String.format(Locale.ROOT, this, *args)
