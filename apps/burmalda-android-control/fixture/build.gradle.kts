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
    namespace = "com.burmalda.androidfixture"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.burmalda.androidfixture"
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
