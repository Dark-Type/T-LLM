plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_1_8
    }
}

android {
    namespace = "com.adlamrub.androidfixture"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.adlamrub.androidfixture"
        minSdk = 34
        targetSdk = 34
        versionCode = 1
        versionName = "1.0"
    }
}

androidComponents {
    beforeVariants(selector().withBuildType("release")) {
        it.enable = false
    }
}
