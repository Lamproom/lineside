//! Names the commit this is built from, for `lineside --version`.
//! Outside a git checkout (a source tarball) it stays empty.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The reflog gains a line with every commit and checkout.
    for path in ["HEAD", "logs/HEAD"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path])
            && std::path::Path::new(&p).exists()
        {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    // Not some other repository this source was unpacked into.
    let ours = git(&["ls-files", "--error-unmatch", "build.rs"]).is_some();
    let commit = ours
        .then(|| git(&["rev-parse", "--short=9", "HEAD"]))
        .flatten()
        .unwrap_or_default();
    println!("cargo:rustc-env=LINESIDE_COMMIT={commit}");
}
