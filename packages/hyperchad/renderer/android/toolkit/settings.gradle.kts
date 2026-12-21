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

// The Android Views toolkit for HyperChad apps.
include(":views")
// The Jetpack Compose toolkit for HyperChad apps.
include(":compose")
// A HyperChad app shown with the Views toolkit (Rust crate: hyperchad_mobile_example).
include(":example")
