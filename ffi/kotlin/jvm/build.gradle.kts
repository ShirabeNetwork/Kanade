import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    kotlin("jvm")
    `java-library`
    `maven-publish`
}

sourceSets.main {
    kotlin.srcDir("../src/kotlin")
}

java {
    sourceCompatibility = JavaVersion.VERSION_11
    targetCompatibility = JavaVersion.VERSION_11
    withSourcesJar()
}

kotlin {
    explicitApi()
    compilerOptions {
        jvmTarget = JvmTarget.JVM_11
        allWarningsAsErrors = true
    }
}

tasks.jar {
    from(providers.gradleProperty("natives").map { "$it/jvm" }) {
        into("io/github/shirabenetwork/kanade/natives")
    }
    from(providers.gradleProperty("natives").map { "$it/licences" }) {
        into("META-INF/kanade")
        exclude("android/**")
    }
}

publishing.publications.register<MavenPublication>("release") {
    from(components["java"])
}
