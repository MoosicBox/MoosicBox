import groovy.json.JsonSlurper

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
        // The Kotlin half of rustls-platform-verifier, which checks HTTPS
        // certificates against Android's trust store.
        maven {
            url = uri("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/")
            content { includeGroup("org.rustls") }
        }
    }
}

rootProject.name = "moosicbox-android"

include(":app")

// HyperChad's Android Views toolkit, from this checkout. The verifier's Kotlin
// half must match the `rustls-platform-verifier` crate Cargo resolved.
val metadata = providers.exec {
    workingDir = settingsDir
    commandLine("cargo", "metadata", "--format-version", "1", "--locked")
}.standardOutput.asText.get()
@Suppress("UNCHECKED_CAST")
val packages = (JsonSlurper().parseText(metadata) as Map<String, Any>)["packages"] as List<Map<String, Any>>
val rustlsVerifier = packages.first { it["name"] == "rustls-platform-verifier-android" }["version"] as String
gradle.beforeProject { extensions.extraProperties["hyperchad.rustlsPlatformVerifier"] = rustlsVerifier }
include(":views")
project(":views").projectDir = file("../../../hyperchad/renderer/android/toolkit/views")
