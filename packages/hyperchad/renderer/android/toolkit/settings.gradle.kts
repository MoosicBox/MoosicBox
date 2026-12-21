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
// A HyperChad app shown with the Views toolkit (Rust crate: hyperchad_android_example).
include(":example")
