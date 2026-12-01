# Preserve Tauri plugin entry points and FCM service for JNI reflection and manifest instantiation.
-keep class io.theuth.push.PushPlugin { *; }
-keep class io.theuth.push.TheuthMessagingService { *; }
