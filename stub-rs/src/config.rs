use anyhow::{anyhow, Result};
use clap::Parser;
use serde::Deserialize;
use std::path::PathBuf;

/// stubd 的全部可配置项。优先级：CLI 参数 > 环境变量 > 配置文件 > 默认值。
///
/// 配置文件：`--config` 或 `STUB_CONFIG`；按扩展名/内容嗅探支持 TOML 与 JSON。
/// 没指路径时按这个顺序找（`--print-paths` 会把真正生效的那条连来源一起打出来）：
/// 1) `$STUB_CONFIG_DIR`（没设就看 `$XDG_CONFIG_HOME`，再退回 `~/.config`）下的 `stubd/config.toml`，
///    同目录再试 `stubd/config.json`；
/// 2) Windows 上再试 `%USERPROFILE%\.satnet\config.json`；
/// 3) 都没有则用当前目录的 `config.json`。
/// 状态目录同理：`$STUB_STATE_DIR` → `$XDG_STATE_HOME`（或 `~/.local/share`）→ Windows 的
/// `%LOCALAPPDATA%`/`%APPDATA%`。装成服务时都不走这套默认：systemd 单元把配置钉在
/// `/etc/stubd/config.toml`，Windows 计划任务钉在 `%ProgramData%\satnet\config.toml`，
/// 两边都同时钉死状态目录 —— 换运行账号也不会把节点身份搬走。
///
/// 环境变量（与配置文件同走上面那条优先级链）：`STUB_CENTER_URL`、`STUB_LINK_SECRET`、
/// `STUB_ACCOUNT`、`STUB_NODE_ID`、`STUB_NAME`、`STUB_ENGINE`、`STUB_ENGINE_BASE_URL`、
/// `STUB_API_KEY`（引擎自己的密钥，引擎不需要就不设）、
/// `STUB_MAX_CONCURRENCY`、`STUB_ENGINE_TIMEOUT_MS`、`STUB_MODEL_ALLOW`/`STUB_MODEL_DENY`/
/// `STUB_MODEL_ALIAS`、`STUB_GROUP`/`STUB_WEIGHT`/`STUB_PRIORITY`/`STUB_TAGS`/`STUB_DEVICE`/
/// `STUB_VRAM_MB`、`STUB_COLD_START_MS`、`STUB_SLA_TTFT_MS`、`STUB_LEDGER_PATH`、
/// `STUB_ADVERTISE_INTERVAL`、`STUB_BODY_CHUNK_BYTES`；中心那三项还认旧名
/// `SATNET_CENTER_URL`/`SATNET_LINK_SECRET`/`SATNET_ACCOUNT`。装包与排障只用得上
/// `--config`、`STUB_CONFIG`、`STUB_CONFIG_DIR`、`STUB_STATE_DIR` 和 `--print-paths`。
#[derive(Parser, Debug)]
#[command(
    name = "stubd",
    about = "本地供给桩：把本地推理引擎接到中心（STun v0）",
    version = concat!(
        env!("CARGO_PKG_VERSION"),
        " (",
        env!("STUB_BUILD_TARGET"),
        " ",
        env!("STUB_BUILD_PROFILE"),
        " ",
        env!("STUB_BUILD_TIME"),
        " ",
        env!("STUB_BUILD_COMMIT"),
        ")"
    )
)]
pub struct Cli {
    /// 配置文件（.toml 或 .json）
    #[arg(long)]
    pub config: Option<String>,
    /// 中心隧道地址。不传就用包里烘好的出厂默认中心（公开版 wss://x.ei.ac.cn/satnet/tunnel）；
    /// 自建中心/测试环境才需要传，例如 ws://127.0.0.1:3002/satnet/tunnel
    #[arg(long)]
    pub center: Option<String>,
    /// 与中心约定的 link_secret（>=16 字符；不传则安装器用系统随机源生成并写进配置，不在终端回显）。
    /// 一个值代表一个推理引擎：在本机自己换一个新值，中心把它当成全新节点 —— 旧渠道、历史结算、
    /// 健康记录不再与它关联（并非删除），渠道要重建。给同一台机器上的同一节点换钥匙是另一回事：
    /// 用中心后台的轮换 POST /api/provider/nodes/:id/rotate，节点、渠道、历史都保留。
    #[arg(long)]
    pub secret: Option<String>,
    /// 供应者账号名（中心里的用户名）：这台机器的收益归它。例 --account prov1
    /// 这个参数、已有配置文件、环境变量 STUB_ACCOUNT 三处任一处给了就行；三处都没有时
    /// 安装器报错退出并给出中心网址，不会替你编一个默认账号，也不会先把服务装起来。
    #[arg(long)]
    pub account: Option<String>,
    /// 兼容项（不建议）：中心侧已有的 node_id。新流程只填 account，编号由中心生成
    #[arg(long)]
    pub node_id: Option<String>,
    /// 展示名（中心渠道名会用它：satnet-<账号 · 设备>）
    #[arg(long)]
    pub name: Option<String>,

    // ---- 引擎接线 ----
    /// auto | ollama | openai（决定中心侧渠道类型：ollama→内置 Ollama 类型，openai→OpenAI 类型）
    #[arg(long)]
    pub engine: Option<String>,
    /// ollama: http://127.0.0.1:11434  llama-server: http://host:port/v1
    #[arg(long)]
    pub engine_base: Option<String>,
    /// 引擎自己的 api-key（引擎开了鉴权才需要：llama-server --api-key / vLLM --api-key）。
    /// 桩会在「桩 → 引擎」这一跳上补 `Authorization: Bearer <key>`。
    /// 隧道请求不带这个 key —— 中心到桩用的是 link_secret，中心也不往帧里塞任何引擎密钥，
    /// 所以引擎密钥只能在桩这边给。不想让它出现在 ps / shell history 里，
    /// 就用 STUB_API_KEY 环境变量或配置文件里的 api_key（安装脚本写出来的配置是 0600）。
    #[arg(long)]
    pub api_key: Option<String>,
    #[arg(long)]
    pub max_concurrency: Option<usize>,
    /// 单次引擎调用硬上限（毫秒，默认 90000）：挂起的上游必须自己掐掉
    #[arg(long)]
    pub engine_timeout_ms: Option<u64>,

