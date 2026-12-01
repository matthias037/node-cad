//! Notes the commit and the day of the build, for the `version` tool: an assistant that retests a
//! bug has to know which build it talks to.

use std::process::Command;

fn sortie(programme: &str, arguments: &[&str]) -> String {
    Command::new(programme).args(arguments).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

fn main() {
    println!("cargo:rustc-env=NODECAD_COMMIT={}", sortie("git", &["rev-parse", "--short=9", "HEAD"]));
    println!("cargo:rustc-env=NODECAD_BUILT={}", sortie("date", &["-u", "+%Y-%m-%d %H:%M UTC"]));
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads");
    println!("cargo:rerun-if-changed=build.rs");
}
