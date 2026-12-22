import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    // The same app as the Tauri app (com.moosicbox): installed over it, it
    // keeps its library, downloads and settings.
    namespace = "com.moosicbox"
    compileSdk = 36
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.moosicbox"
        minSdk = 29
        targetSdk = 36
        // Release builds pass these (see .github/workflows/moosicbox-mobile.yml):
        // 100000000 plus the commit count, so every later build updates an
        // earlier one, and every build updates the Tauri app (whose version codes
        // come from its version: 16001 for 0.16.1).
        versionCode = (findProperty("moosicbox.versionCode") as String?)?.toInt() ?: 1
        versionName = findProperty("moosicbox.versionName") as String? ?: "0.1.0"
    }

    // The release key, the Tauri app's, kept out of the repository:
    // MOOSICBOX_ANDROID_KEYSTORE (the keystore), MOOSICBOX_ANDROID_KEYSTORE_PASSWORD
    // (its and the key's password) and MOOSICBOX_ANDROID_KEY_ALIAS (default
    // `upload`). Without them a release build is unsigned.
    val releaseSigning = System.getenv("MOOSICBOX_ANDROID_KEYSTORE")?.let { keystore ->
        val password = System.getenv("MOOSICBOX_ANDROID_KEYSTORE_PASSWORD")
            ?: error("MOOSICBOX_ANDROID_KEYSTORE_PASSWORD is not set")
        signingConfigs.create("release") {
            storeFile = file(keystore)
            storePassword = password
            keyAlias = System.getenv("MOOSICBOX_ANDROID_KEY_ALIAS") ?: "upload"
            keyPassword = password
        }
    }

    buildTypes {
        release { releaseSigning?.let { signingConfig = it } }
    }

    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("rustJniLibs"))

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { compilerOptions { jvmTarget = JvmTarget.JVM_17 } }

dependencies {
    implementation(project(":views"))
    // The playback service's media session: the media notification and the
    // lock screen's controls.
    implementation("androidx.media3:media3-session:1.4.0")
    implementation("androidx.media3:media3-common:1.4.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
}

// libmoosicbox_app_mobile.so, built for each ABI with the NDK's clang as its linker.
// `-Phyperchad.abis=arm64-v8a,x86_64` picks the ABIs (default arm64-v8a).
val abiTargets = mapOf(
    "arm64-v8a" to "aarch64-linux-android",
    "x86_64" to "x86_64-linux-android",
)
val abis = (findProperty("hyperchad.abis") as String? ?: "arm64-v8a").split(",").map { it.trim() }
val rustProfile = findProperty("hyperchad.rustProfile") as String? ?: "debug"
// `-Phyperchad.cargoConfig=<file>` passes extra Cargo configuration, such as a
// `[patch]` building against a local HyperChad checkout.
val cargoConfig = findProperty("hyperchad.cargoConfig") as String?
val repoRoot = rootDir.resolve("../../../..").canonicalFile
val rustTarget = repoRoot.resolve("target")

val buildRust by tasks.registering {
    description = "Builds libmoosicbox_app_mobile.so for the selected ABIs"
    outputs.dir(layout.buildDirectory.dir("rustJniLibs"))
    outputs.upToDateWhen { false }
    doLast {
        delete(layout.buildDirectory.dir("rustJniLibs"))
        val ndk = System.getenv("ANDROID_NDK_ROOT") ?: error("ANDROID_NDK_ROOT is not set: build in an Android shell")
        val host = if (System.getProperty("os.name").startsWith("Mac")) "darwin-x86_64" else "linux-x86_64"
        val bin = "$ndk/toolchains/llvm/prebuilt/$host/bin"
        for (abi in abis) {
            val triple = abiTargets[abi] ?: error("unsupported ABI $abi")
            val env = triple.uppercase().replace('-', '_')
            val clang = "$bin/${triple}26-clang"
            val command = mutableListOf("cargo", "build", "-p", "moosicbox_app_mobile", "--target", triple)
            if (rustProfile == "release") command += "--release"
            if (cargoConfig != null) command += listOf("--config", cargoConfig)
            providers.exec {
                workingDir = repoRoot
                commandLine(command)
                environment("CARGO_TARGET_${env}_LINKER", clang)
                environment("CC_${triple.replace('-', '_')}", clang)
                environment("AR_${triple.replace('-', '_')}", "$bin/llvm-ar")
                environment("CARGO_TARGET_DIR", rustTarget.path)
            }.result.get().assertNormalExitValue()
            copy {
                from(rustTarget.resolve("$triple/$rustProfile/libmoosicbox_app_mobile.so"))
                into(layout.buildDirectory.dir("rustJniLibs/$abi"))
            }
        }
    }
}

tasks.named("preBuild") { dependsOn(buildRust) }
