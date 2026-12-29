# Releasing

For those who make a release of kanade. [`scripts/versions.py`](../scripts/versions.py) runs in the CI and checks what can be checked: the version is the same everywhere, and the notes belong to it and say what is compatible.

## Is it incompatible?

It is if somebody has to change anything besides the version, or if an old and a new part no longer work together:

- what goes over the network, between client and server or between visitor and gateway,
- a setting, a `kanade://` link, an option of the programs, or a default,
- the C API, or a class, function, error or package name of the packages around it,
- the oldest system, compiler or libcronet that works.

*Experimental* means that this may happen in any release. It does not mean that it may happen without a word.

## Then

1. **Write the notes.** `.github/release-notes.md` gets the heading `### Breaking changes` as its first section, before what is new. For each change: who has to do something, what it was, what it is now, and in which order to upgrade client and server. Without such a change, `### Compatibility` says what works together.
2. **Update the manifests**, all of them in the commit of the release:

   | | |
   |---|---|
   | `Cargo.toml` | the version of the workspace, and the exact versions of the three crates in it. Programs, libraries, NuGet and Maven package take theirs from here. |
   | `Package.swift` | the address and checksum of `CKanade.xcframework.zip`, and of `Cronet.xcframework.zip` if libcronet is another one. The workflow `ffi` makes the first and prints its checksum. A release with another one stops before it is published. |
   | `crates/kanade-client/README.md`, `docs/integration/*.md`, `README*.md` | the version in the commands |
   | `skills/kanade/SKILL.md` and its references | the version in the commands, `compatibility`, and which versions work together |
   | [the Homebrew formulas](https://github.com/ShirabeNetwork/homebrew-tap) | after the release: a stable version into `kanade` and `kanade-beta`, a beta only into `kanade-beta` |

3. **If the wire format or the configuration changes**, also `crates/kanade-proto/src/version.rs`, `min_version` in `examples/`, in the manual and in the skill, `skills/kanade/scripts/verify-deployment.py`, and the warning at the top of both READMEs. An old part has to refuse with a message that says what to do, and not fail in some other way.
4. **If the C API changes**, raise `KANADE_API_VERSION` and change all packages around it and their guides in the same commit.

## Publish

Pushing the tag `v<version>` makes the release, and puts the package for Android into GitHub Packages and the one for C# on nuget.org. If one of the last two fails, run only that job again. Nothing published can be replaced, only followed by a newer version. nuget.org has no key for this: it trusts `release.yml` of this repository, so a new name for that file needs a new policy there.

Go and Rust by hand, from the same commit:

```sh
git tag ffi/go/v<version> 'v<version>^{}' && git push origin ffi/go/v<version>
cargo publish --locked -p shirabe-kanade-proto -p shirabe-kanade-link -p shirabe-kanade
```

Homebrew has two lines, `kanade` for stable versions and `kanade-beta` for the newest of all, so every release goes there too. In [its repository](https://github.com/ShirabeNetwork/homebrew-tap#update-a-formula), `update.py` writes the release into a formula, and the workflow installs and tests both.

At last, install each package as its guide says.
