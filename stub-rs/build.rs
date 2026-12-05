//! 编译期埋点：把「这个包是从哪儿来的」写进二进制。
//!
//! 现场排障最常见的回答是「我装的是最新版」—— 但没人能说清是哪一次构建。
//! 目标三元组 + 构建时间 + commit 直接打印在 --version 和启动日志里，
//! 才有可核对的发布物身份（多平台发布后这点尤其重要）。

use std::process::Command;

fn main() {
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown-target".to_string());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());

    let time = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown-time".to_string());

    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "nogit".to_string());

    println!("cargo:rustc-env=STUB_BUILD_TARGET={target}");
    println!("cargo:rustc-env=STUB_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=STUB_BUILD_TIME={time}");
    println!("cargo:rustc-env=STUB_BUILD_COMMIT={commit}");
    println!("cargo:rerun-if-changed=build.rs");
}
