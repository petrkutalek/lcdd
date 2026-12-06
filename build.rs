//! Embeds the short git commit hash of the build in `LCDD_GIT_HASH`
//! (empty when the source is not a git checkout or git is not installed).

use std::path::Path;
use std::process::Command;

/// Output of `git <args>` run in the crate directory, trimmed; `None` on any failure.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn main() {
    // rebuild when HEAD moves: a checkout changes HEAD, a commit changes the branch ref,
    // `git gc` moves refs into packed-refs
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LCDD_GIT_HASH");
    let mut watched = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(r);
    }
    for name in watched {
        if let Some(p) = git(&["rev-parse", "--path-format=absolute", "--git-path", &name])
            && Path::new(&p).exists()
        {
            println!("cargo:rerun-if-changed={p}");
        }
    }

    // LCDD_GIT_HASH set in the environment wins: builds from a source archive without .git
    let hash = std::env::var("LCDD_GIT_HASH")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_default();
    println!("cargo:rustc-env=LCDD_GIT_HASH={hash}");
}
