plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "dev.mghub.app"
    compileSdk = 35
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "dev.mghub.app"
        minSdk = 29
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

// Build the Rust core for Android and drop the resulting .so files into
// jniLibs before the APK is packaged. Requires cargo-ndk and ANDROID_NDK_HOME
// (or an NDK installed under ANDROID_HOME).
val cargoNdk by tasks.registering(Exec::class) {
    val repoRoot = rootProject.projectDir.parentFile
    val ndkHome = System.getenv("ANDROID_NDK_HOME")
        ?: "${System.getenv("ANDROID_HOME") ?: System.getProperty("user.home") + "/Android/Sdk"}/ndk/27.2.12479018"
    val cargoBin = System.getProperty("user.home") + "/.cargo/bin"
    environment("ANDROID_NDK_HOME", ndkHome)
    environment("ANDROID_HOME", System.getenv("ANDROID_HOME") ?: System.getProperty("user.home") + "/Android/Sdk")
    environment("PATH", "$cargoBin:${System.getenv("PATH") ?: ""}")
    workingDir = repoRoot.resolve("core")
    val outDir = rootProject.projectDir.resolve("app/src/main/jniLibs").absolutePath
    commandLine(
        "$cargoBin/cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "-o", outDir,
        "build", "--release",
        "-p", "mghub-ffi",
    )
}

tasks.named("preBuild") {
    dependsOn(cargoNdk)
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    // UniFFI Kotlin bindings load libmghub_ffi.so through JNA.
    implementation("net.java.dev.jna:jna:5.15.0@aar")
    // Camera + ZXing for scanning pairing QR codes.
    implementation("androidx.camera:camera-core:1.4.1")
    implementation("androidx.camera:camera-camera2:1.4.1")
    implementation("androidx.camera:camera-lifecycle:1.4.1")
    implementation("androidx.camera:camera-view:1.4.1")
    implementation("com.google.zxing:core:3.5.3")
}
