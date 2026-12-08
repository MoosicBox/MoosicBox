import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val keyProperties =
        Properties().apply {
            val propFile = rootProject.file("key.properties")
            if (propFile.exists()) {
                propFile.inputStream().use { load(it) }
            }
        }

val tauriProperties =
        Properties().apply {
            val propFile = file("tauri.properties")
            if (propFile.exists()) {
                propFile.inputStream().use { load(it) }
            }
        }

android {
    compileSdk = 36
    ndkVersion = "30.0.16248370"
    namespace = "com.moosicbox"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.moosicbox"
        minSdk = 34
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
        ndk { abiFilters += listOf("armeabi-v7a", "arm64-v8a", "x86", "x86_64") }
    }
    signingConfigs {
        // key.properties only exists where release builds are signed (CI), so
        // debug builds work without it.
        if (keyProperties.isNotEmpty()) {
            create("release") {
                keyAlias = keyProperties["keyAlias"] as String
                keyPassword = keyProperties["keyPassword"] as String
                storeFile = file(keyProperties["storeFile"] as String)
                storePassword = keyProperties["storePassword"] as String
            }
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isMinifyEnabled = false
            proguardFiles(
                    *fileTree(".") { include("**/*.pro") }
                            .plus(getDefaultProguardFile("proguard-android-optimize.txt"))
                            .toList()
                            .toTypedArray()
            )
            signingConfig = signingConfigs.findByName("release")
        }
    }
}

kotlin { compilerOptions { jvmTarget = JvmTarget.JVM_1_8 } }

rust { rootDirRel = "../../../" }

// The Rust side verifies TLS with Android's own trust store
// (`rustls-platform-verifier`), through a small Kotlin component of the same
// version as the `rustls-platform-verifier-android` crate in Cargo.lock.
repositories {
    maven {
        url = uri("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/")
    }
}

abstract class RustlsPlatformVerifierVersion :
        ValueSource<String, RustlsPlatformVerifierVersion.Params> {
    interface Params : ValueSourceParameters {
        val lockFile: RegularFileProperty
    }

    override fun obtain(): String {
        val lines = parameters.lockFile.get().asFile.readLines()
        val name = lines.indexOfFirst { it.trim() == "name = \"rustls-platform-verifier-android\"" }
        return lines.drop(name + 1)
                .firstOrNull { it.trimStart().startsWith("version = ") }
                ?.substringAfter('"')
                ?.substringBefore('"')
                ?.takeIf { name >= 0 && it.isNotEmpty() }
                ?: error("rustls-platform-verifier-android not found in Cargo.lock")
    }
}

val rustlsPlatformVerifierVersion =
        providers.of(RustlsPlatformVerifierVersion::class.java) {
            parameters.lockFile.set(rootProject.layout.projectDirectory.file("../../../../../../Cargo.lock"))
        }

dependencies {
    implementation("androidx.media3:media3-ui:1.4.0")
    implementation("androidx.media3:media3-session:1.4.0")
    implementation("androidx.media3:media3-exoplayer:1.4.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    implementation("androidx.webkit:webkit:1.6.1")
    implementation("androidx.appcompat:appcompat:1.6.1")
    implementation("com.google.android.material:material:1.8.0")
    implementation("org.rustls:rustls-platform-verifier:${rustlsPlatformVerifierVersion.get()}")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = "tauri.build.gradle.kts")
