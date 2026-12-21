import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.hyperchad.android"
    compileSdk = 36

    defaultConfig {
        minSdk = 26
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { compilerOptions { jvmTarget = JvmTarget.JVM_17 } }

dependencies {
    // A remote app verifies HTTPS with Android's trust store through
    // rustls-platform-verifier, whose Kotlin half must be the version of the
    // `rustls-platform-verifier-android` crate Cargo resolved; the app's settings
    // read it from `cargo metadata` (see the crate README).
    (findProperty("hyperchad.rustlsPlatformVerifier") as String?)?.let {
        implementation("org.rustls:rustls-platform-verifier:$it")
    }
    testImplementation("junit:junit:4.13.2")
}