    // ---- 供给目录（默认全量广播，只允许 provider 自己收窄）----
    /// 只广播这些引擎模型，逗号分隔，支持 * 通配。
    /// 引擎里的名字与上报用的名字都能匹配：`--model-deny x` 与
    /// `--model-deny /root/models/x.gguf` 是同一件事。
    #[arg(long)]
    pub model_allow: Option<String>,
    /// 永不广播这些引擎模型，逗号分隔，支持 * 通配（匹配规则同上）
    #[arg(long)]
    pub model_deny: Option<String>,
    /// 改名广播：`引擎名=平台名`，逗号分隔。左边写引擎里的名字或面板上的名字都行。
    /// 默认只把「看起来是本地文件路径」的名字收成模型名（`/root/models/x.gguf` → `x`，
    /// 见 modelname.rs）；ollama 的 `ns/name:tag`、HF 的 `org/repo:Q4_K_M`、带端口的
    /// `host:5000/x` 全部透传。引擎自己严格校验模型名（vLLM 没加 --served-model-name、
    /// LM Studio 开了校验）时，请在引擎侧给稳定名，别让桩去记原始路径。
    #[arg(long)]
    pub model_alias: Option<String>,

    // ---- 注册配置（中心按 SATNET_ALLOW_NODE_ROUTE_HINTS 采信）----
    /// 上报到中心的路由分组（空=用中心默认）
    #[arg(long)]
    pub group: Option<String>,
    /// 权重（同模型多供给时的相对权重，0-1000）
    #[arg(long)]
    pub weight: Option<i64>,
    /// 优先级（越大越优先，0-1000）
    #[arg(long)]
    pub priority: Option<i64>,
    /// 标签，逗号分隔（中心按 tag 归组渠道）
    #[arg(long)]
    pub tags: Option<String>,
    /// 硬件描述，例如 "GTX 1080 8GB"（披露用）
    #[arg(long)]
    pub device: Option<String>,
    /// 显存容量 MB（披露用）
    #[arg(long)]
    pub vram_mb: Option<i64>,

    // ---- 模型参数集披露：闲时卸载 / 冷启动 ----
    /// 冷启动预算 ms：模型卸载后再加载到能出第一个 token 的最坏时间。
    /// 0=不声明；引擎自己报告 unloaded/sleeping 时自动套用（未配置则用 120000）
    #[arg(long)]
    pub cold_start_ms: Option<i64>,
    /// 热态 TTFT 承诺（ms）；0=不声明。中心据此做 SLA 评分，未到阈值不摘除模型
    #[arg(long)]
    pub sla_ttft_ms: Option<i64>,

    #[arg(long)]
    pub self_check: bool,
    /// 打印版本、解析出的配置/状态目录与节点身份来源后退出（安装/升级自检用）
    #[arg(long)]
    pub print_paths: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct FileConfig {
    pub center_url: Option<String>,
    pub link_secret: Option<String>,
    /// 供应者账号名（中心用户名）：决定这台机器的收益归属
    pub account: Option<String>,
    /// 兼容项：中心侧已有的 node_id；留空由中心编号
    pub node_id: Option<String>,
    pub name: Option<String>,
    pub engine: Option<String>,
    pub engine_base: Option<String>,
    /// 引擎 api-key（写在配置文件里，同样只用于出站请求）
    pub api_key: Option<String>,
    pub max_concurrency: Option<usize>,
    pub body_chunk_bytes: Option<usize>,
    pub ledger_path: Option<String>,
    pub advertise_interval_secs: Option<u64>,
    pub model_allow: Option<String>,
    pub model_deny: Option<String>,
    pub model_alias: Option<String>,
    pub engine_timeout_ms: Option<u64>,
    pub group: Option<String>,
    pub weight: Option<i64>,
    pub priority: Option<i64>,
    pub tags: Option<String>,
    pub device: Option<String>,
    pub vram_mb: Option<i64>,
    pub cold_start_ms: Option<i64>,
    pub sla_ttft_ms: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// 实际加载的配置文件（没有加载时是「将会查找」的默认路径）
    pub config_path: String,
    pub center_url: String,
    pub link_secret: String,
    /// 供应者账号名（中心用户名）。空 = 未配置，中心退回默认户头并被警告
    pub account: String,
    /// account 的来源，供 --print-paths 诊断用（cli/env/config file/unset）
    pub account_source: &'static str,
    /// 兼容 override：空 = 不发送 node_id，由中心编号
    pub node_id: String,
    pub name: String,
    pub engine: String,
    pub engine_base: String,
    /// 引擎 api-key；空 = 不带 Authorization。只出站使用，绝不进日志、--print-paths、hello 帧。
    pub api_key: String,
    /// api_key 的来源（cli/env/config file/unset），供 --print-paths 诊断
    pub api_key_source: &'static str,
    pub max_concurrency: usize,
    pub body_chunk_bytes: usize,
    pub ledger_path: String,
    pub advertise_interval_secs: u64,
    /// 只广播匹配这些模式的引擎模型（空=不限制）
    pub model_allow: Vec<String>,
    /// 永不广播的引擎模型（默认为空：引擎列什么就广播什么）
    pub model_deny: Vec<String>,
    /// `引擎名 → 平台名`。默认空 = 模型名透传（provider 只需改 URL，不需为平台改名）
    pub model_alias: Vec<(String, String)>,
    /// 单次引擎调用的硬上限（含首字节等待）。默认 90s：
    /// 允许接入任意模型（含云端代跑）之后，挂起的上游会长期占用 max_concurrency 名额，
    /// 必须由桩自己掐掉；冷启动预算在此之上再叠加。
    pub engine_timeout_ms: u64,

    // 注册配置
    pub group: String,
    pub weight: i64,
    pub priority: i64,
    pub tags: String,
    pub device: String,
    pub vram_mb: i64,

    // 模型参数集披露
    pub cold_start_ms: i64,
    pub sla_ttft_ms: i64,
}

/// 引擎报告 unloaded/sleeping 而 provider 没显式声明冷启动预算时的兜底值。
pub const DEFAULT_COLD_START_MS: i64 = 120_000;

/// 出厂默认中心（编译期烘进二进制，见 build.rs 里的 STUB_CENTER_URL）。
/// 公开版打的是生产中心，所以首页安装命令可以不写 --center；自建中心再传。
pub const DEFAULT_CENTER_URL: &str = env!("STUB_DEFAULT_CENTER_URL");

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

/// 各平台的「配置目录 / 状态目录」。
///
/// 只看 HOME 在 Windows 上是错的：服务或计划任务的进程通常没有 HOME，
/// 于是 node_id 会落到**当前工作目录**（服务模式下就是 system32），
/// 重启即丢节点身份 —— 中心侧的渠道和历史账本会被切成两半。
/// 因此按各平台自己的约定取目录；只剩工作目录兜底时返回 is_fallback，
/// 调用方必须打警告（身份漂移是可观测事故，不是实现细节）。
fn base_dirs_from(
    os: &str,
    get: &dyn Fn(&str) -> Option<String>,
) -> (PathBuf, PathBuf, &'static str, bool) {
    let (mut cfg, mut state, mut source, mut fallback) = platform_dirs(os, get);

    // 显式覆盖放在最外层：服务（systemd / 计划任务 / launchd）要把身份目录钉死。
    // 否则换运行账号（例如计划任务从当前用户改成 SYSTEM）时，node_id 会跟着账号
    // 搬到另一个 AppData —— 中心侧看到的是「老节点掉了，多了个新节点」，
    // 通道和历史账本就此断链。
    let pick2 = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let overridden = pick2("STUB_CONFIG_DIR").is_some() || pick2("STUB_STATE_DIR").is_some();
    if let Some(c) = pick2("STUB_CONFIG_DIR") {
        cfg = PathBuf::from(c);
    }
    if let Some(s) = pick2("STUB_STATE_DIR") {
        state = PathBuf::from(s);
    }
    if overridden {
        source = "STUB_CONFIG_DIR/STUB_STATE_DIR";
        fallback = false;
    }
    (cfg, state, source, fallback)
}

fn platform_dirs(
    os: &str,
    get: &dyn Fn(&str) -> Option<String>,
) -> (PathBuf, PathBuf, &'static str, bool) {
    let pick = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());

