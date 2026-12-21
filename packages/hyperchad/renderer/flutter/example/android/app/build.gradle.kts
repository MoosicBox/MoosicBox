plugins {
    id("com.android.application")
    id("kotlin-android")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

android {
    namespace = "com.hyperchad.flutter.example"
    compileSdk = flutter.compileSdkVersion
    // The NDK the Rust library is built with (`nix develop .#android`'s), which
    // also strips it.
    ndkVersion = System.getenv("ANDROID_NDK_ROOT")
        ?.let { file("$it/source.properties").readLines().firstOrNull { line -> line.startsWith("Pkg.Revision") } }
        ?.substringAfter("=")?.trim()
        ?: flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = JavaVersion.VERSION_17.toString()
    }

    defaultConfig {
        applicationId = "com.hyperchad.flutter.example"
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    buildTypes {
        release {
            // An example: signed with the debug keys, so `flutter run --release` works.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("rustJniLibs"))

    // Flutter points CMake at an empty project only to make AGP fetch the NDK;
    // the NDK is already here (and the Nix SDK has no CMake to fetch).
    externalNativeBuild { cmake { path = null } }
}

// The app's Rust library (the mobile example with its `flutter` feature, which
// exports the C interface), built for each ABI with the NDK's clang as its
// linker. `-Phyperchad.abis=x86_64,arm64-v8a` picks the ABIs (default:
// arm64-v8a); build in `nix develop .#android`.
val abiTargets = mapOf(
    "arm64-v8a" to "aarch64-linux-android",
    "x86_64" to "x86_64-linux-android",
)
val abis = (findProperty("hyperchad.abis") as String? ?: "arm64-v8a").split(",").map { it.trim() }
val rustProfile = findProperty("hyperchad.rustProfile") as String? ?: "debug"
val repoRoot = rootDir.resolve("../../../../../..").canonicalFile
val rustTarget = repoRoot.resolve("target/flutter")

val buildRust by tasks.registering {
    description = "Builds libhyperchad_mobile_example.so for the selected ABIs"
    inputs.property("abis", abis)
    inputs.property("profile", rustProfile)
    outputs.dir(layout.buildDirectory.dir("rustJniLibs"))
    outputs.upToDateWhen { false }
    doLast {
        delete(layout.buildDirectory.dir("rustJniLibs"))
        val ndk = System.getenv("ANDROID_NDK_ROOT") ?: error("ANDROID_NDK_ROOT is not set: build in `nix develop .#android`")
        val host = if (System.getProperty("os.name").startsWith("Mac")) "darwin-x86_64" else "linux-x86_64"
        val bin = "$ndk/toolchains/llvm/prebuilt/$host/bin"
        for (abi in abis) {
            val triple = abiTargets[abi] ?: error("unsupported ABI $abi")
            val env = triple.uppercase().replace('-', '_')
            val clang = "$bin/${triple}26-clang"
            val command = mutableListOf(
                "cargo", "build", "-p", "hyperchad_mobile_example", "--features", "flutter", "--target", triple,
            )
            if (rustProfile == "release") command += "--release"
            providers.exec {
                workingDir = repoRoot
                commandLine(command)
                environment("CARGO_TARGET_${env}_LINKER", clang)
                environment("CC_${triple.replace('-', '_')}", clang)
                environment("AR_${triple.replace('-', '_')}", "$bin/llvm-ar")
                environment("CARGO_TARGET_DIR", rustTarget.path)
            }.result.get().assertNormalExitValue()
            copy {
                from(rustTarget.resolve("$triple/$rustProfile/libhyperchad_mobile_example.so"))
                into(layout.buildDirectory.dir("rustJniLibs/$abi"))
            }
        }
    }
}

tasks.named("preBuild") { dependsOn(buildRust) }

flutter {
    source = "../.."
}
