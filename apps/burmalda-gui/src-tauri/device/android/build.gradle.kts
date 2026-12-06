import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

val qpidSdk = providers.environmentVariable("BURMALDA_QPID_ANDROID_SDK").orNull

android {
    namespace = "com.burmalda.device"
    compileSdk = 37
    defaultConfig { minSdk = 24 }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
}

kotlin.compilerOptions.jvmTarget.set(JvmTarget.JVM_11)
kotlin.sourceSets.named("main") {
    kotlin.srcDir(if (qpidSdk == null) "src/noqpid/kotlin" else "src/qpid/kotlin")
    if (qpidSdk != null) {
        val sdkSource = file(qpidSdk).resolve("qpid/src/main/kotlin")
        require(sdkSource.resolve("solid/qpid/Qpid.kt").isFile) { "BURMALDA_QPID_ANDROID_SDK must be an Android QPID checkout" }
        kotlin.srcDir(sdkSource)
    }
}

dependencies {
    implementation(project(":tauri-android"))
    implementation("androidx.appcompat:appcompat:1.6.1")
    if (qpidSdk != null) {
        implementation("androidx.core:core-ktx:1.10.1")
        implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    }
}