    if os == "windows" {
        if let (Some(roaming), Some(local)) = (pick("APPDATA"), pick("LOCALAPPDATA")) {
            return (
                PathBuf::from(roaming).join("stubd"),
                PathBuf::from(local).join("stubd"),
                "APPDATA/LOCALAPPDATA",
                false,
            );
        }
        if let Some(profile) = pick("USERPROFILE").or_else(|| pick("HOME")) {
            return (
                PathBuf::from(&profile).join("AppData").join("Roaming").join("stubd"),
                PathBuf::from(&profile).join("AppData").join("Local").join("stubd"),
                "USERPROFILE",
                false,
            );
        }
        return (
            PathBuf::from("stubd-config"),
            PathBuf::from("stubd-state"),
            "cwd",
            true,
        );
    }

    let home = pick("HOME");
    let cfg = pick("XDG_CONFIG_HOME")
        .map(|v| PathBuf::from(v).join("stubd"))
        .or_else(|| home.as_ref().map(|h| PathBuf::from(h).join(".config").join("stubd")));
    let state = pick("XDG_STATE_HOME")
        .map(|v| PathBuf::from(v).join("stubd"))
        .or_else(|| {
            home.as_ref()
                .map(|h| PathBuf::from(h).join(".local").join("share").join("stubd"))
        });
    let source = if pick("XDG_CONFIG_HOME").is_some() || pick("XDG_STATE_HOME").is_some() {
        "XDG"
    } else {
        "HOME"
    };
    match (cfg, state) {
        (Some(c), Some(s)) => (c, s, source, false),
        _ => (
            PathBuf::from("stubd-config"),
            PathBuf::from("stubd-state"),
            "cwd",
            true,
        ),
    }
}

/// 生产入口：按当前进程的真实环境解析目录。
pub fn base_dirs() -> (PathBuf, PathBuf, &'static str, bool) {
    base_dirs_from(std::env::consts::OS, &|k| std::env::var(k).ok())
}

fn state_dir() -> PathBuf {
    let (_, dir, _, fallback) = base_dirs();
    let _ = std::fs::create_dir_all(&dir);
    if fallback {
        // 身份写在 CWD 里 = 换个工作目录就变成另一台节点。必须让人看见。
        eprintln!(
            "[stubd] 警告：找不到用户目录，配置/账本降级写到当前目录（{}）。换目录跑就等于换一台机器，请设置 HOME 或 STUB_CONFIG_DIR/STUB_STATE_DIR。",
            dir.display()
        );
    }
    dir
}

/// 配置文件里认得的键（与 FileConfig 一一对应）。
/// 加字段时同步这里：拼错的键会被点名，而不是静默失效。
const KNOWN_KEYS: &[&str] = &[
    "center_url",
    "link_secret",
    "account",
    "node_id",
    "name",
    "engine",
    "engine_base",
    "api_key",
    "max_concurrency",
    "body_chunk_bytes",
    "ledger_path",
    "advertise_interval_secs",
    "model_allow",
    "model_deny",
    "model_alias",
    "engine_timeout_ms",
    "group",
    "weight",
    "priority",
    "tags",
    "device",
    "vram_mb",
    "cold_start_ms",
    "sla_ttft_ms",
];

