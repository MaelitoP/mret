use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use mretfs::{Entry, Name, SECTOR_SIZE, Superblock};

const DISK_SECTOR_COUNT: usize = 256;
const HELLO: &[u8] = b"hello from the disk\n";

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo::rerun-if-changed=linker.ld");
    println!("cargo::rustc-link-arg-bins=-T{dir}/linker.ld");
    println!("cargo::rerun-if-changed=abi");
    println!("cargo::rerun-if-changed=user");
    let user_program = build_user_program();
    println!("cargo::rustc-env=USER_ELF={}", user_program.display());
    let user_program = fs::read(user_program).unwrap();
    write_disk_image(&[("hello.txt", HELLO), ("user", &user_program)]);
}

fn write_disk_image(files: &[(&str, &[u8])]) {
    let path = PathBuf::from(env::var("OUT_DIR").unwrap()).join("disk.img");
    fs::write(&path, disk_image(files)).unwrap();
    // Cargo also sets it in the environment of the runner, which is how tools/qemu.sh finds the
    // image.
    println!("cargo::rustc-env=DISK_IMAGE={}", path.display());
}

fn disk_image(files: &[(&str, &[u8])]) -> Vec<u8> {
    let superblock = Superblock {
        entry_count: files.len().try_into().unwrap(),
    };
    let data_start = superblock.data_start_sector();
    let mut table = Vec::new();
    let mut data = Vec::new();
    for (name, content) in files {
        let entry = Entry {
            name: Name::new(name.as_bytes()).expect("a file name that fits the table"),
            first_sector: data_start + (data.len() / SECTOR_SIZE) as u64,
            file_size: content.len() as u64,
        };
        table.extend(entry.encode());
        data.extend(*content);
        data.resize(data.len().next_multiple_of(SECTOR_SIZE), 0);
    }
    table.resize(table.len().next_multiple_of(SECTOR_SIZE), 0);
    let mut image = superblock.encode().to_vec();
    image.extend(table);
    image.extend(data);
    let size = DISK_SECTOR_COUNT * SECTOR_SIZE;
    assert!(
        image.len() <= size,
        "the files need more than the disk's {DISK_SECTOR_COUNT} sectors"
    );
    // A fixed size, so that the sector count the kernel prints does not depend on the profile.
    image.resize(size, 0);
    image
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
