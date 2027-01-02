//! 桩自更新（docs/2027-01-01-stub-autoupdate-spec.md）。
//!
//! 这条链路上有三方，各自只知道自己该知道的那一份：
//!
//! * **中心**：谁按了按钮（发起人）、当前发布的是哪一版、这一版的 sha256，以及一枚
//!   只用一次的核销令牌（`model.StubUpdateIntent`，库里只有它的 sha256）。
//! * **卫星**：只负责把这份载荷塞进**那台机器自己拨上来的**隧道。它不知道目标机器是
//!   什么架构，也不替中心判断「这台机器是不是你家的」。
//! * **桩（本模块）**：下载、校验、跑安装器、重启自己 —— 并在动手之前先回中心**核销**
//!   那枚令牌，用只有自己持有的 `link_secret` 证明「这条指令确实授意给了这一台」。
//!
//! 为什么核销要绕回中心，而不是卫星在控制口上判完就算：载荷要穿过卫星，而卫星是一台
//! 可以下线、可以被入侵的机器。它一旦能自己签发「升级这台机器」，它背后所有节点的可执行
//! 文件就都归它说了。核销令牌对**这一台、这一次、这一版**有效且用过即废：泄漏它的最好结果
//! 只是替这台机器装一次中心此刻已经公开的那一版；而机主的长期 api-key 根本不再进这条隧道。
//!
//! 为什么要**两步**（先 `--no-start` 装文件，再单独触发重启），而不是跑一遍安装器了事：
//! 安装器一旦走到「停掉旧的、拉起新的」那一步，正在执行它的就是我们自己 —— 进程当场没了，
//! 下载安装失败、安装器退出码、stderr 摘要这些**必须回给中心**的信息就全丢了。所以：
//!
//! ```text
//! 1) sh <installer> --update --no-start      # 只落文件，不动进程；失败信息留在我们手里
//! 2) 回隧道：这一单的结果（退出码 / stderr 摘要 / 要不要重启）
//! 3) 另起一个脱离我们的进程：sh <installer> --update [--run|--system]
//!    没有 systemd 的机器上这就是「后台进程」那条路（setsid nohup，同一个可执行路径），
//!    有 systemd 的机器上是 restart —— 两种形态都不需要人登录进去补一刀
//! 4) 我们退出；新进程起来后补一笔 done 回执（版本号 + request_id）
//! ```
//!
//! 第 3 步刻意仍然交给安装器做，而不是自己 `exec` 一个进程：只有安装器知道这台机器的
//! **同一个路径**落在哪（用户级 / 系统级 / 单元文件里的 ExecStart）。「路径不变」是硬要求 ——
//! 机器上可能有别的拉起方式（cron、容器 CMD、人自己写的 wrapper）按原路径把程序再拉起来，
//! 路径变了它们就全数失效，而这正是这次升级最不该发生的事。

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::frames::{Frame, T_RESP_BODY, T_RESP_END, T_RESP_HEAD};
use crate::httpclient;

/// 中心核销/回执端点（`satnet/stub_update.go`）。挂在 `/api` 之外：鉴权是桩的
/// `link_secret`，不该被 /api 的会话中间件包成别的错误形状。
pub const UPDATE_VERIFY_PATH: &str = "/satnet/update/verify";

/// 载荷上限：清单 + 令牌实际约 2 KB，64 KB 是「别拿这个口灌东西」的上限
/// （与卫星 `satnetd::UPDATE_MAX_BODY_BYTES` 同一条线）。
pub const UPDATE_MAX_BODY_BYTES: usize = 64 * 1024;

/// 下载上限。安装包（自解压外壳）实际约 10–20 MB；给 64 MB 是防「下载base 被换成
/// 一个无限流的 URL」—— sha256 是在**收完之后**才算的，收之前必须有个顶。
pub const UPDATE_MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// 安装器最长执行时间。下载完再跑安装器：解压 + 落文件 + 校验，正常几十秒。
/// 到点直接判失败，**不重试**：同一 `request_id` 在中心那边已经核销过，重试只会把
/// 「装了一半」的状态藏起来。
pub const INSTALL_TIMEOUT_SECS: u64 = 240;

/// 下载总时限。安装包约 10–20 MB：正常几秒到几十秒；给 120s 是给「卫星在另一边慢慢吐」
/// 留出空间，又不把这一单挂到卫星那条 6 分钟的调用超时上。
pub const DOWNLOAD_TIMEOUT_SECS: u64 = 120;

/// 回完话到真的去死之间留一点时间：响应帧是先塞进隧道出栈队列的，队列由另一条任务
/// 写 socket。不给这点时间，我们退出的瞬间最后一帧可能还在队列里 —— 中心就看不到结果。
const REPLY_FLUSH_GRACE: Duration = Duration::from_millis(1500);

/// 载荷里的一条产物（与中心 `satnet.StubArtifact`、卫星 `satnetd::UpdateArtifact` 同名同形）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Artifact {
    /// `linux-x86_64` 这类目标标签 = 发布清单里的平台 key。
    #[serde(default)]
    pub target: String,
    /// 只有文件名，没有路径 —— 斜杠在这里就该进不来。
    #[serde(default)]
    pub file: String,
    /// 小写 hex sha256。空 = 中心没给校验值，**一律不动手**。
    #[serde(default)]
    pub sha256: String,
}

/// `update` 帧 body 的 JSON。字段名与中心 `StubUpdatePayload` 一致（三段同一形状，
/// 卫星只重新序列化点名过的字段，不出现在那里的键不会流到桩上）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateReq {
    /// 中心的幂等键：桩按它去重（同一台、同一次只装一遍）。
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub download_base: String,
    /// 一次性核销令牌。空 = 老中心不带 —— 那就**拒绝**：没有它，桩无法区分
    /// 「中心授意的升级」和「卫星自己编的一条指令」。
    #[serde(default)]
    pub update_token: String,
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    /// 卫星那一跳自己的 request id（只用于对账日志，不参与判断）。
    #[serde(default)]
    pub sat_request_id: String,
}

/// 执行这次升级所需的全部本机上下文 —— 显式传进来，是为了让单测能在临时目录里
/// 把整条路走完（不需要真的有一台装过桩的机器）。
pub struct Ctx<'a> {
    /// 本机身份（hello_ack 里中心认下的那一个）。载荷里的 `node_id` 与它不符就不动手。
    pub node_id: &'a str,
    pub link_secret: &'a str,
    /// 中心的 https base（由 `center_url` 那条 wss 换算而来）。
    pub center_base: &'a str,
    /// 状态目录：journal / pending 标记都写这里（与配置、账本同一处）。
    pub state_dir: &'a Path,
    /// **这台正在跑的那条可执行文件路径**（`std::env::current_exe()`）。
    /// 换二进制时必须落回这一条 —— 见 `inplace_args` 那段注释。空 = 拿不准，此时
    /// 不传 `--in-place`，由安装器按形态的标准位落点（会明确在回话里说明路径可能变）。
    pub exe: &'a Path,
    /// 这份进程用的配置文件（`--config` 给的那条，或按默认规则找到的那条）。
    /// 原地升级拿它认进程、也拿它重启，避免把另一份桩当成对象。
    pub config_path: &'a Path,
    /// 是否在装完之后自己触发重启。关掉它 = 只装不重启（等人自己 restart）。
    pub restart: bool,
    /// 覆盖重启时附加给安装器的形态开关（`--run` / `--system`）；空 = 自己按当前进程判。
    pub form_override: Option<&'a str>,
}

/// 一次升级的最终结果（也是回给中心的那个 JSON）。
#[derive(Debug)]
pub struct Outcome {
    pub status: u16,
    pub body: Value,
    /// true = 装好了并且已经安排重启：调用方应当**退出进程**，别继续跑旧二进制。
    pub restart: bool,
}

impl Outcome {
    fn fail(status: u16, code: &str, msg: impl AsRef<str>, extra: Option<Value>) -> Outcome {
        let mut body =
            json!({"ok": false, "phase": "refused", "code": code, "message": msg.as_ref()});
        if let Some(extra) = extra {
            let extra = extra.as_object().cloned().unwrap_or_default();
            if let Some(obj) = body.as_object_mut() {
                for (k, v) in extra {
                    obj.insert(k, v);
                }
            }
        }
        Outcome {
            status,
            body,
            restart: false,
        }
    }
}