/// 拼错的配置键过去会静默失效（实测把 link_token 写进去没人报错，
/// 然后花半天查「为什么中心拒绝握手」）。发布给外部 provider 后这类
/// 摩擦成本最高，所以这里把不认识的键挑出来给调用方点名。
fn unknown_keys(text: &str, is_toml: bool) -> Vec<String> {
    let keys: Vec<String> = if is_toml {
        toml::from_str::<toml::value::Table>(text)
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default()
    } else {
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text)
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default()
    };
    let mut out: Vec<String> = Vec::new();
    for k in keys {
        if !KNOWN_KEYS.contains(&k.as_str()) {
            out.push(k);
        }
    }
    out
}

/// 默认配置文件路径：显式 `--config` / `STUB_CONFIG` 优先；否则在配置目录里
/// 找 config.toml（人手写）再找 config.json（程序生成），都没有就返回 .json 路径。
fn default_config_path() -> String {
    let (cfg_dir, _, _, _) = base_dirs();
    for name in ["config.toml", "config.json"] {
        let p = cfg_dir.join(name);
        if p.exists() {
            return p.to_string_lossy().to_string();
        }
    }
    cfg_dir.join("config.json").to_string_lossy().to_string()
}


    /// api-key 会被拼进 `Authorization: Bearer <key>`，所以在这里就把不能进 HTTP 头的东西
/// 拒掉：留着它，故障现场只会是「上游 401」，谁也不会想到是密钥里粘了个空格或全角字符。
/// 顺带把误粘的 `Bearer ` 前缀摘掉（粘贴密钥最常见的错），摘了会说出来，不静默改。
fn normalize_api_key(raw: &str) -> Result<Option<String>> {
    let mut v = raw.trim().to_string();
    if v.is_empty() {
        return Ok(None);
    }
    if v.eq_ignore_ascii_case("bearer") {
        return Err(anyhow!("api-key 只剩一个 \"Bearer\"，没有实际密钥（--api-key 传错了）"));
    }
    let mut stripped_prefix = false;
    if let Some(head) = v.get(..7) {
        if head.eq_ignore_ascii_case("bearer ") {
            v = v[7..].trim().to_string();
            stripped_prefix = true;
        }
    }
    if v.is_empty() {
        return Err(anyhow!("api-key 只剩一个 \"Bearer\"，没有实际密钥（--api-key 传错了）"));
    }
    if v.chars().any(|c| c <= ' ' || c == '\x7f') {
        return Err(anyhow!(
            "api-key 含空格/换行/制表符（会被放进 HTTP 头）：去掉引号、换行再传（当前 {} 字符）",
            v.chars().count()
        ));
    }
    if v.chars().any(|c| (c as u32) > 0x7e) {
        return Err(anyhow!(
            "api-key 含非 ASCII 字符（多半是粘贴时串进来的中文或全角符号）：当前 {} 字符",
            v.chars().count()
        ));
    }
    if stripped_prefix {
        eprintln!("[stubd] 提示：--api-key 里粘了 \"Bearer \" 前缀，已去掉（桩自己会加这个前缀）。");
    }
    if v.chars().count() < 8 {
        eprintln!(
            "[stubd] 提示：api-key 只有 {} 个字符，比常见密钥短得多（本地测试用没问题；上游 401 时先怀疑粘贴短了）。",
            v.chars().count()
        );
    }
    Ok(Some(v))
}

/// 诊断输出里绝不能出现密钥本身：--print-paths 的输出会被原样贴进工单/聊天里。
/// 只说「设了没、多长、从哪儿来的」—— 这三样足够定位「哪一份配置生效」。
pub fn mask_secret(v: &str) -> String {
    if v.is_empty() {
        return "unset".to_string();
    }
    format!("set({} 字符)", v.chars().count())
}

/// 配置文件读不到时的报错。光一个 errno（"Permission denied (os error 13)"）外人几乎
/// 没法下手：不知道是查文件还是查目录 —— 而这两者都得查。实测 `/etc/stubd` 被
/// `umask 077` 建成 0700 root:root 时，文件就算 0640 root:stubd 也读不到，服务只报
/// 「link_secret 未设置或过短」，看起来像安装器没把令牌写进去。
fn config_access_error(path: &str, e: &std::io::Error) -> anyhow::Error {
    // 编码错和权限错是两回事。read_to_string 撞上「记事本 另存为 → 编码: ANSI」存出来的
    // GBK 时，错误是 InvalidData("stream did not contain valid UTF-8")，此时教人
    // chown/chmod 会把人引到完全无关的方向 —— 和 0.1.3 那次把权限问题说成
    // 「link_secret 未设置」是同一类错误信息。BOM 我们已经在下面吃掉，所以这里只剩
    // 「整份文件不是 UTF-8」这一种情形。
    let is_encoding = e.kind() == std::io::ErrorKind::InvalidData
        || e.to_string().to_ascii_lowercase().contains("valid utf-8");
    if is_encoding {
        return anyhow!(
            "读取配置 {path} 失败：这份文件不是 UTF-8（{e}）\n  \
             多半是 Windows 记事本「另存为 → 编码: ANSI」存出来的（中文 Windows 上就是 GBK）。\n  \
             改法：记事本「另存为」时编码选 UTF-8 覆盖回去；带 BOM 没关系（桩会吃掉），\n  \
             但必须是 UTF-8。PowerShell 里则用\n  \
             [IO.File]::WriteAllText($p, $txt, (New-Object System.Text.UTF8Encoding($false)))\n  \
             —— 注意 Windows PowerShell 5.1 的 Set-Content -Encoding UTF8 会带 BOM，GBK 则读不了。\n  \
             确认一句：Get-Content {path} -Encoding UTF8 里中文还是不是中文"
        );
    }
    let dir = std::path::Path::new(path)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".to_string());
    anyhow!(
        "读取配置 {path} 失败: {e}\n  \
         服务模式（systemd / LaunchDaemon 通常以 stubd 账号跑）两样都要放开：\n  \
          文件  chown root:stubd {path} && chmod 640 {path}\n  \
          目录  chown root:stubd {dir} && chmod 750 {dir}\n  \
         目录进不去时文件权限再对也读不到（连 stat 都失败）。确认一句：\n  \
          sudo -u stubd test -r {path} && echo 读得到"
    )
}

