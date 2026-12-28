// Programs that use the packages. `kanadeMaven` is the directory of the
// Maven repository, and `kanadeVersion` what to take from it.
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        maven {
            url = uri(providers.gradleProperty("kanadeMaven").getOrElse("maven"))
            content { includeGroup("io.github.shirabenetwork") }
        }
        google()
        mavenCentral()
    }
}

rootProject.name = "kanade-example"
include(":jvm")
// Only this one needs the Android SDK.
if (providers.environmentVariable("ANDROID_HOME").isPresent) {
    include(":android")
}
