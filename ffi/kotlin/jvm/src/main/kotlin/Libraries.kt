package io.github.shirabenetwork.kanade

import java.io.File
import java.nio.file.Files

/**
 * The jar contains the libraries, which only load from files. They go into a new directory that only
 * this user can write to, unless the property `kanade.libraries` names one that has them already.
 */
internal fun loadLibraries() {
    val system = System.getProperty("os.name").lowercase().let {
        when {
            it.startsWith("linux") -> "linux"
            it.startsWith("mac") -> "macos"
            it.startsWith("windows") -> "windows"
            else -> it
        }
    }
    val processor = when (val name = System.getProperty("os.arch")) {
        "amd64", "x86_64" -> "x64"
        "aarch64" -> "arm64"
        else -> name
    }
    val suffix = when (system) {
        "windows" -> "dll"
        "macos" -> "dylib"
        else -> "so"
    }
    val own = if (system == "windows") "" else "lib"
    val names = listOf("libcronet.$suffix", "${own}kanade.$suffix", "${own}kanade_jni.$suffix")
    val directory = System.getProperty("kanade.libraries")?.let { File(it).absoluteFile }
        ?: unpack("natives/$system-$processor", names)
    // The first one gets loaded when a client starts, from next to the second.
    for (name in names.drop(1)) {
        System.load(File(directory, name).path)
    }
}

private fun unpack(from: String, names: List<String>): File {
    val directory = Files.createTempDirectory("kanade").toFile()
    directory.deleteOnExit()
    for (name in names) {
        val library = Native::class.java.getResourceAsStream("$from/$name")
            ?: throw UnsatisfiedLinkError("kanade is not for this system: it has no $from/$name")
        val file = File(directory, name)
        file.deleteOnExit()
        library.use { input -> file.outputStream().use { input.copyTo(it) } }
    }
    return directory
}
