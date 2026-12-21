plugins {
    id("com.android.library")
}

android {
    namespace = "com.hyperchad.egui"
    compileSdk = 36

    defaultConfig {
        minSdk = 26
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // The Java half of `android-activity`'s GameActivity backend, which the
    // egui renderer's `android` feature uses.
    api("androidx.games:games-activity:4.4.0")
    api("androidx.appcompat:appcompat:1.7.0")
    // One Kotlin standard library: AppCompat's and GameActivity's disagree.
    api(platform("org.jetbrains.kotlin:kotlin-bom:2.2.10"))
}
