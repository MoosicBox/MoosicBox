import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "com.hyperchad.example"
    compileSdk = 36
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.hyperchad.example"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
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
    implementation(project(":compose"))
    implementation("androidx.activity:activity-compose:1.10.1")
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
val rustTarget = repoRoot.resolve("target")

val buildRust by tasks.registering {
    description = "Builds libhyperchad_mobile_example.so for the selected ABIs"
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
            val command = mutableListOf("cargo", "build", "-p", "hyperchad_mobile_example", "--target", triple)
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
