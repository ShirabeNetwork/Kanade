import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    kotlin("android")
    `maven-publish`
}

android {
    namespace = "io.github.shirabenetwork.kanade"
    compileSdk = 35
    defaultConfig {
        // The oldest that libcronet runs on.
        minSdk = 24
        consumerProguardFiles("consumer-rules.pro")
    }
    sourceSets["main"].apply {
        kotlin.srcDir("../src/kotlin")
        val natives = providers.gradleProperty("natives").getOrElse("natives")
        jniLibs.srcDir("$natives/android")
        // The licences are the same for all processors.
        assets.srcDir("$natives/licences/android")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    // They come stripped.
    packaging.jniLibs.keepDebugSymbols += "**/*.so"
    publishing.singleVariant("release") { withSourcesJar() }
}

kotlin {
    explicitApi()
    compilerOptions {
        jvmTarget = JvmTarget.JVM_11
        allWarningsAsErrors = true
    }
}

// The component is there only now.
afterEvaluate {
    publishing.publications.register<MavenPublication>("release") {
        from(components["release"])
    }
}
