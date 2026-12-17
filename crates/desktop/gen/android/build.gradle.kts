buildscript {
    repositories {
        google()
        mavenCentral()
    }
    dependencies {
        // AGP 9.5.3 (min Gradle 9.6.0) + Kotlin 2.5.0 on Gradle 9.9.4. Tauri 2.12.x Android
        // plugin libraries still apply org.jetbrains.kotlin.android, so gradle.properties opts
        // out of AGP 9's built-in Kotlin and new DSL (android.builtInKotlin / android.newDsl).
        classpath("com.android.tools.build:gradle:9.5.3")
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0")
        // Available on classpath (not applied here); app/build.gradle.kts applies
        // com.google.gms.google-services only when app/google-services.json exists.
        classpath("com.google.gms:google-services:4.6.0")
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
