use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use mretfs::{Entry, Name, SECTOR_SIZE, Superblock};

const DISK_SECTOR_COUNT: usize = 256;
const HELLO: &[u8] = b"hello from the disk\n";
// The segments of `user` start on its file's second page.
const TRUNCATED_SIZE: usize = 4096;

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo::rerun-if-changed=linker.ld");
    println!("cargo::rustc-link-arg-bins=-T{dir}/linker.ld");
    println!("cargo::rerun-if-changed=abi");
    println!("cargo::rerun-if-changed=user");
    let programs = build_user_programs();
    let user = fs::read(programs.join("user")).unwrap();
    let second = fs::read(programs.join("second")).unwrap();
    let shell = fs::read(programs.join("shell")).unwrap();
    let faults = fs::read(programs.join("faults")).unwrap();
    let fork = fs::read(programs.join("fork")).unwrap();
    let harts = fs::read(programs.join("harts")).unwrap();
    let round_trip = fs::read(programs.join("round_trip")).unwrap();
    let truncated = user
        .get(..TRUNCATED_SIZE)
        .expect("the segments of user start on its file's second page");
    let mut files = vec![
        ("hello.txt", HELLO),
        ("user", &user),
        ("second", &second),
        ("shell", &shell),
        ("truncated", truncated),
        ("faults", &faults),
        ("fork", &fork),
        ("harts", &harts),
    ];
    // Last, and on the benchmark kernel's disk only: it reads a counter that is closed to U-mode
    // in every other kernel.
    if env::var_os("CARGO_FEATURE_BENCHMARK").is_some() {
        files.push(("round_trip", &round_trip));
    }
    write_disk_image(&files);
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

/// Returns the directory that holds the ELF file of each binary of the `user` crate.
fn build_user_programs() -> PathBuf {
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
        // Set by `cargo clippy`: the nested build must produce the programs, not lint them.
        .env_remove("RUSTC_WORKSPACE_WRAPPER");
    if profile == "release" {
        cargo.arg("--release");
    }
    let status = cargo.status().unwrap();
    assert!(status.success(), "building the user programs failed");
    target_dir.join(target).join(profile)
}
