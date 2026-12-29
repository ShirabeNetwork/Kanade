# kanade inside of your program

libkanade is the kanade client as a library: your program gives it a server and
a login, and gets a SOCKS5 proxy, or ports that lead to one target each, until
it stops them. It has a C API; Go, C#, Objective-C, Swift, and on Android Kotlin
and Java have packages around that, and Rust uses the crate directly.

**All of this is experimental** and may still change in incompatible ways.

It is the same client as `kanade-client`, so
[the manual](../docs/manual.md) applies: what the server has to be, what the
settings mean, and what kanade does not protect from. It has no routing, no DNS
and no VPN interface.

**[Third-party integration](../docs/integration/README.md) has a guide for each of
them**, from the installation to the handling of errors. This page is about the
sources.

| For | Sources | Guide |
| --- | --- | --- |
| C, C++ and everything else | [`c`](c), the crate `kanade-ffi` | [C](../docs/integration/c.md) |
| Go | [`go`](go), a module around the C API | [Go](../docs/integration/go.md) |
| C# (.NET 8 or later) | [`csharp`](csharp) | [C#](../docs/integration/csharp.md) |
| Kotlin and Java on Android | [`kotlin`](kotlin) | [Android](../docs/integration/android.md) |
| Swift and Objective-C on iOS and macOS | [`objc`](objc), and `Package.swift` of this repository | [Swift](../docs/integration/swift.md), [Objective-C](../docs/integration/objective-c.md) |
| Rust | [`kanade-client`](../crates/kanade-client), the crate itself | [Rust](../docs/integration/rust.md) |

Systems: Linux with glibc 2.34 or later (x64, arm64), macOS 13 or later, Windows
10 or later (x64), Android 7.0 or later (arm64, arm, x64), iOS 15 or later.

Each directory has a small program that uses its package. They all take the
server from the same variables, which [the one in C](c/examples/example.c)
explains. [`objc/app`](objc/app) is an app for iOS with a packet tunnel
extension, in which a client goes on while the phone is locked.

## Licence

AGPL-3.0 with [an additional condition](../LICENSE), like the rest of kanade.
It applies to a program that contains the library. The packages come with the
licences of what is inside of them, which your program has to pass on: in
`licenses/` in the archive and the NuGet package, and in the assets below
`kanade/` on Android.

## Building it

`scripts/library.sh <system>-<processor>` builds the library, and
`scripts/kotlin.sh`, `scripts/nuget.py` and `scripts/xcframework.py` make the
packages. [The workflow](../.github/workflows/ffi.yml) shows how, and tests all
of them with `scripts/ffi.py`.
