use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const DISK_IMAGE: &str = "target/disk.img";
const DISK_SECTOR_SIZE: usize = 512;
const DISK_SECTOR_COUNT: usize = 4;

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
    write_disk_image();
}

fn write_disk_image() {
    // Also runs the script again when the image is missing.
    println!("cargo::rerun-if-changed={DISK_IMAGE}");
    let mut image = Vec::new();
    for sector in 0..DISK_SECTOR_COUNT {
        let mut bytes = format!("mret disk sector {sector}\n").into_bytes();
        bytes.resize(DISK_SECTOR_SIZE, 0);
        image.extend(bytes);
    }
    // Writing an image that is already right would make it newer than this run, and cargo would
    // run the script again on every build.
    if fs::read(DISK_IMAGE).is_ok_and(|current| current == image) {
        return;
    }
    fs::create_dir_all(Path::new(DISK_IMAGE).parent().unwrap()).unwrap();
    fs::write(DISK_IMAGE, image).unwrap();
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
