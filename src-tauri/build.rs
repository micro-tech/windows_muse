fn main() {
    stamp_build_commit();
    tauri_build::build()
}

/// Stamp the short git commit into the binary as BUILD_COMMIT so the UI
/// version display can tell two builds of the same version apart
/// (task 6). Best effort: no git, no stamp, version shows alone.
fn stamp_build_commit() {
    // Re-run when HEAD moves so the stamp cannot go stale across commits.
    if let Some(head_log) = git_output(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={head_log}");
    }
    if let Some(commit) = git_output(&["rev-parse", "--short", "HEAD"]) {
        if !commit.is_empty() && commit.chars().all(|c| c.is_ascii_hexdigit()) {
            println!("cargo:rustc-env=BUILD_COMMIT={commit}");
        }
    }
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_string())
}
