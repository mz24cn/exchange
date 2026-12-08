//! TLS 加密后端选择。
//!
//! 为什么要有这个模块：rustls 0.23 把加密实现做成了 feature（`ring` / `aws-lc-rs`），
//! 编译期必须**恰好有一个**，否则 `ClientConfig::builder()` 直接 panic：
//!
//! ```text
//! Could not automatically determine the process-level CryptoProvider from Rustls crate features.
//! ```
//!
//! 0.1.0 的发布包就是这个状态：`tokio-tungstenite` 的 `rustls-tls-webpki-roots`
//! 只打开了 rustls 的 `std`，没带任何 provider。结果凡是 `wss://` 的中心都连不上，
//! 桩进程在建立 TLS 配置时就崩，systemd 反复拉起、日志里只留下这几行 ——
//! 而连 `ws://`（本地测试中心）完全正常，所以本地测试根本发现不了。
//!
//! 这里做两件事：编译期在 Cargo.toml 里显式选 `ring`（不选 `aws-lc-rs`，它要 cmake+nasm，
//! 交叉编译到 aarch64 / windows 时是额外的麻烦），运行期再显式装一次默认 provider，
//! 让「谁在用哪个后端」不依赖依赖图里的 feature 合并结果。

/// 装上进程级默认加密后端。已经装过（比如被测程序自己装过）就不覆盖。
///
/// 返回 false 只有一种含义：另一个 provider 已经占了这个位置 —— 那也没问题，
/// rustls 会用那个，不该把桩进程弄死。
pub fn install_crypto_provider() -> bool {
    rustls::crypto::ring::default_provider()
        .install_default()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::install_crypto_provider;

    /// 这就是连 wss 时 tokio-tungstenite 做的事：没有 provider 在这里就 panic。
    /// 0.1.0 的包正是死在这一步（只在 wss 上暴露，本地 ws 测不出来）。
    #[test]
    fn rustls_client_config_builds() {
        install_crypto_provider();
        let _cfg = rustls::ClientConfig::builder();
    }

    /// 显式装一次之后，进程级 provider 必须在。
    #[test]
    fn process_provider_is_set() {
        install_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    /// 幂等：装过之后不该失败，也不该换掉已经生效的后端。
    ///
    /// 「这一次是不是我装上的」不是不变量，别拿去断言：同进程里另外两个测试也各装一次，
    /// 默认并行时可能是它们先抢到（进程级 provider 只能装一次），本线程两次都拿到 false
    /// —— 之前 `assert!(first || second)` 就是这么随机红的，跟 TLS 对不对没关系。
    /// 要钉住的是：装过之后默认 provider 一定在位，且后续再装必须返回 false（不覆盖）。
    #[test]
    fn install_is_idempotent() {
        let _first = install_crypto_provider();
        let second = install_crypto_provider();
        assert!(
            rustls::crypto::CryptoProvider::get_default().is_some(),
            "装过一次之后默认 provider 必须在位"
        );
        assert!(!second, "默认 provider 已在位时第二次不该再换掉它");
    }
}
