//! 发布身份：版本 + 构建目标 + 构建时间 + commit。
//!
//! 多平台发布之后，「你装的是哪个包」必须能被二进制自己回答，
//! 否则现场排障只能靠猜（同版本号、不同目标、不同天构建，行为可能不同）。

/// 目标三元组，例如 x86_64-unknown-linux-gnu。
pub const BUILD_TARGET: &str = env!("STUB_BUILD_TARGET");
/// release / debug。
pub const BUILD_PROFILE: &str = env!("STUB_BUILD_PROFILE");
/// UTC 构建时间（RFC3339 秒级）。
pub const BUILD_TIME: &str = env!("STUB_BUILD_TIME");
/// 构建时的 git 短 hash（无 git 时为 nogit）。
pub const BUILD_COMMIT: &str = env!("STUB_BUILD_COMMIT");

/// 给人看的版本串：`0.1.0 (x86_64-unknown-linux-gnu release 2026-12-05T10:00:00Z abc1234)`。
pub fn version_string() -> String {
    format!(
        "{} ({} {} {} {})",
        env!("CARGO_PKG_VERSION"),
        BUILD_TARGET,
        BUILD_PROFILE,
        BUILD_TIME,
        BUILD_COMMIT
    )
}

/// 上报给中心的紧凑身份：`0.1.0+x86_64-unknown-linux-musl@2026-12-05`。
/// 中心节点列表要能看出「这台跑的是哪个平台的哪个构建」——
/// 多平台发布后，只报版本号不够排障。
pub fn release_tag() -> String {
    let day = BUILD_TIME.split('T').next().unwrap_or(BUILD_TIME);
    format!("{}+{}@{}", env!("CARGO_PKG_VERSION"), BUILD_TARGET, day)
}

/// 单行摘要，启动日志用（不打完整版本串，避免刷屏）。
pub fn banner() -> String {
    format!(
        "stubd {} target={} build={} commit={}",
        env!("CARGO_PKG_VERSION"),
        BUILD_TARGET,
        BUILD_TIME,
        BUILD_COMMIT
    )
}
