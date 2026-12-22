pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "hyperchad-android"

// The plugin host: the channel between an app's Rust and its Kotlin plugins.
include(":platform")
// The Android Views toolkit for HyperChad apps.
include(":views")
// The Jetpack Compose toolkit for HyperChad apps.
include(":compose")
// The activity for HyperChad apps drawn by the egui renderer.
include(":egui")
// A HyperChad app shown with the Views or Compose toolkit (Rust crate: hyperchad_mobile_example).
include(":example")
// The same app drawn by the egui renderer (`hyperchad_mobile_example --features egui`).
include(":example-egui")