/// 本机构建对应的发布标签：`linux-x86_64` / `macos-arm64` / `windows-x86_64`。
///
/// 拼法必须和 CI 产物的文件名一致（`stubd-<版本>-<target>-install.(sh|ps1)`）。
/// 这里刻意用编译期的 `consts::OS/ARCH`，不读 `uname` —— 读出来的东西会被容器、
/// 交叉编译环境骗到，而这里错一位就是「往 arm64 的机器上装 x86_64 的二进制」。
pub fn our_target() -> &'static str {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "macos",
        "windows" => "windows",
        _ => "unknown",
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "arm64",
        other => other,
    };
    // 组合是 leaky-static 的 const 拼接：这两张表都是 &'static str，拼出来仍为
    // &'static。用 std::fmt 会退回堆分配，这里一次进程一次，不做优化 —— 但也不写 unsafe。
    match (os, arch) {
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "arm64") => "linux-arm64",
        ("macos", "x86_64") => "macos-x86_64",
        ("macos", "arm64") => "macos-arm64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => "unsupported-target",
    }
}

/// 解析帧 body。失败时给出「给中心看」的一句话。
pub fn parse(body: &[u8]) -> Result<UpdateReq, String> {
    if body.len() > UPDATE_MAX_BODY_BYTES {
        return Err(format!(
            "update payload is {} bytes, over the {UPDATE_MAX_BODY_BYTES} byte control limit",
            body.len()
        ));
    }
    serde_json::from_slice::<UpdateReq>(body)
        .map_err(|e| format!("update payload is not the expected JSON: {e}"))
}

/// 选出一台机器该装的那一条产物。找不到就明确失败 —— **不猜**：猜一条别的架构的产物
/// 等于往这台机器上装跑不起来的二进制，而安装器会照样把它落到那个路径上。
pub fn pick_artifact<'a>(req: &'a UpdateReq, target: &str) -> Option<&'a Artifact> {
    req.artifacts
        .iter()
        .find(|a| a.target == target && is_install_script(&a.file))
}

/// 只放行「能安全进文件路径与命令行」的字符串：字母数字与 `._-:`。
/// 载荷最终会变成 `sh <文件> --update` 的参数和下载 URL 的一段，shell 元字符
/// （空格 `;` `|` `$` 反引号 换行）与 `/` 一旦进来就是一次现成的注入或路径穿越。
fn safe_shape(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_install_script(f: &str) -> bool {
    safe_shape(f, 200) && (f.ends_with("-install.sh") || f.ends_with("-install.ps1"))
}

/// 下载基址：必须 https，且不带端口/query/用户信息。
///
/// 只允许 https 是刻意的：装的是**要以 root 跑的代码**，而 sha256 是同一条连接给的 ——
/// 明文 http 上等于「由同一条信道自我证明」。中心自己的 dist 就是 https，私有部署请在
/// 前面带 TLS 终止，而不是让桩去接受一个能换包的连接。
fn safe_download_base(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    !host.is_empty() && !host.contains('@') && !host.contains(':') && rest.len() > host.len()
}

/// 动手前的全部本地校验。返回选中的产物。
pub fn preflight(req: &UpdateReq, ctx: &Ctx) -> Result<Artifact, Outcome> {
    if !safe_shape(&req.request_id, 64) {
        return Err(Outcome::fail(
            400,
            "update_bad_request_id",
            "request_id missing or has illegal characters",
            None,
        ));
    }
    if req.node_id != ctx.node_id {
        // 载荷上写的是中心认为的「那台机器」，而我们这条隧道是这台机器自己拨上来的。
        // 两者不符 = 有人把别的节点的指令塞进了这条隧道 —— 一句话讲清，别默默执行。
        return Err(Outcome::fail(
            403,
            "update_node_mismatch",
            format!(
                "this tunnel is node {} but the payload names {}",
                ctx.node_id, req.node_id
            ),
            None,
        ));
    }
    if req
        .version
        .split(['.', '-'])
        .next()
        .unwrap_or("")
        .is_empty()
        || !req
            .version
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(Outcome::fail(
            400,
            "update_bad_version",
            format!("version {:?} is not x.y.z(-suffix)", req.version),
            None,
        ));
    }
    if !safe_download_base(&req.download_base) {
        return Err(Outcome::fail(
            400,
            "update_bad_download_base",
            format!(
                "download_base must be an https URL without port/query: {:?}",
                req.download_base
            ),
            None,
        ));
    }
    if req.update_token.is_empty() {
        return Err(Outcome::fail(
            403,
            "update_token_missing",
            "payload carries no one-time update token; a stub will not replace its own \
             executable on an unverifiable instruction",
            None,
        ));
    }
    if !is_hex(&req.update_token) {
        return Err(Outcome::fail(
            400,
            "update_bad_token",
            "update_token must be a hex string without separators",
            None,
        ));
    }
    let target = our_target();
    if target == "unsupported-target" {
        return Err(Outcome::fail(
            500,
            "update_unsupported_target",
            format!(
                "this build does not know its release target (os={:?} arch={:?})",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
            None,
        ));
    }
    let Some(a) = pick_artifact(req, target) else {
        let got: Vec<&str> = req.artifacts.iter().map(|a| a.target.as_str()).collect();
        return Err(Outcome::fail(
            404,
            "update_no_artifact_for_target",
            format!(
                "release {} has no artifact for target {target}; the payload lists [{}]",
                req.version,
                got.join(", ")
            ),
            None,
        ));
    };
    if !a.sha256.is_empty()
        && (a.sha256.len() != 64 || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Outcome::fail(
            400,
            "update_bad_sha",
            format!("artifact {:?} sha256 must be 64 hex chars", a.file),
            None,
        ));
    }
    if a.sha256.is_empty() {
        // 没有校验值的产物 = 下载到的东西是不是中心刚发布的那一份，谁也无法事后证明。
        // 清单里缺 sha 多半是发布流水线坏了，这时**不装**比「装了再说」好。
        return Err(Outcome::fail(
            400,
            "update_sha_missing",
            format!(
                "artifact {:?} carries no sha256 in the release manifest; refusing to install \
                 an unverifiable package",
                a.file
            ),
            None,
        ));
    }
    Ok(a.clone())
}

/// 幂等：这条 `request_id` 是否已经在这台机器上走完（装好或已回执完成）。
///
/// 去重记在**文件**里而不是只在内存里，是因为重启之后还会再连一次：中心那条调用最长
/// 等 6 分钟，隧道断线重连完全可能把同一条指令再投一遍。内存里的表在新进程里是空的。
pub fn already_done(state_dir: &Path, request_id: &str) -> bool {
    match std::fs::read_to_string(journal_path(state_dir)) {
        Ok(s) => s.lines().any(|l| {
            serde_json::from_str::<Value>(l)
                .ok()
                .map(|v| {
                    let rid = v.get("request_id").and_then(|x| x.as_str()).unwrap_or("");
                    let ph = v.get("phase").and_then(|x| x.as_str()).unwrap_or("");
                    rid == request_id && matches!(ph, "installed" | "done" | "restart_spawned")
                })
                .unwrap_or(false)
        }),
        Err(_) => false,
    }
}

fn journal_path(state_dir: &Path) -> PathBuf {
    state_dir.join("update-journal.jsonl")
}

fn pending_path(state_dir: &Path) -> PathBuf {
    state_dir.join("update-pending.json")
}

/// 追加一行 journal。写失败不阻断主流程（结果已经回给中心了），但要出声：
/// 这台机器的升级历史少了一行，下次排查就得靠猜。
pub fn journal(state_dir: &Path, row: &Value) {
    use std::io::Write;
    let line = format!("{}\n", serde_json::to_string(row).unwrap_or_default());
    let path = journal_path(state_dir);
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(mut f) => {
            // 0600：这一行行记的是「谁在这台机器上换过可执行文件」，同机其他用户不该读得到。
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            let _ = f.write_all(line.as_bytes());
        }
        Err(e) => eprintln!("[stubd update] 写 {} 失败：{e}", path.display()),
    }
}

