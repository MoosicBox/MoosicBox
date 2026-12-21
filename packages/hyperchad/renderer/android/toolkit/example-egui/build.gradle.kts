plugins {
    id("com.android.application")
}

android {
    namespace = "com.hyperchad.example.egui"
    compileSdk = 36
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.hyperchad.example.egui"
        minSdk = 26
        // egui draws the whole window and knows nothing of system bar insets:
        // Android 15+ targets are edge-to-edge, so keep the bars out of it
        // (see HyperChadEguiActivity).
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
    }

    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("rustJniLibs"))

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}


dependencies {
    // The egui toolkit's activity, which runs the app's `android_main`.
    implementation(project(":egui"))
}

// The app's Rust library, built for each ABI with the NDK's clang as its linker.
// `-Phyperchad.abis=x86_64,arm64-v8a` picks the ABIs (default: x86_64, for the emulator).
val abiTargets = mapOf(
    "arm64-v8a" to "aarch64-linux-android",
    "x86_64" to "x86_64-linux-android",
)
val abis = (findProperty("hyperchad.abis") as String? ?: "x86_64").split(",").map { it.trim() }
val rustProfile = findProperty("hyperchad.rustProfile") as String? ?: "debug"
val repoRoot = rootDir.resolve("../../../../..").canonicalFile
// Its own target directory: the same crate built without `egui` is the Views
// example's library.
val rustTarget = repoRoot.resolve("target/egui")

val buildRust by tasks.registering {
    description = "Builds libhyperchad_mobile_example.so with the egui renderer for the selected ABIs"
    inputs.property("abis", abis)
    inputs.property("profile", rustProfile)
    outputs.dir(layout.buildDirectory.dir("rustJniLibs"))
    outputs.upToDateWhen { false }
    doLast {
        // Only the selected ABIs: a library left from another selection never ships.
        delete(layout.buildDirectory.dir("rustJniLibs"))
        val ndk = System.getenv("ANDROID_NDK_ROOT") ?: error("ANDROID_NDK_ROOT is not set: build in `nix develop .#android`")
        val host = if (System.getProperty("os.name").startsWith("Mac")) "darwin-x86_64" else "linux-x86_64"
        val bin = "$ndk/toolchains/llvm/prebuilt/$host/bin"
        for (abi in abis) {
            val triple = abiTargets[abi] ?: error("unsupported ABI $abi")
            val env = triple.uppercase().replace('-', '_')
            val clang = "$bin/${triple}26-clang"
            val command = mutableListOf("cargo", "build", "-p", "hyperchad_mobile_example", "--features", "egui", "--target", triple)
            if (rustProfile == "release") command += "--release"
            providers.exec {
                workingDir = repoRoot
                commandLine(command)
                environment("CARGO_TARGET_${env}_LINKER", clang)
                environment("CC_${triple.replace('-', '_')}", clang)
                // GameActivity's glue is C++.
                environment("CXX_${triple.replace('-', '_')}", "$clang++")
                environment("AR_${triple.replace('-', '_')}", "$bin/llvm-ar")
                environment("CARGO_TARGET_DIR", rustTarget.path)
            }.result.get().assertNormalExitValue()
            copy {
                from(rustTarget.resolve("$triple/$rustProfile/libhyperchad_mobile_example.so"))
                // The C++ runtime GameActivity's glue links.
                from("$ndk/toolchains/llvm/prebuilt/$host/sysroot/usr/lib/$triple/libc++_shared.so")
                into(layout.buildDirectory.dir("rustJniLibs/$abi"))
            }
        }
    }
}

tasks.named("preBuild") { dependsOn(buildRust) }
