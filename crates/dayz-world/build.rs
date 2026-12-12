// Keep plain offline builds independent of a native SDK. Set BULLET_ROOT to
// the install prefix of a single-precision Bullet SDK to enable native BVHs.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(bullet)");
    println!("cargo:rerun-if-env-changed=BULLET_ROOT");
    println!("cargo:rerun-if-env-changed=BULLET_LIB_DIR");
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-changed=src/bullet.cpp");
    let Some(root) = env::var_os("BULLET_ROOT").map(PathBuf::from) else {
        return;
    };
    let lib = env::var_os("BULLET_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("lib"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc";
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut cxx =
        Command::new(env::var_os("CXX").unwrap_or_else(|| if msvc { "cl" } else { "c++" }.into()));
    let mut archive;
    if msvc {
        cxx.args(["/nologo", "/c", "/EHsc", "/MD", "/O2", "/I"])
            .arg(root.join("include/bullet"))
            .arg("src/bullet.cpp")
            .arg(format!("/Fo{}", out.join("bullet.obj").display()));
        archive = Command::new("lib");
        archive
            .current_dir(&out)
            .args(["/nologo", "/OUT:dayz_collision.lib", "bullet.obj"]);
    } else {
        cxx.args(["-std=c++14", "-O2", "-fPIC", "-c", "-I"])
            .arg(root.join("include/bullet"))
            .args(["src/bullet.cpp", "-o"])
            .arg(out.join("bullet.o"));
        archive = Command::new("ar");
        archive
            .current_dir(&out)
            .args(["crs", "libdayz_collision.a", "bullet.o"]);
    }
    assert!(
        cxx.status().expect("C++ compiler").success(),
        "Bullet bridge compilation failed"
    );
    assert!(archive.status().expect("native archiver").success());
    println!("cargo:rustc-cfg=bullet");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=dayz_collision");
    println!("cargo:rustc-link-lib=BulletCollision");
    println!("cargo:rustc-link-lib=LinearMath");
    if !msvc {
        let runtime = if env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos" {
            "c++"
        } else {
            "stdc++"
        };
        println!("cargo:rustc-link-lib={runtime}");
    }
}