/// 核销（或补回执）。返回中心的 JSON。
async fn call_center(ctx: &Ctx<'_>, payload: Value) -> Result<(u16, Value)> {
    let body = payload.to_string();
    // 鉴权用 link_secret：这条路径在中心侧按 secret 解析出节点档案，桩报的 node_id 只当
    // 「它以为自己是谁」，中心以 secret 对应的那一台为准。
    let mut resp =
        httpclient::post_json(ctx.center_base, UPDATE_VERIFY_PATH, &body, ctx.link_secret).await?;
    let status = resp.status;
    let text = resp.body.read_all_text().await.unwrap_or_default();
    let _ = status;
    let v: Value = serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
    Ok((status, v))
}

/// 向中心核销这枚一次性令牌。不通过就不动手 —— 这是整条链路上唯一一处
/// 「这条指令真是中心签发的、而且真是给这一台的」的证据。
async fn redeem(ctx: &Ctx<'_>, req: &UpdateReq) -> Result<(bool, String)> {
    let payload = json!({
        "node_id": ctx.node_id,
        "request_id": req.request_id,
        "version": req.version,
        "update_token": req.update_token,
    });
    match call_center(ctx, payload).await {
        Ok((_http, v)) => {
            let ok = v
                .get("authorized")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let msg = v
                .get("message")
                .and_then(|x| x.as_str())
                .unwrap_or("center did not answer with authorized=true")
                .to_string();
            Ok((ok, msg))
        }
        Err(e) => Err(anyhow!(
            "核销请求发不出去：POST {}{UPDATE_VERIFY_PATH} —— {e}\n  \
             没有核销就没有安装许可：宁可这一单失败，也不装一条来路不明的指令",
            ctx.center_base,
        )),
    }
}

/// 下载产物并校验 sha256。写到状态目录下的临时文件，装完删掉。
async fn download(ctx: &Ctx<'_>, a: &Artifact, base: &str) -> Result<PathBuf> {
    let url_path = format!("/{}", a.file.trim_start_matches('/'));
    let mut resp = httpclient::get(base, &url_path, "").await?;
    if resp.status != 200 {
        return Err(anyhow!(
            "下载返回 HTTP {}：{}{}",
            resp.status,
            base,
            url_path
        ));
    }
    // 整段下载给一个总时限（比安装器那一关短）：卡在半速流上不该把这一单挂到卫星超时。
    let bytes = match tokio::time::timeout(
        Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
        resp.body.read_all_bytes(UPDATE_MAX_DOWNLOAD_BYTES as usize),
    )
    .await
    {
        Err(_) => {
            return Err(anyhow!(
                "下载超过 {DOWNLOAD_TIMEOUT_SECS}s 没收完：中断，不装半截文件"
            ))
        }
        Ok(Err(e)) => return Err(anyhow!("读下载流失败：{e}")),
        Ok(Ok(b)) => b,
    };
    let mut h = Sha256::new();
    h.update(&bytes);
    let got = hex(&h.finalize());
    if got != a.sha256.to_ascii_lowercase() {
        return Err(anyhow!(
            "sha256 不符：清单说 {}，下载到的是 {got}（{} 字节）—— 文件不落盘、不执行",
            a.sha256,
            bytes.len()
        ));
    }
    std::fs::create_dir_all(ctx.state_dir).ok();
    let path = ctx.state_dir.join(format!("{}.part", a.file));
    std::fs::write(&path, &bytes).map_err(|e| anyhow!("写 {} 失败：{e}", path.display()))?;
    // 0500：只有我们（同一 uid）能读；它马上要被解释执行，别人不该能改它。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o500));
    }
    Ok(path)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 能不能把这条路径当「这台实际在跑的那份」交给安装器。
///
/// `current_exe()` 在 Linux 上对被删掉的文件会给出 `<path> (deleted)` 这种带尾巴的字符串，
/// 那种路径既不存在也不能改名 —— 交给安装器只会得到一次失败。这里宁可不带 `--in-place`
/// （安装器退回按形态标准位落点，回话里会说明路径可能变），也不端一条假路径过去。
/// 这台**实际在跑的那条可执行文件**。原地升级要把新二进制换回这一条，所以先要有它。
///
/// `current_exe()` 在 Linux 上走 `/proc/self/exe`：被删掉的文件会带 ` (deleted)` 尾巴，
/// 那种路径既不存在也不能改名 —— 交给安装器只会得到一次看不懂的失败。这里宁可返回 None
/// （安装器退回形态的标准落点，回话里会说明路径可能变），也不端一条假路径过去。
pub fn running_exe() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?;
    if p.as_os_str().to_string_lossy().ends_with(" (deleted)") {
        return None;
    }
    if p.parent().is_none() {
        return None;
    }
    Some(p)
}

fn usable_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    !s.trim().is_empty() && p.is_absolute() && p.exists()
}

/// 交给安装器的原地升级参数：`--in-place --bin-path <exe> --config-path <config>`。
///
/// 为什么非要这一组（2027-01-01 用户补的硬约束）：**可执行文件路径必须保持不变**，
/// 因为机器上可能有别的方式按原路径把程序拉起来（run.sh、nohup 包装、外部看门狗、
/// cron、容器 CMD）。安装器默认的落点是「形态的标准位」（`/usr/local/bin/stubd` 或
/// `~/.local/bin/stubd`）；一旦这台跑的不是那条，升级完那些拉起方式第二天起的还是旧文件
/// —— 中心看到版本号升了、机器上跑的仍是老程序，比不升级更难查。
#[cfg(not(windows))]
fn inplace_args(exe: &Path, config_path: &Path) -> Vec<String> {
    vec![
        String::from("--in-place"),
        String::from("--bin-path"),
        exe.to_string_lossy().into_owned(),
        String::from("--config-path"),
        config_path.to_string_lossy().into_owned(),
    ]
}

/// Windows 那侧的原地升级参数：`-InstallDir <exe 所在目录> -ConfigFile <在读的 config>`。
///
/// 脚本按**目录**定位（exe、config、state、logs 都挂在同一个 `$InstallDir` 下），所以这里给的是
/// 目录而不是 exe 本身。计划任务里的 `run-stubd.cmd` 也按这个目录写死 —— 给它同一条，任务下次
/// 拉起的就是刚换上的新版本；不给，安装器会退回 `C:\ProgramData\satnet`，装在别处的桩就成了
/// 「中心版本号升了、机器上跑的还是老程序」。
#[cfg(windows)]
fn inplace_args(exe: &Path, config_path: &Path) -> Vec<String> {
    let dir = exe
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    vec![
        String::from("-InstallDir"),
        dir,
        String::from("-ConfigFile"),
        config_path.to_string_lossy().into_owned(),
    ]
}

