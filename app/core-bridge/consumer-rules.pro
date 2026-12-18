# R8 keep rules for dtt-core's UniFFI bindings (package uniffi.dtt_core) and JNA.
# Applied to the app's release build through consumerProguardFiles.
#
# JNA binds the native functions by Java method name (Native.register), reads Structure fields by
# the names in @Structure.FieldOrder, and calls Kotlin callback objects through reflection. None of
# that may be renamed or removed. JNA ships no rules of its own.
# R8 full mode drops annotations unless asked, and JNA reads @Structure.FieldOrder at run time
# (without it: "Structure.getFieldOrder() ... does not provide enough names").
-keepattributes RuntimeVisibleAnnotations,AnnotationDefault
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**
# The generated bindings: FFI declarations, RustBuffer and other Structures, callback interfaces.
-keep class uniffi.dtt_core.** { *; }
