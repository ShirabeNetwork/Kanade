import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    kotlin("jvm")
    application
}

dependencies {
    implementation("io.github.shirabenetwork:kanade-jvm:${providers.gradleProperty("kanadeVersion").get()}")
}

java {
    sourceCompatibility = JavaVersion.VERSION_11
    targetCompatibility = JavaVersion.VERSION_11
}

kotlin.compilerOptions.jvmTarget = JvmTarget.JVM_11

application {
    applicationName = "example"
    mainClass = "MainKt"
}