/// shell 单引号包裹：路径里的空格、单引号、`$` 都不会被二次解释。
/// 这两个路径来自本机配置与 `current_exe()`，不是载荷里的字符串，但它们照样会进
/// `sh -c "..."` 那一行 —— 拼字符串的地方就得自己负责引用。
fn shquote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            // POSIX 里没有 '\'' 这种写法：闭合引号、塞一个转义的单引号、再开引号。
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// 新桩启动时扫掉上一次升级留下的东西：
/// * `<exe>.old` —— 安装器改名留下的旧那份（rollback 材料，跑起来了就没用了）；
/// * `state_dir` 里下载来跑过一次的安装器（`*.part`）—— 10–20MB，没人回收就会一直积。
///
/// 为什么放在**新进程**启动时做：那一刻旧进程可能还拿着 `.old` 的 inode 在退出路上，
/// 而「升级真的成功了」也只有活下来的这个进程能说。删不掉不算错（继续跑），但要出声：
/// 状态目录里躺着一个来路不明的 20MB 文件，下次排查的人会当成升级失败的现场去查。
pub fn sweep_update_leftovers(exe: Option<&Path>, state_dir: &Path) {
    if let Some(exe) = exe {
        let old = exe.with_extension("old");
        if old.exists() {
            match std::fs::remove_file(&old) {
                Ok(()) => eprintln!("[stubd update] 扫掉升级留下的旧二进制：{}", old.display()),
                Err(e) => eprintln!("[stubd update] 想扫 {} 但没删掉：{e}", old.display()),
            }
        }
    }
    let Ok(rd) = std::fs::read_dir(state_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        // 只碰自己写的那几类临时件。journal / pending / restart 日志是要留着给人查的，
        // 账本与链路证据更不用提 —— 那是钱的历史。
        let keep = matches!(
            name.as_str(),
            "update-journal.jsonl" | "update-pending.json" | "update-restart.log"
        );
        if keep || (!name.ends_with(".part") && !name.starts_with("update-")) {
            continue;
        }
        // 正在跑的这一单自己就是 `<artifact>.part`：新桩是被它拉起来的，扫得太早会把
        // 还没跑完的安装器从脚下抽掉。只清 30 分钟前的 —— 一单升级满打满算也就几分钟
        // （下载 120s + 安装器 240s），超过这个数的一定是上次留下的。
        if name.ends_with(".part") {
            let young = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .map(|t| {
                    std::time::SystemTime::now()
                        .duration_since(t)
                        .map(|d| d.as_secs() < 1800)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if young {
                continue;
            }
        }
        match std::fs::remove_file(&path) {
            Ok(()) => eprintln!("[stubd update] 清掉升级临时件：{}", path.display()),
            Err(e) => eprintln!("[stubd update] 清不掉 {}：{e}", path.display()),
        }
    }
}

/// 跑安装器。第一步带 `--no-start`：只落文件，不碰进程。
struct InstallRun {
    code: Option<i32>,
    timed_out: bool,
    output: String,
}

/// 用哪个外壳跑这一包的安装脚本：`.ps1` 归 PowerShell，其余归 `sh`。
///
/// 为什么单列出来：包名后缀是中心 manifest 给的（Linux/macOS 是 `-install.sh`，
/// Windows 是 `-install-*.ps1`），而**脚本不是它能被哪个解释器跑的唯一线索**。以前这里
/// 写死 `sh`，Windows 上等于拿 sh 去执行一份 PowerShell 脚本 —— 失败信息会是
/// 「找不到命令」而不是「这包是给 Windows 的」，排查的人只会去查网络。
/// 纯函数、可测，`run_installer` 只负责按它给的程序名去跑。
///
/// unix 那条用 `sh` 而**不是 bash**：载荷外壳是 `#!/bin/sh`，而我们的临时文件权限是 0500 ——
/// 通过 `sh <file>` 调用它，不依赖执行位与 shebang，也不要求目标机装了 bash（Alpine 默认没有）。
fn installer_invocation(script: &Path) -> (&'static str, Vec<String>) {
    if script.extension().map(|e| e == "ps1").unwrap_or(false) {
        (
            "powershell",
            vec![
                String::from("-NoProfile"),
                String::from("-ExecutionPolicy"),
                String::from("Bypass"),
                String::from("-File"),
                script.to_string_lossy().into_owned(),
                String::from("-Update"),
            ],
        )
    } else {
        (
            "sh",
            vec![script.to_string_lossy().into_owned(), String::from("--update")],
        )
    }
}

async fn run_installer(script: &Path, extra: &[String], timeout: Duration) -> InstallRun {
    let (program, mut argv) = installer_invocation(script);
    let mut cmd = Command::new(program);
    for a in extra {
        argv.push(a.clone());
    }
    cmd.args(&argv);
    // 安装器会打印路径、pid、单元名 —— 那些正是「这次到底改了什么」的答案。
    match tokio::time::timeout(timeout, cmd.output()).await {
        Err(_) => InstallRun {
            code: None,
            timed_out: true,
            output: String::from("安装器超时被终止"),
        },
        Ok(Err(e)) => InstallRun {
            code: None,
            timed_out: false,
            output: format!("启动安装器失败：{e}"),
        },
        Ok(Ok(out)) => {
            let mut s = String::new();
            s.push_str(&String::from_utf8_lossy(&out.stdout));
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(err.trim_end());
            }
            InstallRun {
                code: out.status.code(),
                timed_out: false,
                output: s,
            }
        }
    }
}

/// 截一段尾部给人看：失败时**最后**那几行才是原因（前面的都是过程输出）。
fn tail_chars(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

/// 我们是被谁带起来的（macOS 上判断常驻形态用）。
///
/// 为什么不用 `std::os::unix::process::parent_pid()`：本机 rustc 1.100 有，CI 的 mac
/// runner 上没有（E0425：not found in `std::os::unix::process`）—— 0.1.35 第一次发不
/// 出去就是卡在这行，本地全绿、只有 mac 那条队红。`ps -o ppid= -p <自己>` 在 BSD ps 与
/// GNU ps 上都成立：一次 fork 换掉「依赖某个编译器版本」。
#[cfg(all(unix, any(target_os = "macos", test)))]
fn parent_pid_unix() -> Option<u32> {
    let out = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// 当前进程是以哪种形态跑的：决定重启时给安装器 `--system` 还是 `--run`。
///
/// 为什么要在桩这边判而不让安装器自己猜：它会按「此刻的环境」重新选形态，
/// 一台平时按用户级后台进程跑的机器，如果哪天 root 登录进来顺手 `sudo` 跑了一次，
/// 形态就换了、路径也换了 —— 而那些**按原路径拉起桩**的东西（cron、容器 CMD、
/// 人自己写的 wrapper）全都落空。这里只要「我现在是谁」，不要「这儿能不能装成常驻」。
pub fn current_form_override() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        // cgroup 里带 `.service` = 我们是某个 systemd 单元下的那条进程。
        if let Ok(s) = std::fs::read_to_string("/proc/self/cgroup") {
            if s.contains(".service") {
                return Some("--system");
            }
        }
        return Some("--run");
    }
    #[cfg(target_os = "macos")]
    {
        // 常驻形态的标志是那个 LaunchDaemon 定义在不在，而不只是「父进程是 1」：
        // `nohup stubd &` 的父壳退出后，桩会被 launchd 收养、ppid 也变成 1，
        // 只看 ppid 就会把后台形态答成常驻形态 —— 安装器随之换单元、换落点，
        // 按原路径拉起它的那条 wrapper 第二天起的还是旧文件。
        let resident = std::path::Path::new("/Library/LaunchDaemons/com.satnet.stubd.plist").exists();
        match (resident, parent_pid_unix()) {
            (true, Some(1)) => Some("--system"),
            // plist 在、却问不出父进程：不猜形态，交给安装器按它自己的规则判。
            (true, None) => None,
            _ => Some("--run"),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    None
}

/// 安排重启：**另起一个不依赖我们的进程**去跑安装器的第二段。
///
/// 不能在自己进程里做这件事 —— 安装器会停掉我们（它按 pid 文件/命令行找在跑的桩），
/// 我们一死，后面「起新的」那半截就没人执行了。所以 detach：
/// unix 上 `setsid` 拿到自己的会话（不被我们退出时的 SIGHUP 带走），没有 setsid
/// 就直接后台起；Windows 上 `cmd /C start`。
fn spawn_restart(
    script: &Path,
    state_dir: &Path,
    form: Option<&str>,
    inplace: &[String],
) -> Result<()> {
    let script = script.to_string_lossy().to_string();
    #[cfg(unix)]
    {
        let form_arg = form.unwrap_or("");
        // 只允许两个已知开关进得去；别的值一律丢掉（宁可不带形态开关，让安装器按老路走）。
        let form_arg = match form_arg {
            "--run" | "--system" => form_arg,
            _ => "",
        };
        // 原地升级的两条路径也要进这一行。它们来自本机配置与 current_exe（不是载荷里的
        // 字符串），但既然要拼进 sh -c，引用就是这里的责任：路径里的空格、单引号、`$`
        // 都可能被二次解释。见 shquote。
        let inplace_arg = if inplace.is_empty() {
            String::new()
        } else {
            inplace
                .iter()
                .map(|s| shquote(s))
                .collect::<Vec<_>>()
                .join(" ")
        };
        // 两段护栏，都是实测过的坑：
        //   * HOME：systemd 单元里的服务**通常没有 HOME**，而 install.sh 用它定位用户级
        //     兜底路径（`$HOME:?` 直接退出）。按当前 uid 补一个，装不动时它至少会说清原因。
        //   * 输出落一个文件：这条进程是我们另起的，标准输出没人接 —— 重启失败若无现场，
        //     下次只能对着「版本没变」干瞪眼。
        let log = state_dir.join("update-restart.log");
        let inner = format!(
            "export HOME=\"${{HOME:-$(getent passwd \"$(id -u)\" | cut -d: -f6)}}\"; \
             exec sh {script} --update {form_arg} {inplace_arg} >> {} 2>&1",
            log.display()
        );
        let mut cmd = if std::path::Path::new("/usr/bin/setsid").exists() || which("setsid") {
            let mut c = Command::new("setsid");
            c.arg("sh").arg("-c").arg(inner);
            c
        } else {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(format!("({inner} </dev/null >/dev/null 2>&1 &)"));
            c
        };
        cmd.env("STUBD_RESTART_BY", "self-update").spawn()?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        // `start` 会把**第一个带引号的参数当成窗口标题**吃掉：路径里有空格时
        // （`C:\Program Files\…` 这类）就变成「命令没跑、也没报错」的经典现场。
        // 所以标题位显式给一个空串，别让它抢走后面的参数。
        //
        // inplace 那两个参数（-InstallDir / -ConfigFile）也要进这一行：计划任务里的
        // run-stubd.cmd 是按目录写死的，只有告诉安装器「就是这条目录」，任务下次拉起的
        // 才是刚换上的新版本，而不是退回 C:\ProgramData\satnet 另装一套。
        let mut args: Vec<String> = vec![
            String::from("/C"),
            String::from("start"),
            String::from(""),
            String::from("/B"),
            String::from("powershell"),
            String::from("-NoProfile"),
            String::from("-ExecutionPolicy"),
            String::from("Bypass"),
            String::from("-File"),
            script.clone(),
            String::from("-Update"),
        ];
        for a in inplace {
            args.push(a.clone());
        }
        Command::new("cmd").args(&args).spawn()?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    Err(anyhow("这个平台上没有已知的脱离式重启方式"))
}

#[cfg(unix)]
fn which(cmd: &str) -> bool {
    std::env::var("PATH").ok().is_some_and(|p| {
        p.split(':')
            .any(|d| std::path::Path::new(&format!("{d}/{cmd}")).exists())
    })
}

/// 从帧里取 body（`b64` + `body_len` + `body_sha256`），与卫星/中心同一套体例：
/// 先验长度与摘要，再解 base64 —— 摘要不符就不解第二遍。
pub fn body_of(f: &Frame) -> Result<Vec<u8>, String> {
    let b64 = f.b64.clone().unwrap_or_default();
    let raw = B64
        .decode(&b64)
        .map_err(|e| format!("body base64 解不开：{e}"))?;
    if let Some(l) = f.body_len {
        if l as usize != raw.len() {
            return Err(format!("body_len 说 {l}，实到 {} 字节", raw.len()));
        }
    }
    if let Some(sha) = f.body_sha256.as_deref().filter(|s| !s.is_empty()) {
        let mut h = Sha256::new();
        h.update(&raw);
        let got = hex(&h.finalize());
        if !got.eq_ignore_ascii_case(sha) {
            return Err(format!("body_sha256 不符：帧里写 {sha}，实为 {got}"));
        }
    }
    Ok(raw)
}

/// 主入口：处理一帧 `update`。返回的 `Outcome.restart` 为 true 时，调用方应当在
/// 把回帧写进隧道之后退出进程。
pub async fn run(f: &Frame, ctx: &Ctx<'_>) -> Outcome {
    let sid = f.sid.clone().unwrap_or_default();
    if sid.is_empty() {
        return Outcome::fail(
            400,
            "update_missing_sid",
            "update frame carries no sid: there is no way to answer it",
            None,
        );
    }
    let body = match body_of(f) {
        Ok(b) => b,
        Err(e) => return Outcome::fail(400, "update_body", e, None),
    };
    let req = match parse(&body) {
        Ok(r) => r,
        Err(e) => return Outcome::fail(400, "update_bad_json", e, None),
    };
    let art = match preflight(&req, ctx) {
        Ok(a) => a,
        Err(o) => return o,
    };

    if already_done(ctx.state_dir, &req.request_id) {
        // 重复投递：明确告诉调用方「这一单这台机器已经做过了」，不下载、不装、不重启。
        return Outcome {
            status: 200,
            body: json!({
                "ok": true, "phase": "replayed", "request_id": req.request_id,
                "node_id": ctx.node_id, "version": req.version,
                "message": "这台机器已经执行过这一条 request_id；没有重复安装，也没有再次重启",
            }),
            restart: false,
        };
    }

    journal(
        ctx.state_dir,
        &json!({"phase": "accepted", "request_id": req.request_id, "version": req.version, "target": our_target(), "sat_request_id": req.sat_request_id}),
    );

    // 1) 核销：这条指令真是中心签的、真是给这一台的。
    let (ok, msg) = match redeem(ctx, &req).await {
        Ok(v) => v,
        Err(e) => {
            journal(
                ctx.state_dir,
                &json!({"phase": "redeem_unreachable", "request_id": req.request_id, "error": e.to_string()}),
            );
            return Outcome::fail(502, "update_redeem_unreachable", e.to_string(), None);
        }
    };
    if !ok {
        journal(
            ctx.state_dir,
            &json!({"phase": "redeem_denied", "request_id": req.request_id, "reason": msg}),
        );
        return Outcome::fail(403, "update_not_authorized", msg, None);
    }

    // 2) 下载 + 校验
    let script = match download(ctx, &art, &req.download_base).await {
        Ok(p) => p,
        Err(e) => {
            journal(
                ctx.state_dir,
                &json!({"phase": "download_failed", "request_id": req.request_id, "error": e.to_string()}),
            );
            return Outcome::fail(502, "update_download_failed", e.to_string(), None);
        }
    };

    // 3) 只落文件（--no-start）：失败信息要留在我们手里，才能回给中心
    //
    // 原地升级参数在这里定：拿得到「正在跑的这条」就换这一条，拿不到就不带 `--in-place`
    // （安装器退回形态的标准落点）。**路径保持不变**是硬约束 —— 机器上可能有别的方式
    // 按原路径把桩拉起来（run.sh、容器 CMD、看门狗、cron），换位置 = 那些方式第二天
    // 拉起的还是旧文件，中心看到版本升了、机器上跑的仍是老的，比不升级更难查。
    let inplace: Vec<String> = if usable_path(ctx.exe) && usable_path(ctx.config_path) {
        inplace_args(ctx.exe, ctx.config_path)
    } else {
        eprintln!(
            "[stubd update] 拿不到本机可执行文件/配置路径（exe={} config={}）：本次退回安装器的标准落点，\
             路径**可能变**，按原路径拉起的方式需要跟着改",
            ctx.exe.display(),
            ctx.config_path.display()
        );
        Vec::new()
    };
    let mut install_args = vec![String::from("--no-start")];
    install_args.extend(inplace.iter().cloned());
    let in_place = !inplace.is_empty();
    let run = run_installer(
        &script,
        &install_args,
        Duration::from_secs(INSTALL_TIMEOUT_SECS),
    )
    .await;
    let excerpt = tail_chars(run.output.trim(), 6000);
    if run.timed_out || run.code != Some(0) {
        journal(
            ctx.state_dir,
            &json!({"phase": "install_failed", "request_id": req.request_id, "exit": run.code,
                    "timeout": run.timed_out, "stderr_tail": tail_chars(&excerpt, 1200)}),
        );
        let _ = std::fs::remove_file(&script);
        return Outcome {
            status: 502,
            body: json!({
                "ok": false, "phase": "install_failed", "request_id": req.request_id,
                "node_id": ctx.node_id, "version": req.version,
                "installer_exit": run.code, "installer_timeout": run.timed_out,
                "installer_output_tail": excerpt,
                "message": "安装器没有成功退出；**没有换任何文件**之外的一处：进程仍跑的是旧版本，隧道没断",
            }),
            restart: false,
        };
    }

    // 4) 安排重启 + 留 pending 标记（新进程起来第一件事就是补 done 回执）
    let pending = json!({
        "request_id": req.request_id, "version": req.version,
        "update_token": req.update_token, "at": now_secs(),
    });
    let _ = std::fs::write(pending_path(ctx.state_dir), pending.to_string());

    // 重启这一段的三种结局都要写进回话里：「装好了但没重启」和「装好了且已安排重启」
    // 在运维那边是两个完全不同的动作（前者要人去 kick 一次，后者什么都不用做）。
    // 措辞里要带上**换了哪儿**：原地换 = 按原路径拉起的方式（run.sh / 容器 CMD / 看门狗）
    // 照旧工作；退回标准落点 = 那些方式得跟着改。这话不说明就会被当成「升级坏了」。
    let where_note = if in_place {
        "同一个可执行文件路径原地替换"
    } else {
        "按安装器的标准落点装（路径可能变，按原路径拉起的方式要跟着改）"
    };
    let (restarting, note) = if !ctx.restart {
        (
            false,
            format!("self_update_restart = off：{where_note}，重启由人（或监管器）做"),
        )
    } else {
        let form = ctx
            .form_override
            .unwrap_or_else(|| current_form_override().unwrap_or(""));
        match spawn_restart(&script, ctx.state_dir, Some(form), &inplace) {
            Ok(()) => (
                true,
                format!("已另起进程跑安装器的第二段（{where_note}、同一个身份）；这个过程马上退出"),
            ),
            Err(e) => (
                false,
                format!("文件已就位（{where_note}），但安排重启失败：{e}；请手动重启"),
            ),
        }
    };
    journal(
        ctx.state_dir,
        &json!({"phase": "installed", "request_id": req.request_id, "version": req.version,
                "restarting": restarting, "in_place": in_place, "exit": run.code}),
    );

    Outcome {
        status: 200,
        body: json!({
            "ok": true, "phase": "installed", "request_id": req.request_id,
            "node_id": ctx.node_id, "version": req.version, "target": our_target(),
            "installer_exit": 0, "restarting": restarting, "in_place": in_place,
            "install_path": ctx.exe.to_string_lossy(), "message": note,
            "installer_output_tail": tail_chars(&excerpt, 2000),
        }),
        restart: restarting,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 把结果按 `resp_head/resp_body/resp_end` 三帧写回隧道（与推理响应同一套帧形，
/// 卫星那侧的调用槽本来就按这三帧收）。
pub fn emit(tx: &mpsc::UnboundedSender<Value>, sid: &str, o: &Outcome) {
    let body = o.body.to_string();
    let _ = tx.send(
        json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": o.status,
                           "headers": {"Content-Type": "application/json"}}),
    );
    let _ = tx
        .send(json!({"t": T_RESP_BODY, "sid": sid, "seq": 1, "b64": B64.encode(body.as_bytes())}));
    let _ = tx.send(json!({"t": T_RESP_END, "sid": sid, "seq": 2, "status": o.status,
                           "usage_source": "none", "finish_reason": if o.body.get("ok").and_then(|x| x.as_bool()) == Some(true) { "stop" } else { "error" }}));
}

/// 启动时补那一笔 done 回执：上一次自更新换完版本重启之后，只有新进程知道
/// 「这台机器真的跑到新版本了」。中心据此把意图行标成 applied（spec §8）。
pub async fn report_pending_done(ctx: &Ctx<'_>, current_version: &str) {
    let path = pending_path(ctx.state_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(pending) = serde_json::from_str::<Value>(&raw) else {
        // 读不出来的 pending 文件比没有更糟：它会一直留在那儿。删掉并说明，别默默留着。
        eprintln!(
            "[stubd update] {} 读不出 JSON，删掉（这一笔升级的 done 回执丢了）",
            path.display()
        );
        let _ = std::fs::remove_file(&path);
        return;
    };
    let rid = pending
        .get("request_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let token = pending
        .get("update_token")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let want = pending
        .get("version")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if rid.is_empty() || token.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let payload = json!({
        "node_id": ctx.node_id, "request_id": rid, "version": want,
        "update_token": token, "phase": "done", "final_version": current_version,
    });
    match call_center(ctx, payload).await {
        Ok((_s, v)) => {
            let recorded = v.get("recorded").and_then(|x| x.as_bool()).unwrap_or(false);
            journal(
                ctx.state_dir,
                &json!({"phase": "done", "request_id": rid, "final_version": current_version, "recorded": recorded}),
            );
            if want != current_version {
                eprintln!(
                    "[stubd update] 自更新回执：目标 {want}，实际在跑 {current_version} —— \
                     中心那边会记下这一对差异（多半是发布清单与装机版本不一致）"
                );
            } else {
                eprintln!("[stubd update] 自更新回执已补：{rid} → {current_version}");
            }
        }
        Err(e) => {
            // 不删文件：回执没送到，留着下次启动再补一次。这条重试是幂等的
            // （中心 FinishStubUpdateIntent 只认第一次 applied_at）。
            eprintln!("[stubd update] 补 done 回执失败（下次启动再试）：{e}");
            return;
        }
    }
    let _ = std::fs::remove_file(&path);
}

/// 本机上下文的所有权版本：给后台任务用（隧道读循环只把帧塞过来）。
#[derive(Clone)]
pub struct OwnedCtx {
    pub center_base: String,
    pub link_secret: String,
    pub state_dir: PathBuf,
    pub restart: bool,
    pub allow: bool,
    /// 见 `Ctx::exe`：这台实际在跑的那条可执行文件。启动方（main）负责填。
    pub exe: PathBuf,
    /// 见 `Ctx::config_path`：这个进程用的那份配置。
    pub config_path: PathBuf,
}

impl OwnedCtx {
    fn ctx<'a>(&'a self, node_id: &'a str) -> Ctx<'a> {
        Ctx {
            node_id,
            link_secret: &self.link_secret,
            center_base: &self.center_base,
            state_dir: &self.state_dir,
            exe: &self.exe,
            config_path: &self.config_path,
            restart: self.restart,
            form_override: None,
        }
    }
}

/// 读循环 → 自更新后台任务的消息。
pub enum Msg {
    /// 某条隧道握手完成：带来**中心认定的** node_id。本机配置里通常留空（编号归中心），
    /// 所以「我是谁」只能在 hello_ack 之后才知道 —— 而核销恰好需要这一个值。
    Ack(String),
    /// 一条 `update` 帧，连带**这条隧道自己的出帧口**：回话要回到投来这条帧的那条隧道
    /// （桩同时挂几条卫星，用错出口就等于把结果寄给另一台卫星）。
    Frame(Frame, mpsc::UnboundedSender<Value>),
}

/// 自更新后台任务：一条帧 = 一次「核销 → 下载 → 校验 → 落文件 → 安排重启」，
/// 几十秒量级。读循环里绝不能做这种事（ping/cancel/后续单全被堵住），所以那边只
/// `send(Msg::Frame)`，这里一条一条慢慢跑。
///
/// 任务只跑一条：同时来两条 update（两颗卫星同时转投）时，后一条会排在后面；
/// 同 `request_id` 的那一条会被 journal 挡掉，不会装两遍。
pub async fn supervisor(mut rx: mpsc::UnboundedReceiver<Msg>, owned: OwnedCtx) {
    let mut node_id = String::new();
    let mut receipt_sent = false;
    while let Some(m) = rx.recv().await {
        match m {
            Msg::Ack(nid) => {
                if !nid.trim().is_empty() {
                    node_id = nid.trim().to_string();
                }
                if !receipt_sent && !node_id.is_empty() {
                    // 上一次自更新留下的 pending：补那一笔 done 回执（中心那边才知道
                    // 「这台机器真的换完版本回来了」，而不是靠版本号变化去猜）。
                    if pending_path(&owned.state_dir).exists() {
                        report_pending_done(&owned.ctx(&node_id), &crate::version::release_tag())
                            .await;
                        receipt_sent = true;
                    }
                }
            }
            Msg::Frame(f, tx) => {
                let sid = f.sid.clone().unwrap_or_default();
                if !owned.allow {
                    let o = Outcome::fail(
                        403,
                        "update_disabled_here",
                        "这台桩明确关掉了自更新（allow_self_update = off）；要换版本请手动跑同一条安装命令",
                        None,
                    );
                    emit(&tx, &sid, &o);
                    continue;
                }
                if node_id.is_empty() {
                    // 还没拿到中心给的编号就没有「我是谁」，也就无从核销。让调用方重试，
                    // 而不是拿空串去核销一张注定不对的票。
                    let o = Outcome::fail(
                        409,
                        "update_identity_unavailable",
                        "这条隧道还没拿到中心编号（hello_ack 未落地），无法核销升级令牌；请稍后重试",
                        None,
                    );
                    emit(&tx, &sid, &o);
                    continue;
                }
                let o = run(&f, &owned.ctx(&node_id)).await;
                emit(&tx, &sid, &o);
                if o.restart {
                    // 让最后几帧真的写进 socket，再让开位置：安装器那一段会停掉我们。
                    tokio::time::sleep(REPLY_FLUSH_GRACE).await;
                    eprintln!(
                        "[stubd] 自更新已落地，退出旧进程（新二进制在同一位置上，由安装器重新拉起）"
                    );
                    std::process::exit(0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试里的 link_secret：形状是真的（64 位 hex），值只在临时目录里用。
    const TEST_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn ctx_in<'a>(dir: &'a Path, node: &'a str) -> Ctx<'a> {
        Ctx {
            node_id: node,
            link_secret: TEST_SECRET,
            center_base: "https://center.invalid",
            state_dir: dir,
            // 测试里不指向真实的可执行文件/配置：`usable_path` 认不出来，于是这些用例
            // 都走「不带 --in-place」那条分支。原地换文件那段由上面两个纯函数用例锁参数，
            // 真正落盘由 install.sh 那侧的脚本测（packaging/tests/install-identity.sh）。
            exe: dir,
            config_path: dir,
            restart: true,
            form_override: Some("--run"),
        }
    }

    fn req() -> UpdateReq {
        UpdateReq {
            request_id: "upd-1-aaaa".into(),
            node_id: "n-demo".into(),
            version: "0.1.36".into(),
            download_base: "https://x.ei.ac.cn/satnet-stub-dist".into(),
            update_token: "deadbeef".repeat(8).into(),
            artifacts: vec![
                Artifact {
                    target: "linux-x86_64".into(),
                    file: "stubd-0.1.36-linux-x86_64-install.sh".into(),
                    sha256: "ab".repeat(32).into(),
                },
                Artifact {
                    target: "windows-x86_64".into(),
                    file: "stubd-0.1.36-windows-x86_64-install.ps1".into(),
                    sha256: "cd".repeat(32).into(),
                },
            ],
            sat_request_id: "sat-1".into(),
        }
    }

    #[test]
    fn target_looks_like_ci_labels() {
        let t = our_target();
        assert!(
            t == "linux-x86_64"
                || t == "linux-arm64"
                || t == "macos-x86_64"
                || t == "macos-arm64"
                || t == "windows-x86_64"
                || t == "unsupported-target",
            "target label {t} does not follow the CI naming"
        );
    }

    #[test]
    fn node_mismatch_is_refused() {
        let dir = std::env::temp_dir();
        let mut r = req();
        r.node_id = "somebody-elses-node".into();
        let o = preflight(&r, &ctx_in(&dir, "n-demo")).unwrap_err();
        assert_eq!(o.status, 403);
        assert_eq!(o.body["code"], "update_node_mismatch");
    }

    #[test]
    fn missing_token_is_refused() {
        let dir = std::env::temp_dir();
        let mut r = req();
        r.update_token = String::new();
        let o = preflight(&r, &ctx_in(&dir, "n-demo")).unwrap_err();
        assert_eq!(o.body["code"], "update_token_missing");
    }

    #[test]
    fn http_download_base_is_refused() {
        let dir = std::env::temp_dir();
        let mut r = req();
        r.download_base = "http://x.ei.ac.cn/satnet-stub-dist".into();
        let o = preflight(&r, &ctx_in(&dir, "n-demo")).unwrap_err();
        assert_eq!(o.body["code"], "update_bad_download_base");
    }

    #[test]
    fn missing_sha_is_refused() {
        let dir = std::env::temp_dir();
        let mut r = req();
        r.artifacts[0].sha256 = String::new();
        let want = our_target();
        if want != "linux-x86_64" {
            return; // 这条用例只在 linux-x86_64 上有意义（产物表按它写）
        }
        let o = preflight(&r, &ctx_in(&dir, "n-demo")).unwrap_err();
        assert_eq!(o.body["code"], "update_sha_missing");
    }

    #[test]
    fn other_target_artifact_is_not_picked() {
        let mut r = req();
        r.artifacts.retain(|a| a.target == "windows-x86_64");
        let want = our_target();
        if want != "linux-x86_64" {
            return;
        }
        let dir = std::env::temp_dir();
        let o = preflight(&r, &ctx_in(&dir, "n-demo")).unwrap_err();
        assert_eq!(o.body["code"], "update_no_artifact_for_target");
    }

    #[test]
    fn file_names_with_path_or_shell_are_rejected() {
        for bad in [
            "../evil-install.sh",
            "a;rm -rf-install.sh",
            "a b-install.sh",
            "install.sh",
        ] {
            assert!(
                !is_install_script(bad),
                "{bad} must not pass the file-name gate"
            );
        }
    }

    #[test]
    fn journal_dedupe_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("stubd-update-test-{}", now_secs()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(!already_done(&dir, "upd-7"));
        journal(&dir, &json!({"phase": "installed", "request_id": "upd-7"}));
        assert!(already_done(&dir, "upd-7"));
        assert!(!already_done(&dir, "upd-8"));
        // accepted / failed 不算「做过」：装失败的那一单，人改了东西之后可以再按一次
        journal(&dir, &json!({"phase": "accepted", "request_id": "upd-9"}));
        assert!(!already_done(&dir, "upd-9"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 关掉开关时，回话必须**回到投来这条帧的那条隧道**，而且是正常的三帧。
    /// （桩同时挂几条卫星：回错出口 = 点按钮的人什么也看不到。）
    #[tokio::test]
    async fn a_disabled_stub_answers_on_the_tunnel_that_asked() {
        let dir = std::env::temp_dir().join(format!("stubd-update-off-{}", now_secs()));
        let _ = std::fs::create_dir_all(&dir);
        let (frame_tx, frame_rx) = mpsc::unbounded_channel::<Msg>();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let owned = OwnedCtx {
            center_base: "https://center.invalid".into(),
            link_secret: TEST_SECRET.into(),
            state_dir: dir.clone(),
            restart: true,
            allow: false,
            exe: dir.join("stubd"),
            config_path: dir.join("config.toml"),
        };
        let handle = tokio::spawn(supervisor(frame_rx, owned));

        let mut f = Frame::default();
        f.t = "update".into();
        f.sid = Some("sid-up-1".into());
        frame_tx
            .send(Msg::Frame(f, out_tx.clone()))
            .expect("转手这条帧");
        drop(frame_tx);

        // 等后台任务收工（发送端已 drop，它处理完这条帧就退出），再取出帧：
        // 断言的是「回话落在这条隧道的出帧口上」，不是「过了多久」。
        let _ = handle.await;
        let mut got = Vec::new();
        while let Ok(v) = out_rx.try_recv() {
            got.push(v);
        }
        assert_eq!(got.len(), 3, "应当是 head/body/end 三帧：{got:?}");
        assert_eq!(got[0]["t"], "resp_head");
        assert_eq!(got[0]["sid"], "sid-up-1");
        assert_eq!(got[0]["status"], 403);
        let body: Value = serde_json::from_str(
            &String::from_utf8(super::B64.decode(got[1]["b64"].as_str().unwrap()).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["code"], "update_disabled_here", "{body}");
        assert_eq!(got[2]["t"], "resp_end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 原地升级必须端**真路径**给安装器：拿不准就不带 `--in-place`（安装器退回标准落点，
    /// 回话里说明路径可能变），也不端一条不存在的路径过去换。
    /// 2027-01-01 的硬约束：可执行文件路径保持不变 —— 机器上可能有别的方式按原路径把
    /// 桩拉起来（run.sh、容器 CMD、看门狗、cron）。
    #[cfg(not(windows))]
    #[test]
    fn inplace_targets_the_real_running_paths_only() {
        let dir = match std::env::temp_dir().to_str() {
            Some(s) => Path::new(s).join(format!("stubd-inplace-{}", std::process::id())),
            None => return,
        };
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("stubd");
        let cfgp = dir.join("config.toml");
        let _ = std::fs::write(&exe, b"#!/bin/sh\nexit 0\n");
        let _ = std::fs::write(&cfgp, "link_secret = \"s\"\n");

        // 两条都在 → 参数就是这五个，顺序固定（安装器按名取值，但固定顺序少一层歧义）
        assert!(usable_path(&exe) && usable_path(&cfgp));
        assert_eq!(
            inplace_args(&exe, &cfgp),
            vec![
                String::from("--in-place"),
                String::from("--bin-path"),
                exe.to_string_lossy().to_string(),
                String::from("--config-path"),
                cfgp.to_string_lossy().to_string(),
            ]
        );
        // 二进制被删掉（current_exe 给不出可用路径）→ 不端假路径
        let gone = dir.join("stubd.moved");
        assert!(!usable_path(&gone));
        // 相对路径也不给：安装器会按自己的 cwd 解释它
        assert!(!usable_path(Path::new("stubd")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 安装脚本得由**听得懂它的外壳**去跑。以前写死 `sh`：Windows 上等于拿 sh 执行一份
    /// PowerShell 脚本，失败信息是「找不到命令」，排查的人跑去查网络。
    /// 这一条不分平台（`installer_invocation` 是纯函数），Windows 上的测试同样看得到。
    #[test]
    fn the_installer_script_is_run_by_the_shell_that_understands_it() {
        let sh = Path::new("/tmp/stubd-0.1.35-linux-x86_64-install.sh");
        let (prog, argv) = installer_invocation(sh);
        assert_eq!(prog, "sh");
        assert_eq!(
            argv,
            vec![sh.to_string_lossy().to_string(), String::from("--update")]
        );

        let ps = Path::new("C:/tmp/stubd-0.1.35-windows-x86_64-install.ps1");
        let (prog, argv) = installer_invocation(ps);
        assert_eq!(prog, "powershell");
        // `-File <脚本>` 必须在，`-Update` 在最后：extra（--no-start / 原地参数）追加在它后面
        assert_eq!(argv.get(3).map(|s| s.as_str()), Some("-File"));
        assert_eq!(argv.get(4), Some(&ps.to_string_lossy().to_string()));
        assert_eq!(argv.last().map(|s| s.as_str()), Some("-Update"));
    }

    /// 这两条路径要拼进 `sh -c` 那一行，所以引用是这里的责任：空格、单引号、`$` 都不能
    /// 被二次解释。带空格的路径不是罕见事（`/home/Local Admin/...`）。
    #[test]
    fn shell_quoting_holds_paths_with_spaces_and_quotes() {
        assert_eq!(shquote("/opt/stubd/stubd"), "'/opt/stubd/stubd'");
        assert_eq!(shquote("/home/a b/stubd"), "'/home/a b/stubd'");
        assert_eq!(shquote("/home/it's/stubd"), r"'/home/it'\''s/stubd'");
        // 拼出来的这一行必须只有一个参数在此处（用 sh 自己验一次，不靠眼看）
        let tricky = "/tmp/stub d q'x $((1+1))/stubd";
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf '%s' {}", shquote(tricky)))
            .output()
            .expect("跑 sh");
        assert_eq!(String::from_utf8_lossy(&out.stdout), tricky);
    }

    /// 升级留下的东西由**活下来的那个进程**扫：旧二进制的 `.old`、下载来的安装器。
    /// journal / pending / restart 日志要留着 —— 那是查事故时唯一的现场。
    #[test]
    fn sweep_clears_leftovers_but_keeps_the_paper_trail() {
        let dir = match std::env::temp_dir().to_str() {
            Some(s) => Path::new(s).join(format!("stubd-sweep-{}", std::process::id())),
            None => return,
        };
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("stubd");
        let old = dir.join("stubd.old");
        let _ = std::fs::write(&exe, b"new");
        let _ = std::fs::write(&old, b"old");
        // 上次留下的安装器（很旧）与这次正在跑的（很新）：旧的清掉，新的不能碰
        let stale = dir.join("stubd-9-linux-x86_64-install.sh.part");
        let fresh = dir.join("stubd-10-linux-x86_64-install.sh.part");
        let _ = std::fs::write(&stale, b"#!/bin/sh\n");
        let _ = std::fs::write(&fresh, b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o500));
            let _ = std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o500));
        }
        #[cfg(unix)]
        {
            let old_age = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
            let _ = filetime_set(&stale, old_age);
        }
        let journal = dir.join("update-journal.jsonl");
        let pending = dir.join("update-pending.json");
        let log = dir.join("update-restart.log");
        let _ = std::fs::write(&journal, "{}");
        let _ = std::fs::write(&pending, "{}");
        let _ = std::fs::write(&log, "x");

        sweep_update_leftovers(Some(&exe), &dir);

        assert!(!old.exists(), "旧二进制应该被扫掉");
        assert!(!stale.exists(), "上次留下的安装器应该被清掉");
        assert!(fresh.exists(), "正在跑的这一单不能抽掉");
        assert!(
            journal.exists() && pending.exists() && log.exists(),
            "现场记录要留着"
        );
        assert!(exe.exists(), "正在跑的这一条永远不动");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 把 mtime 往前挪（std 没有跨平台的 utimens，这里只用 unix；其它平台跳过该断言分支）。
    #[cfg(unix)]
    fn filetime_set(path: &Path, when: std::time::SystemTime) -> std::io::Result<()> {
        // 没有 libc 依赖：直接改文件的 atime/mtime 用 touch 语义 —— 起一条 sh 就够，
        // 测试环境里有 sh（这个 crate 的安装器路径也是 sh 驱动的）。
        let secs = when
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "touch -t \"$(date -u -d @{secs} +%Y%m%d%H%M.%S 2>/dev/null || echo 200001010000.00)\" {}",
                path.to_string_lossy()
            ))
            .output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(
                String::from_utf8_lossy(&out.stderr).to_string(),
            ))
        }
    }

    #[test]
    fn tail_keeps_the_end() {
        let s = "头部过程输出\n".repeat(500) + "真正的失败原因在最后";
        let t = tail_chars(&s, 200);
        assert!(t.ends_with("真正的失败原因在最后"));
        assert!(t.len() <= 203);
    }

    #[test]
    fn body_of_checks_digest() {
        let mut f = Frame::default();
        let body = b"{\"request_id\":\"r\"}";
        let mut h = Sha256::new();
        h.update(body);
        f.b64 = Some(B64.encode(body));
        f.body_len = Some(body.len() as i64);
        f.body_sha256 = Some(hex(&h.finalize()));
        assert_eq!(body_of(&f).unwrap(), body);

        f.body_sha256 = Some("00".repeat(32));
        assert!(body_of(&f).unwrap_err().contains("body_sha256"));
    }

    #[cfg(unix)]
    #[test]
    fn asks_who_started_us_with_a_plain_ps() {
        // 0.1.35 在 CI 的 mac runner 上就是编在这类「本机有、runner 没有」的 API 上：
        // std::os::unix::process::parent_pid() 本机 1.100 编得过，runner 上 E0425。
        // 换成 ps 之后这条必须仍然问得出父进程（测试进程一定有父进程）。
        let p = parent_pid_unix();
        assert!(matches!(p, Some(n) if n > 0), "ps 问不出父进程：{:?}", p);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_never_calls_a_background_stub_a_daemon() {
        // 常驻形态必须由那个 LaunchDaemon 定义说话。CI 的 mac runner 上它不在，
        // 于是无论父进程是谁都不该答 --system —— 答错了安装器就换单元、换落点，
        // 按原路径拉起桩的那条 wrapper 白写。
        assert!(!std::path::Path::new("/Library/LaunchDaemons/com.satnet.stubd.plist").exists());
        assert_ne!(current_form_override(), Some("--system"));
    }
}
