buildscript {
    repositories {
        google()
        mavenCentral()
    }
    dependencies {
        // AGP 8.13.2 + Kotlin 2.1.20 support Gradle 9.3.0 (Android Studio JBR 25+)
        // and Tauri 2.12.x Android plugin libraries (compileSdk 36 / Kotlin 2 DSL).
        classpath("com.android.tools.build:gradle:8.13.2")
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.1.20")
        // Available on classpath (not applied here); app/build.gradle.kts applies
        // com.google.gms.google-services only when app/google-services.json exists.
        classpath("com.google.gms:google-services:4.4.2")
    }
}

allprojects {
    repositories {
        google()
        mavenCentral()
    }
}

tasks.register("clean").configure {
    delete("build")
}
