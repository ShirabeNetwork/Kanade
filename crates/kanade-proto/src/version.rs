//! Configuration compatibility and the mandatory CONNECT handshake.

/// Lowest stable configuration revision this protocol understands.
pub const MINIMUM: &str = "0.3.0";
/// A protocol revision is independent of the installed binary's patch level.
pub const HEADER: &str = "kanade-version";
pub const WIRE: &str = "0.3.0";

/// The version of this binary. A pre-release already does what its release
/// will, so it counts as that.
const INSTALLED: &str = {
    let version = env!("CARGO_PKG_VERSION");
    let mut end = 0;
    while end < version.len() && version.as_bytes()[end] != b'-' {
        end += 1;
    }
    version.split_at(end).0
};

/// Stable SemVer triples only. Do not compare version strings lexicographically.
pub fn check(minimum: &str) -> Result<(), &'static str> {
    let Some(required) = triple(minimum) else {
        return Err("min_version must be a stable MAJOR.MINOR.PATCH string");
    };
    let floor = triple(MINIMUM).expect("valid compatibility floor");
    let installed = triple(INSTALLED).expect("valid package version");
    if required < floor {
        return Err(
            "obsolete min_version: migrate the configuration and regenerate links for 0.3.0",
        );
    }
    if required > installed {
        return Err("min_version requires a newer Kanade binary");
    }
    Ok(())
}

fn triple(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let mut result = [0; 3];
    for number in &mut result {
        let s = parts.next()?;
        if (s.starts_with('0') && s.len() > 1) || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = s.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

/// Repeated declarations are ambiguous even when the first one matches.
pub fn agrees<'a>(mut values: impl Iterator<Item = &'a [u8]>) -> bool {
    values.next() == Some(WIRE.as_bytes()) && values.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_versions_only() {
        for bad in [
            "0.2.99",
            "999.0.0",
            "0.03.0",
            "0.3",
            "0.3.",
            "0.3.0.0",
            "0.3.0-rc.1",
            "0.3.0+build",
            "+0.3.0",
            " 0.3.0",
            "",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
        assert!(check(MINIMUM).is_ok());
        assert!(check(INSTALLED).is_ok());
        assert!(check("0.3.1").is_ok());
        assert!(check("0.4.0").is_ok());
        let [major, minor, patch] = triple(INSTALLED).unwrap();
        assert!(check(&format!("{major}.{minor}.{}", patch + 1)).is_err());
        assert!(check("0.4.0-beta").is_err());
        assert!(triple("0.3.10") > triple("0.3.9"));
        assert!(triple("0.10.0") > triple("0.3.0"));
    }

    #[test]
    fn one_exact_version() {
        assert!(agrees([WIRE.as_bytes()].into_iter()));
        assert!(!agrees(std::iter::empty()));
        assert!(!agrees([b"1".as_slice()].into_iter()));
        assert!(!agrees([WIRE.as_bytes(); 2].into_iter()));
    }
}
