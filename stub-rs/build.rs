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

    // 出厂默认中心。公开版打的是 x.ei.ac.cn；私有部署想把自己中心烘进二进制，
    // 出包时 `STUB_CENTER_URL=wss://你的中心/satnet/tunnel ./packaging/build.sh` 即可。
    // 不传就得显式 --center，所以这里给个明确值而不是空串。
    let center = std::env::var("STUB_CENTER_URL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "wss://x.ei.ac.cn/satnet/tunnel".to_string());

    println!("cargo:rustc-env=STUB_BUILD_TARGET={target}");
    println!("cargo:rustc-env=STUB_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=STUB_BUILD_TIME={time}");
    println!("cargo:rustc-env=STUB_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=STUB_DEFAULT_CENTER_URL={center}");
    // 只盯 build.rs 的话，改了 src/ 却不改 build.rs 时这份三元组会留着上一次的 commit 和时间戳
    // ——`--version` 说出的是一个还包含旧代码的 commit，排查时正好把人带偏。
    // （packaging/build.sh 里那句 `touch build.rs` 就是这个坑的旧绕法，留着无害。）
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=STUB_CENTER_URL");
}
