use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo::rerun-if-changed=linker.ld");
    println!("cargo::rustc-link-arg-bins=-T{dir}/linker.ld");
    println!("cargo::rerun-if-changed=abi");
    println!("cargo::rerun-if-changed=user");
    println!(
        "cargo::rustc-env=USER_ELF={}",
        build_user_program().display()
    );
}

fn build_user_program() -> PathBuf {
    let target = env::var("TARGET").unwrap();
    let profile = env::var("PROFILE").unwrap();
    // Its own target and build directories: the outer cargo holds the lock of the main ones.
    let target_dir = PathBuf::from(env::var("OUT_DIR").unwrap()).join("user");
    let mut cargo = Command::new(env::var("CARGO").unwrap());
    cargo
        .args(["build", "--package", "user", "--target", &target])
        .arg("--target-dir")
        .arg(&target_dir)
        .env("CARGO_BUILD_BUILD_DIR", &target_dir)
        // Set by `cargo clippy`: the nested build must produce the program, not lint it.
        .env_remove("RUSTC_WORKSPACE_WRAPPER");
    if profile == "release" {
        cargo.arg("--release");
    }
    let status = cargo.status().unwrap();
    assert!(status.success(), "building the user program failed");
    target_dir.join(target).join(profile).join("user")
}
