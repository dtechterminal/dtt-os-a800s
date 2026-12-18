# App-specific R8 rules for the release build (phone/build.gradle.kts).
# Libraries ship their own rules; UniFFI and JNA rules come from core-bridge/consumer-rules.pro.

# Navigation 3 saves the back stack through kotlinx.serialization and restores keys by class.
# kotlinx.serialization's bundled rules keep the serializers; this also keeps the key classes
# whole, so a restored back stack always finds them.
-keep class * implements androidx.navigation3.runtime.NavKey { *; }

# Readable stack traces in bug reports from GitHub builds (the mapping file is kept per release).
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