impl Config {
    pub fn resolve(cli: &Cli) -> Result<Config> {
        let mut file = FileConfig::default();
        let explicit_config = cli.config.is_some()
            || std::env::var_os("STUB_CONFIG").is_some_and(|v| !v.is_empty());
        let path = cli
            .config
            .clone()
            .or_else(|| env("STUB_CONFIG"))
            .unwrap_or_else(default_config_path);
        // 这里不能拿 exists() 当门：目录不可进入时它也返回 false，于是「读不到配置」
        // 被当成「没有配置」，往下走就变成一句误导性的 link_secret 未设置。
        let loaded = match std::fs::metadata(&path) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if explicit_config {
                    return Err(anyhow!(
                        "配置文件不存在：{path}（--config / STUB_CONFIG 指的路径写错了？\n  \
                         确实没有配置文件就别指它，stubd 会按默认位置找）"
                    ));
                }
                false
            }
            Err(e) => return Err(config_access_error(&path, &e)),
        };
        if loaded {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| config_access_error(&path, &e))?;
            // Windows PowerShell 写出来的 UTF-8 常带 BOM。BOM 不算空白，TOML 会把
            // 它并进第一个键名（报 invalid key），桩起不来且线索很难懂，这里吃掉。
            let text = text
                .strip_prefix('\u{feff}')
                .unwrap_or(&text)
                .to_string();
            // 两种格式都支持：.toml（生产，人手写）与 .json（harness，程序生成）
            let is_toml = path.ends_with(".toml") || !text.trim_start().starts_with('{');
            for k in unknown_keys(&text, is_toml) {
                eprintln!(
                    "[stubd] 警告：{path} 里的键 `{k}` 不被识别，已忽略（拼写？可用键见随包 config.example.toml）"
                );
            }
            file = if is_toml {
                toml::from_str::<FileConfig>(&text)
                    .map_err(|e| anyhow!("解析配置文件 {path} 失败: {e}"))?
            } else {
                serde_json::from_str::<FileConfig>(&text)
                    .map_err(|e| anyhow!("解析配置文件 {path} 失败: {e}"))?
            };
        }

        let pick = |cli_v: Option<&str>, envk: &str, file_v: Option<String>| -> Option<String> {
            cli_v
                .map(|s| s.to_string())
                .or_else(|| env(envk))
                .or(file_v)
                .filter(|v| !v.trim().is_empty())
        };
        // 与 pick 相同优先级，但额外带回来源，供 --print-paths 诊断
        // 「这个 account 到底是命令行给的、环境变量给的、还是配置文件给的」。
        let pick_src = |cli_v: Option<&str>,
                        envks: &[&str],
                        file_v: Option<String>|
         -> (String, &'static str) {
            if let Some(v) = cli_v.filter(|s| !s.trim().is_empty()) {
                return (v.trim().to_string(), "cli");
            }
            for e in envks {
                if let Some(v) = env(e) {
                    return (v, "env");
                }
            }
            if let Some(v) = file_v.filter(|v| !v.trim().is_empty()) {
                return (v.trim().to_string(), "config file");
            }
            (String::new(), "unset")
        };
        let pick_i64 =
            |cli_v: Option<i64>, envk: &str, file_v: Option<i64>| -> Option<i64> {
                cli_v
                    .or_else(|| env(envk).and_then(|v| v.trim().parse().ok()))
                    .or(file_v)
            };

        // 中心侧变量沿用 SATNET_ 前缀（与中心进程同源），但 provider 手写的 STUB_ 也接受：
        // 实测踩坑——同一份配置里 STUB_ENGINE/STUB_NAME 生效而 STUB_LINK_SECRET 被忽略，非常费解。
        let center_url = pick(cli.center.as_deref(), "SATNET_CENTER_URL", file.center_url)
            .or_else(|| env("STUB_CENTER_URL"))
            .unwrap_or_else(|| DEFAULT_CENTER_URL.to_string());
        let link_secret = pick(
            cli.secret.as_deref(),
            "SATNET_LINK_SECRET",
            file.link_secret,
        )
        .or_else(|| env("STUB_LINK_SECRET"))
        .unwrap_or_default();
        if link_secret.len() < 16 {
            return Err(anyhow!(
                "link_secret 未设置或过短（--secret / SATNET_LINK_SECRET / 配置文件），中心会拒绝握手"
            ));
        }
        // 身份不再由桩自己编：中心按 link_secret 认「哪台机器」，按 account 认
        // 「这台机器属于哪个账号」，编号（node_id）归中心。桩只在对接老中心时
        // 才显式带 node_id；正常留空，也不再往状态目录写 node_id 文件（以前即使
        // 配置里写了 id 也会顺手落一个，换目录/换账号跑一次就可能读到别人的 id）。
        let node_id = pick(cli.node_id.as_deref(), "STUB_NODE_ID", file.node_id)
            .unwrap_or_default();
        let (account, account_source) = pick_src(
            cli.account.as_deref(),
            &["STUB_ACCOUNT", "SATNET_ACCOUNT"],
            file.account,
        );
        // 引擎密钥：命令行 > 环境变量 > 配置文件，和其余项走同一条优先级链。
        let (api_key_raw, api_key_source) = pick_src(
            cli.api_key.as_deref(),
            &["STUB_API_KEY", "STUB_ENGINE_API_KEY"],
            file.api_key,
        );
        let api_key = normalize_api_key(&api_key_raw)?.unwrap_or_default();

        let model_alias = {
            let s = pick(
                cli.model_alias.as_deref(),
                "STUB_MODEL_ALIAS",
                file.model_alias,
            )
            .unwrap_or_default();
            s
                .split(',')
                .map(|v| v.trim().to_string())
                .filter(|v| v.contains('='))
                .map(|v| {
                    let mut it = v.splitn(2, '=');
                    (
                        it.next().unwrap_or("").trim().to_string(),
                        it.next().unwrap_or("").trim().to_string(),
                    )
                })
                .filter(|(a, b)| !a.is_empty() && !b.is_empty())
                .collect()
        };

        Ok(Config {
            config_path: path,
            center_url,
            link_secret,
            account,
            account_source,
            node_id,
            // 展示名默认留空：桩不编名字，中心也不兜底组名（历史上中心写过「账号 · 设备」）。
            // 没名字的档案在新中心按 node_id 显示；已登记的档案之后补一次 --name 就会被补上
            // （中心只给「还没有名字」的档案补名，不改已有名字），不用重装、不换 link_secret。
            // （以前默认 local-gpu，会让中心里一排机器都叫 local-gpu，分不清是谁的哪台）。
            name: pick(cli.name.as_deref(), "STUB_NAME", file.name)
                .unwrap_or_default(),
            engine: pick(cli.engine.as_deref(), "STUB_ENGINE", file.engine)
                .unwrap_or_else(|| "auto".to_string()),
            api_key,
            api_key_source,
            engine_base: pick(
                cli.engine_base.as_deref(),
                "STUB_ENGINE_BASE_URL",
                file.engine_base,
            )
            .unwrap_or_else(|| "http://127.0.0.1:11434".to_string()),
            max_concurrency: cli
                .max_concurrency
                .or_else(|| env("STUB_MAX_CONCURRENCY").and_then(|v| v.parse().ok()))
                .or(file.max_concurrency)
                .unwrap_or(2),
            body_chunk_bytes: env("STUB_BODY_CHUNK_BYTES")
                .and_then(|v| v.parse().ok())
                .or(file.body_chunk_bytes)
                .unwrap_or(32 * 1024),
            ledger_path: env("STUB_LEDGER_PATH")
                .or(file.ledger_path)
                .unwrap_or_else(|| state_dir().join("ledger.jsonl").to_string_lossy().to_string()),
            advertise_interval_secs: env("STUB_ADVERTISE_INTERVAL")
                .and_then(|v| v.parse().ok())
                .or(file.advertise_interval_secs)
                .unwrap_or(15),
            model_allow: split_list(
                &pick(cli.model_allow.as_deref(), "STUB_MODEL_ALLOW", file.model_allow)
                    .unwrap_or_default(),
            ),
            // 供给目录 = 引擎自己列出的模型，默认全部广播（含云端代跑、闭源、
            // 订阅转 API）。平台不判断「是否本地算力」——那是定价/SLA/质量信号的职责。
            model_deny: split_list(
                &pick(cli.model_deny.as_deref(), "STUB_MODEL_DENY", file.model_deny)
                    .unwrap_or_default(),
            ),
            model_alias,
            engine_timeout_ms: cli
                .engine_timeout_ms
                .or_else(|| env("STUB_ENGINE_TIMEOUT_MS").and_then(|v| v.parse().ok()))
                .or(file.engine_timeout_ms)
                .unwrap_or(90_000),

            group: pick(cli.group.as_deref(), "STUB_GROUP", file.group).unwrap_or_default(),
            weight: pick_i64(cli.weight, "STUB_WEIGHT", file.weight).unwrap_or(0),
            priority: pick_i64(cli.priority, "STUB_PRIORITY", file.priority).unwrap_or(0),
            tags: pick(cli.tags.as_deref(), "STUB_TAGS", file.tags)
                .unwrap_or_else(|| "satnet".to_string()),
            device: pick(cli.device.as_deref(), "STUB_DEVICE", file.device).unwrap_or_default(),
            vram_mb: pick_i64(cli.vram_mb, "STUB_VRAM_MB", file.vram_mb).unwrap_or(0),

            cold_start_ms: pick_i64(cli.cold_start_ms, "STUB_COLD_START_MS", file.cold_start_ms)
                .unwrap_or(0),
            sla_ttft_ms: pick_i64(cli.sla_ttft_ms, "STUB_SLA_TTFT_MS", file.sla_ttft_ms)
                .unwrap_or(0),
        })
    }

    /// 引擎报告模型不在显存里时该广播的冷启动预算。
    pub fn cold_budget(&self) -> i64 {
        if self.cold_start_ms > 0 {
            self.cold_start_ms
        } else {
            DEFAULT_COLD_START_MS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::base_dirs_from;
    use std::collections::HashMap;

    fn lookup(m: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = m
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn linux_uses_xdg_then_home() {
        let (cfg, state, src, fb) = base_dirs_from(
            "linux",
            &lookup(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "/xdg/cfg")]),
        );
        assert_eq!(cfg, std::path::PathBuf::from("/xdg/cfg/stubd"));
        assert_eq!(state, std::path::PathBuf::from("/home/u/.local/share/stubd"));
        assert_eq!(src, "XDG");
        assert!(!fb);

        let (cfg, state, src, fb) = base_dirs_from("linux", &lookup(&[("HOME", "/home/u")]));
        assert_eq!(cfg, std::path::PathBuf::from("/home/u/.config/stubd"));
        assert_eq!(state, std::path::PathBuf::from("/home/u/.local/share/stubd"));
        assert_eq!(src, "HOME");
        assert!(!fb);
    }

    #[test]
    fn windows_prefers_appdata_over_home() {
        // Windows 服务/计划任务里常见：HOME 缺失，只有 APPDATA/LOCALAPPDATA。
        let (cfg, state, src, fb) = base_dirs_from(
            "windows",
            &lookup(&[("APPDATA", r"C:\Users\u\AppData\Roaming"), ("LOCALAPPDATA", r"C:\Users\u\AppData\Local")]),
        );
        assert_eq!(cfg, std::path::PathBuf::from(r"C:\Users\u\AppData\Roaming").join("stubd"));
        assert_eq!(state, std::path::PathBuf::from(r"C:\Users\u\AppData\Local").join("stubd"));
        assert_eq!(src, "APPDATA/LOCALAPPDATA");
        assert!(!fb);
    }

    #[test]
    fn windows_falls_back_to_userprofile_not_cwd() {
        let (cfg, state, src, fb) = base_dirs_from("windows", &lookup(&[("USERPROFILE", r"C:\Users\u")]));
        assert_eq!(
            cfg,
            std::path::PathBuf::from(r"C:\Users\u").join("AppData").join("Roaming").join("stubd")
        );
        assert_eq!(
            state,
            std::path::PathBuf::from(r"C:\Users\u").join("AppData").join("Local").join("stubd")
        );
        assert_eq!(src, "USERPROFILE");
        assert!(!fb);
    }

    #[test]
    fn missing_everything_reports_fallback_instead_of_silently_using_cwd() {
        // 身份落到 CWD = 换目录运行就变成另一台节点（渠道与账本被切开）。
        let (cfg, state, src, fb) = base_dirs_from("linux", &lookup(&[]));
        assert_eq!(cfg, std::path::PathBuf::from("stubd-config"));
        assert_eq!(state, std::path::PathBuf::from("stubd-state"));
        assert_eq!(src, "cwd");
        assert!(fb);

        let (_, _, _, fb) = base_dirs_from("windows", &lookup(&[]));
        assert!(fb);
    }

    #[test]
    fn service_can_pin_identity_dirs_so_identity_does_not_follow_the_account() {
        // 计划任务/systemd 换运行账号（当前用户 → SYSTEM）时，node_id 不能跟着
        // 账号搬到另一个 AppData：那会让中心把同一个节点当成新节点。
        let (cfg, state, src, fb) = base_dirs_from(
            "windows",
            &lookup(&[
                ("USERPROFILE", r"C:\Users\u"),
                ("STUB_CONFIG_DIR", r"C:\ProgramData\satnet"),
                ("STUB_STATE_DIR", r"C:\ProgramData\satnet\state"),
            ]),
        );
        assert_eq!(cfg, std::path::PathBuf::from(r"C:\ProgramData\satnet"));
        assert_eq!(
            state,
            std::path::PathBuf::from(r"C:\ProgramData\satnet\state")
        );
        assert_eq!(src, "STUB_CONFIG_DIR/STUB_STATE_DIR");
        assert!(!fb);

        // 只钉 state：config 仍然走平台约定
        let (cfg2, state2, src2, fb2) = base_dirs_from(
            "linux",
            &lookup(&[("HOME", "/home/u"), ("STUB_STATE_DIR", "/var/lib/stubd")]),
        );
        assert_eq!(cfg2, std::path::PathBuf::from("/home/u/.config/stubd"));
        assert_eq!(state2, std::path::PathBuf::from("/var/lib/stubd"));
        assert_eq!(src2, "STUB_CONFIG_DIR/STUB_STATE_DIR");
        assert!(!fb2);
    }

    #[test]
    fn typoed_config_keys_are_named_instead_of_silently_ignored() {
        let u = super::unknown_keys(
            "center_url=\"ws://x\"\nlink_token=\"abc\"\nmax_concurency=4\n",
            true,
        );
        assert_eq!(u, vec!["link_token".to_string(), "max_concurency".to_string()]);
        assert!(super::unknown_keys("center_url=\"ws://x\"\nlink_secret=\"s\"\n", true).is_empty());
    }

    /// 随包的示例配置必须能被解析、且只用认识的键 —— 文档与代码不能漂移。
    #[test]
    fn shipped_example_config_is_valid() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging/config.example.toml");
        let text = std::fs::read_to_string(path).expect("示例配置必须随仓库存在");
        let unknown = super::unknown_keys(&text, true);
        assert!(unknown.is_empty(), "示例配置里有不认识的键: {unknown:?}");
        let fc: super::FileConfig = toml::from_str(&text).expect("示例配置必须能解析");
        // 示例故意不写 center_url：中心地址由二进制里烘的出厂默认决定，
        // 首页安装命令因此可以省掉 --center。写死一个示例域名反而会误导。
        assert!(
            fc.center_url.is_none(),
            "示例配置不该写死中心地址，应以包内烘的默认值为准"
        );
        assert!(
            super::DEFAULT_CENTER_URL.starts_with("wss://"),
            "出厂默认中心必须是 wss://，got {}",
            super::DEFAULT_CENTER_URL
        );
        assert!(fc.engine_base.as_deref().unwrap_or("").starts_with("http://"));
        assert_eq!(
            fc.account.as_deref().unwrap_or(""),
            "你的中心用户名",
            "示例配置必须把 account 摆在明面上：它决定收益进哪个账号"
        );
    }

    /// 不传 --center 时用出厂默认中心。首页安装命令省掉 --center 靠的就是这条路径，
    /// 这里回归了会变成「所有新装的桩连错中心」，所以钉住。
    #[test]
    fn center_falls_back_to_the_baked_in_default() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-center-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(&file, "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\n")
            .expect("写临时配置");

        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::Config::resolve(&cli).expect("只给 link_secret 也该能解析出配置");
        assert_eq!(cfg.center_url, super::DEFAULT_CENTER_URL);

        // 显式 --center 必须压过默认值（自建中心的唯一出路）。
        let cli2 = super::Cli::parse_from([
            "stubd",
            "--config",
            file.to_str().unwrap(),
            "--center",
            "ws://127.0.0.1:3002/satnet/tunnel",
        ]);
        let cfg2 = super::Config::resolve(&cli2).expect("带 --center 应能解析");
        assert_eq!(cfg2.center_url, "ws://127.0.0.1:3002/satnet/tunnel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 装成服务时最容易踩的是「配置读不到」，而它过去会被当成「没有配置」：
    /// 实测 /etc/stubd 是 0700 root:root（install.sh 开头 umask 077 建出来的）时，
    /// User=stubd 的桩报的是「link_secret 未设置或过短」，怎么看都像安装器没写令牌。
    /// 现在两种情况都必须说清是谁的锅：路径不存在 / 读不了。
    #[test]
    fn explicit_missing_config_is_an_error_instead_of_silent_defaults() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-ghost-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let ghost = dir.join("nope.toml");
        let cli = super::Cli::parse_from(["stubd", "--config", ghost.to_str().unwrap()]);
        let err = super::Config::resolve(&cli).expect_err("--config 指到不存在的文件要报错");
        assert!(
            err.to_string().contains("配置文件不存在"),
            "报错要直说路径不存在：{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_config_says_its_a_permission_problem_not_a_missing_secret() {
        use clap::Parser;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("stubd-perm-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\n",
        )
        .expect("写临时配置");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
        if std::fs::File::open(&dir).is_ok() {
            // root 无视权限位，这台机器上这条断言没意义（CI 常以 root 跑）。
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let err = super::Config::resolve(&cli).expect_err("目录进不去时必须报错");
        let msg = err.to_string();
        assert!(msg.contains("读取配置"), "报错得说是读配置失败：{msg}");
        assert!(msg.contains("chmod 750"), "报错得给出目录的修法：{msg}");
        assert!(!msg.contains("link_secret"), "别把权限问题说成令牌问题：{msg}");

        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gbk_config_says_encoding_not_permission() {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("stubd-gbk-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("config.toml");
        // 「多卡」的 GBK 字节（0xB6E0 0xBFA8）：不是合法 UTF-8 —— 记事本另存为 ANSI 就这样
        std::fs::write(&file, [0x61u8, 0x3d, 0x22, 0xb6, 0xe0, 0xbf, 0xa8, 0x22, 0x0a]).expect("写 GBK 配置");
        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let err = super::Config::resolve(&cli).expect_err("非法 UTF-8 必须报错，不能当没配置");
        let msg = err.to_string();
        assert!(msg.contains("UTF-8"), "得说清是编码问题：{msg}");
        assert!(!msg.contains("chown"), "编码错不该教人改权限：{msg}");
        assert!(!msg.contains("chmod"), "编码错不该教人改权限：{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_is_the_identity_field_and_node_id_still_parses() {
        let fc: super::FileConfig =
            toml::from_str("account = \"prov1\"\nnode_id = \"node-legacy\"\n")
                .expect("account 与兼容 node_id 必须都能解析");
        assert_eq!(fc.account.as_deref(), Some("prov1"));
        assert_eq!(fc.node_id.as_deref(), Some("node-legacy"));

        // 只有 node_id 的老配置也必须能读（对接老中心时仍可用）
        let old: super::FileConfig =
            toml::from_str("node_id = \"node-legacy\"\n").expect("老配置必须仍可解析");
        assert_eq!(old.account, None);
    }

    /// 引擎密钥的三处来源必须按「命令行 > 环境变量 > 配置文件」覆盖，
    /// 且诊断输出里不能出现值本身（--print-paths 会被贴进工单）。
    #[test]
    fn engine_api_key_follows_the_same_precedence_chain_and_never_prints_itself() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-apikey-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\napi_key = \"sk-from-file\"\n",
        )
        .expect("写临时配置");

        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::Config::resolve(&cli).expect("配置文件里的 api_key 应生效");
        assert_eq!(cfg.api_key, "sk-from-file");
        assert_eq!(cfg.api_key_source, "config file");
        assert_eq!(super::mask_secret(&cfg.api_key), "set(12 字符)");
        assert!(
            !super::mask_secret(&cfg.api_key).contains("sk-from-file"),
            "mask_secret 泄了值本身"
        );

        let cli2 = super::Cli::parse_from([
            "stubd",
            "--config",
            file.to_str().unwrap(),
            "--api-key",
            "sk-from-cli",
        ]);
        let cfg2 = super::Config::resolve(&cli2).expect("--api-key 应能解析");
        assert_eq!(cfg2.api_key, "sk-from-cli", "命令行必须压过配置文件");
        assert_eq!(cfg2.api_key_source, "cli");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 粘贴密钥最常见的两种错：把 "Bearer " 一起粘进来、串进空格或全角字符。
    /// 前者纠正并说出来，后者直接启动失败 —— 留着它们，现场只会是上游 401。
    #[test]
    fn engine_api_key_is_normalized_or_refused_at_startup() {
        let ok = super::normalize_api_key("Bearer  sk-abc12345 ").expect("摘前缀不该报错");
        assert_eq!(ok.as_deref(), Some("sk-abc12345"));

        for bad in ["sk abc", "sk-密钥", "sk-abc\ndef"] {
            assert!(
                super::normalize_api_key(bad).is_err(),
                "这种值不该进 HTTP 头：{bad:?}"
            );
        }
        assert!(super::normalize_api_key("Bearer ").is_err(), "只剩 Bearer 也算传错了");
        assert!(super::normalize_api_key("").unwrap().is_none(), "空 = 不配");
    }

    #[test]
    fn blank_env_values_do_not_count_as_set() {
        let (_, _, src, fb) =
            base_dirs_from("windows", &lookup(&[("APPDATA", "  "), ("USERPROFILE", " ")]));
        assert_eq!(src, "cwd");
        assert!(fb);
    }

    /// 装包/排障的人只会去读 --help。帮助里必须自己讲清楚：配置文件按什么顺序找、
    /// 装成服务时被钉在哪、环境变量叫什么名 —— 别让这些只存在于源码注释里。
    #[test]
    fn long_help_把配置查找顺序与环境变量名讲全() {
        use super::Cli;
        use clap::CommandFactory;
        let help = Cli::command().render_long_help().to_string();
        for needle in [
            "STUB_CONFIG",
            "STUB_CONFIG_DIR",
            "STUB_STATE_DIR",
            "STUB_LINK_SECRET",
            "STUB_ACCOUNT",
            "STUB_ENGINE_BASE_URL",
            "STUB_API_KEY",
            "SATNET_LINK_SECRET",
            "/etc/stubd/config.toml",
            "%ProgramData%\\satnet\\config.toml",
            "--print-paths",
        ] {
            assert!(help.contains(needle), "帮助里缺 {needle}：\n{help}");
        }
    }
}
