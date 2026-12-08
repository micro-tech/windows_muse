//! App version display (task 6).
//!
//! The version comes from the Cargo package version — the single source
//! of truth that `tauri.conf.json` mirrors — so a version bump is one
//! edit and the UI can never drift from the package. The build commit
//! (stamped by `build.rs` from git when available) rides along because
//! the version alone cannot tell two builds apart, which is exactly the
//! confusion this display exists to end.

/// Version string for the UI header, e.g. `v0.1.0 (c3c73a0)`.
pub fn display_version() -> String {
    format_version(env!("CARGO_PKG_VERSION"), option_env!("BUILD_COMMIT"))
}

/// Format a version for display. A missing or malformed version falls
/// back to a placeholder — the header must never blank or crash over a
/// version string.
fn format_version(version: &str, commit: Option<&str>) -> String {
    let version = version.trim();
    if !is_plausible_version(version) {
        return "version unknown".to_string();
    }
    match commit.map(str::trim).filter(|c| is_plausible_commit(c)) {
        Some(commit) => format!("v{version} ({commit})"),
        None => format!("v{version}"),
    }
}

/// Loose SemVer shape: dot-separated numeric core, optional `-`/`+`
/// suffix. Deliberately permissive — this guards the display, it does
/// not validate releases.
fn is_plausible_version(version: &str) -> bool {
    if version.is_empty() || version.len() > 64 {
        return false;
    }
    let core = version.split(['-', '+']).next().unwrap_or("");
    !core.is_empty()
        && core
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// Short git hash shape.
fn is_plausible_commit(commit: &str) -> bool {
    (4..=40).contains(&commit.len()) && commit.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_version_matches_package_version() {
        // GIVEN the compiled package version
        // WHEN the UI version string is built
        let shown = display_version();
        // THEN it carries the package version exactly
        assert!(
            shown.starts_with(&format!("v{}", env!("CARGO_PKG_VERSION"))),
            "displayed version {shown:?} must start with the package version"
        );
    }

    #[test]
    fn format_version_with_commit_appends_build_stamp() {
        assert_eq!(format_version("0.1.0", Some("c3c73a0")), "v0.1.0 (c3c73a0)");
        assert_eq!(format_version("0.1.0", None), "v0.1.0");
        assert_eq!(format_version("0.1.0", Some("")), "v0.1.0");
        assert_eq!(format_version("0.1.0", Some("not a hash!")), "v0.1.0");
    }

    #[test]
    fn format_version_missing_or_malformed_falls_back_to_placeholder() {
        assert_eq!(format_version("", None), "version unknown");
        assert_eq!(format_version("   ", Some("c3c73a0")), "version unknown");
        assert_eq!(format_version("banana", None), "version unknown");
        assert_eq!(format_version("1..2", None), "version unknown");
        assert_eq!(format_version("<script>", None), "version unknown");
    }
}
