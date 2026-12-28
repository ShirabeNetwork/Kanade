// scripts/kotlin.sh builds this. Properties:
//   version    the version of kanade
//   natives    the libraries: android/<abi>/ and jvm/<system>-<processor>/
//   into       the directory that becomes a Maven repository
plugins {
    id("com.android.library") version "8.13.0" apply false
    kotlin("android") version "2.2.20" apply false
    kotlin("jvm") version "2.2.20" apply false
}

subprojects {
    group = "io.github.shirabenetwork"
    version = rootProject.version

    plugins.withId("maven-publish") {
        configure<PublishingExtension> {
            repositories.maven { url = uri(providers.gradleProperty("into").getOrElse("build/maven")) }
            publications.withType<MavenPublication>().configureEach {
                artifactId = "kanade-${project.name}"
                pom {
                    name = "kanade for ${project.name}"
                    description = "A kanade client inside of your program. Experimental."
                    url = "https://github.com/ShirabeNetwork/Kanade"
                    licenses {
                        license {
                            name = "AGPL-3.0 with an additional condition"
                            url = "https://github.com/ShirabeNetwork/Kanade/blob/main/LICENSE"
                        }
                    }
                    scm { url = "https://github.com/ShirabeNetwork/Kanade" }
                }
            }
        }
    }
}
