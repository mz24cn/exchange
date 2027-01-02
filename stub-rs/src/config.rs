use anyhow::{anyhow, Result};
use clap::Parser;
use serde::Deserialize;
use std::collections::BTreeMap;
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
    /// 供应者账号名（中心里的用户名）：**已废弃**，中心不再据此决定这台机器的归属。
    /// 留着只是为了旧安装脚本不炸；它现在只用于 --print-paths 诊断显示。
    /// 归属改由 `--setup-key`（你在中心 web 上的 API 密钥）在装机时决定。
    #[arg(long)]
    pub account: Option<String>,
    /// 装机凭据：你在中心 web 上那枚 **API 密钥**（`sk-...`），不是账号名，也不是引擎 key。
    /// 它只干一件事：换一次 link_secret 建档。换到之后权利和义务都落在 link_secret 上，
    /// 所以**用后即焚**——不写进配置文件、不进日志、不进 --print-paths、不进 hello 之外的帧。
    /// 多台机器 = 多换一次：每台装机时各自出示一次。
    #[arg(long)]
    pub setup_key: Option<String>,
    /// 只登记不服务：拿 `--setup-key` + link_secret 到中心建档，打印 node_id 后退出。
    /// 桩装机时既没有卫星名单也没有隧道，只能直连中心走这一步。
    #[arg(long)]
    pub enroll: bool,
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

    // ---- 中心签名的卫星目录（satdir/1，需求 2）----
    /// 信任的目录签名公钥：`kid=base64url(Ed25519 公钥)`，多把用逗号分隔。
    /// 不填 = 不消费目录，桩只连 --center 那一个地址。填了才去中心取目录并按目录选卫星，
    /// 而「填了」意味着这份目录必须验得过 —— 没有「先连上再说」这条路。
    #[arg(long)]
    pub dir_trust_keys: Option<String>,
    /// 目录本地缓存路径（中心不可达时按 exp+宽限继续用，需求 6 的「缓存后持续连接」）。
    /// 启用目录时必填，且必须是绝对路径：缓存放当前目录等于换个目录跑就变成另一台节点。
    #[arg(long)]
    pub dir_cache: Option<String>,
    /// 取目录用的中心 HTTP(S) 地址。默认从 --center 推（wss→https / ws→http，去掉隧道路径）。
    #[arg(long)]
    pub dir_center_base: Option<String>,
    /// 目录过期后的宽限秒数（默认 300）：中心不可达时旧目录还能用这么久，过了就当不认识现在的网络。
    #[arg(long)]
    pub dir_stale_grace_secs: Option<i64>,
    /// 目录刷新周期秒数（默认 300，最小 10）。
    #[arg(long)]
    pub dir_refresh_secs: Option<u64>,

    // ---- 本机直连入口（需求 1）----
    /// 本机消费入口监听地址，默认 `127.0.0.1:19191`（需求 9：对外端口就是 19191）。
    /// 测试/多实例用 `--local-listen 127.0.0.1:19401` 覆盖，**默认值不变**。
    #[arg(long)]
    pub local_listen: Option<String>,
    /// 本机入口的 TLS 证书（PEM，含 SAN）。没配就用 `<状态目录>/local-tls/leaf.crt`；
    /// 两处都没有 = 这个口按**明文 HTTP** 起（只允许绑环回），日志里给出长期证书的签发命令。
    /// 反过来：配了证书这个口就只走 TLS，不再接受明文 —— 没有"两种都收"的模式。
    #[arg(long)]
    pub local_cert: Option<String>,
    /// 本机入口的 TLS 私钥（PEM/PKCS#8，权限 0600）。
    #[arg(long)]
    pub local_key: Option<String>,
    /// 本机入口访问令牌所在的**环境变量名**（默认 `STUB_LOCAL_TOKEN`）。
    /// 绑定到非回环地址时必须有令牌，否则启动失败——这一条不做「先开着再说」。
    #[arg(long)]
    pub local_token_env: Option<String>,
    /// 显式关闭本机直连入口（只想当纯供给节点时用）。
    #[arg(long)]
    pub no_local: bool,
    /// 本机证书到期预警天数（默认 30）：剩余寿命低于这个值就在启动日志里点名。
    #[arg(long)]
    pub local_warn_days: Option<i64>,
    /// 同时挂几条卫星隧道（需求 2；默认 3，上限 8）。1 = 退回「只连一台」的旧行为。
    #[arg(long)]
    pub sat_max_connections: Option<usize>,
    /// 额外信任根（PEM bundle）：追加在 webpki 公共根**和内置卫星 CA** 之后，用来连自建
    /// 内网 CA 签的引擎/中心。只追加、不替换、不放宽：仍然完整验链 + 验主机名，桩这边没有
    /// 任何「跳过校验」开关。接卫星**不需要**配它：平台 CA 已随二进制内置（`--print-paths`
    /// 会打印其 sha256，用来确认这台机器上的桩带的是哪份信任根）。
    #[arg(long)]
    pub ca_file: Option<String>,
    /// **消费侧中继**：本机入口要不要替本机应用去卫星下单。
    /// `off`（默认）| `auto`（目录里的卫星轮转）| `<sat_id>`（只认那台）| `https://host:19191`（写死）。
    /// 与隧道是相反的方向：隧道是卫星把单子推进来，中继是桩拿用户的 key 去卫星下单。
    #[arg(long)]
    pub relay: Option<String>,
    /// 消费凭据所在的**环境变量名**（默认 `SATNET_API_KEY`）。里面放的是**中心发的 apikey**
    /// （中心令牌页那张 key；卫星侧 satcred/1 按 SHA-256 摘要认它），不是 link_secret、不是引擎 key。
    /// 值不落配置文件：配置会被面板读、会进备份。
    #[arg(long)]
    pub relay_token_env: Option<String>,
    /// 卫星回 404/408/429/5xx 时是否退回本地引擎（默认 auto = 退）。
    /// 401/403/400/413/422 **永不退**：把「你没被授权」洗成「本机跑通了」是最难查的一类故障。
    #[arg(long)]
    pub relay_fallback: Option<String>,
    /// 一单中继的硬上限（ms，含首字节等待），默认 300000。超时由桩掐掉，但这一单可能已经在
    /// 卫星侧产生用量 —— 结算以卫星/中心的用量行为准。
    #[arg(long)]
    pub relay_timeout_ms: Option<u64>,
    /// 打印目录状态（信任哪些 kid、缓存里的 epoch 水位、当前选路顺序）后退出：
    /// 不连中心、不起引擎 —— 「卫星名单一条都拿不到」的时候先跑这个。
    #[arg(long)]
    pub print_dir: bool,

    #[arg(long)]
    pub self_check: bool,
    /// 打印版本、解析出的配置/状态目录与节点身份来源后退出（安装/升级自检用）
    #[arg(long)]
    pub print_paths: bool,
    /// 打印解析出来的渠道列表与撞名裁决后退出：离线执行，不连中心、不读显存、不起引擎。
    /// 配置起不来的时候它也能跑——「桩连不上中心」八成是配置问题，这个开关就是给那时用的。
    /// `--print-engines` 是旧名，仍接受但会先说一声它已改名。
    #[arg(long = "print-channels", alias = "print-engines")]
    pub print_channels: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct FileConfig {
    pub center_url: Option<String>,
    /// 是否还把**中心**当一条隧道拨（0.1.23 起默认 `off`）。
    ///
    /// 关掉之后 `center_url` 只剩三件事：登记（POST /satnet/enroll）、取卫星名单
    /// （GET /satnet/directory）、取引导公钥（GET /satnet/directory/keys）。推理只有
    /// 卫星这一条路（名单里的 `wss://…:19191/satnet/tunnel`）。
    ///
    /// 写 `on` 只该出现在两种地方：自建中心（中心自己也开 /satnet/tunnel）、本机联调
    /// （`ws://127.0.0.1:3000/satnet/tunnel`）。公开中心已把直连关掉，留着只会每轮
    /// 换一次 503，把「已接入哪颗卫星」这行盖掉。
    pub center_tunnel: Option<String>,
    pub link_secret: Option<String>,
    /// 已废弃：见 Cli.account。中心不再据此定归属；留着只为读旧配置不报「未知键」。
    pub account: Option<String>,
    /// 装机凭据（中心 web 上的 API 密钥）。**约定是不落盘**：只从 `--setup-key` /
    /// `SATNET_SETUP_KEY` 进来，安装器拿它换一次档案就完。这个字段留着是为向后兼容 ——
    /// 0.1.35 及以前的安装器把它写进过配置，桩读到就照旧登记，并在登记成功后
    /// （`strip_setup_key_from_config`）或启动发现已建档时（`drop_leftover_setup_key`）删掉。
    pub setup_key: Option<String>,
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
    // 中心签名目录（satdir/1）。空 = 不消费目录。
    pub dir_trust_keys: Option<String>,
    pub dir_cache: Option<String>,
    pub dir_center_base: Option<String>,
    pub dir_stale_grace_secs: Option<i64>,
    pub dir_refresh_secs: Option<u64>,
    pub local_listen: Option<String>,
    pub local_cert: Option<String>,
    pub local_key: Option<String>,
    pub local_token_env: Option<String>,
    pub local_warn_days: Option<i64>,
    pub sat_max_connections: Option<usize>,
    /// 中心/卫星能不能让**这台桩自己升级自己**（2027-01-01 spec）。默认 on：
    /// 动手之前桩会拿自己的 link_secret 回中心核销一次性令牌，归属由中心判、
    /// 由本机证 —— 关掉它只是让这条隧道对 `update` 帧装聋，不影响推理与登记。
    pub allow_self_update: Option<String>,
    /// 装好之后是否自己安排重启。默认 on。关掉 = 只把新版本落到**同一个路径**，
    /// 重启由人（或 systemd/cron 那类监管器）来做 —— 有些机器希望换版本挑在闲时。
    pub self_update_restart: Option<String>,
    pub ca_file: Option<String>,
    pub relay: Option<String>,
    pub relay_token_env: Option<String>,
    pub relay_fallback: Option<String>,
    pub relay_timeout_ms: Option<u64>,
    /// 多渠道：`[[channels]]` 表数组，一段 = 一个渠道 = 一路上游。
    /// 「一个桩出几个渠道」的正解就是写它。**旧的 `[[engines]]` 已经删掉**：写到它就停下，
    /// 把那几段**原样改名**成 `[[channels]]`（字段一模一样）即可。
    /// 身份仍只有本桩那一枚 `link_secret`：渠道靠 `id` 标签在请求帧上区分，不靠身份。
    #[serde(default)]
    pub channels: Vec<ChannelFile>,
}

/// `[[channels]]` 段里的引擎部分：一路引擎 = 一个 base + 自己的密钥/超时/闸/名单/披露。
/// 全是 Option：没写的继承节点级（见 resolve 里的合并），只有密钥与硬件两项除外。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct EngineFile {
    /// 这一路的名字，只用于日志与报错点名。省了按顺序给 e1/e2……
    pub id: Option<String>,
    /// auto | ollama | openai（与节点级 `engine` 同义）
    pub kind: Option<String>,
    /// `http://127.0.0.1:11434` 或 `https://api.vendor.example/v1`
    pub base: Option<String>,
    /// 只用于这一路的出站 `Authorization`。**不继承节点级 `api_key`**（原因见 EngineSpec 注释）
    pub api_key: Option<String>,
    /// 密钥别写进文件：这一行只写**变量名**，桩按变量名去自己的进程环境里取值。
    /// 变量名不满足 `[A-Za-z_][A-Za-z0-9_]*` 时这一路不带密钥并点名警告。
    #[serde(default)]
    pub api_key_env: Option<String>,
    pub timeout_ms: Option<u64>,
    /// 这一路自己的闸（第三方常有并发/RPM 限制）；省了用节点级 `max_concurrency`
    pub max_concurrency: Option<usize>,
    /// 对外名加的前缀（如 `vendor/`）；非空时自动补尾斜杠
    pub prefix: Option<String>,
    /// 这一路的硬件标注。省了：只有第一路继承节点级 `device`/`vram_mb`，其余留空
    pub device: Option<String>,
    pub vram_mb: Option<i64>,
    pub cold_start_ms: Option<i64>,
    pub sla_ttft_ms: Option<i64>,
    pub model_allow: Option<String>,
    pub model_deny: Option<String>,
    /// 两种写法都收：字符串版（与节点级那个标量同格式，`"a=b,c=d"`）和 TOML 表版
    /// （`model_alias = { "gpt-4o-mini" = "vendor-4o-mini" }`）。只收字符串时，写成表的
    /// 用户会拿到一句 `invalid type: map, expected a string`——而「别名写成表」恰恰最自然。
    #[serde(default)]
    pub model_alias: Option<AliasField>,
}

/// `[[channels]]` 里的一段：**一段 = 一路上游 = 一个中心渠道**。
///
/// **这一段不带身份。** `link_secret` 认的是**桩**（这台机器 / 这条隧道），不是渠道：
/// 一台桩一份身份、N 路上游，中心那边是**一条节点档案挂 N 条渠道**；卫星把渠道标签附在
/// 请求帧上推下来，桩按标签挑引擎。想要两份身份就起两个桩进程（两份 config、两个数据目录）
/// —— 那才是「两台机器」的形状，而不是给渠道发密钥。
///
/// 引擎字段与 `[[channels]]` 段同格（`flatten` 直接复用）；`id` 省略时按声明序补 `e1`/`e2`…，
/// 这个 id 就是渠道标签，中心会原样带回请求帧，**同一台桩上别写重**。`name` 只是中心侧展示名。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ChannelFile {
    /// 这一路的引擎（kind/base/api_key/timeout_ms/max_concurrency/名单/披露，全同格）
    #[serde(flatten)]
    pub engine: EngineFile,
    /// 这一路上报给中心的名字（拿它建渠道展示名）。省略 = `<桩名>#<渠道 id>`；
    /// 桩本身没起名就留空，让中心编号。
    #[serde(default)]
    pub name: Option<String>,
}

/// `model_alias` 的两种形状：`untagged` 按哪个匹配得上自动选，所以 `"a=b"` 与
/// `{ "a" = "b" }` 都进得来，报出来的错也只跟这两类形状有关。
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AliasField {
    Str(String),
    Map(BTreeMap<String, String>),
}

/// 两种形状统一成 `[(原名, 对外名)]`。TOML 的表保证 key 不重复且已排序（`BTreeMap`）；
/// 字符串那种保留写的顺序，同名条目后写的覆盖先写的。
fn alias_pairs(field: &Option<AliasField>) -> Vec<(String, String)> {
    match field.as_ref() {
        None => Vec::new(),
        Some(AliasField::Str(v)) => parse_alias_list(v),
        Some(AliasField::Map(m)) => m
            .iter()
            .filter_map(|(from, to)| {
                let (f, t) = (from.trim(), to.trim());
                (!f.is_empty() && !t.is_empty()).then(|| (f.to_string(), t.to_string()))
            })
            .collect(),
    }
}

/// 解析完、继承完、清洗完的一路引擎。`Config::engines` 按配置文件里的声明顺序排，
/// 那个顺序就是撞名裁决的先后（文档 09 §6）：必须稳定，不能随引擎重启快慢变。
#[derive(Clone, Debug, Default)]
pub struct EngineSpec {
    pub id: String,
    /// auto 在运行期由 `Engine::detect` 换成 ollama/openai，配置层不猜
    pub kind: String,
    pub base: String,
    pub api_key: String,
    pub api_key_source: &'static str,
    /// `api_key_env` 写的那个**变量名**（不是值）。名字可以随便打日志，值不行。
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub max_concurrency: usize,
    pub prefix: String,
    pub device: String,
    pub vram_mb: i64,
    pub cold_start_ms: i64,
    pub sla_ttft_ms: i64,
    pub model_allow: Vec<String>,
    pub model_deny: Vec<String>,
    pub model_alias: Vec<(String, String)>,
    /// 这一路是不是「老键合成的那一路」——决定 hello 帧顶层的 engine/engine_base 取谁
    pub from_legacy_keys: bool,
}

impl EngineSpec {
    /// 给人看的一行（**绝不打密钥**，只说有没有配）。
    pub fn describe(&self) -> String {
        // 密钥只说「有没有、从哪来」：api_key_env 要把**变量名**打出来，否则排查的人只看到
        // `key=set` 却不知道该去哪个 unit 里找那个变量；值本身永远不出现在这一行。
        let key = match (self.api_key.is_empty(), self.api_key_env.is_empty()) {
            (false, false) => format!("set(env={})", self.api_key_env),
            (false, true) => "set".to_string(),
            (true, false) => format!("unset(env={} 没设上)", self.api_key_env),
            (true, true) => "unset".to_string(),
        };
        let mut s = format!(
            "id={} kind={} base={} key={} timeout_ms={} max_concurrency={} prefix={}",
            self.id,
            self.kind,
            self.base,
            key,
            self.timeout_ms,
            self.max_concurrency,
            if self.prefix.is_empty() {
                "-"
            } else {
                self.prefix.as_str()
            },
        );
        // 硬件标注打出来才有用：一眼能看出哪一路是本地卡、哪一路是云 API
        if !self.device.is_empty() {
            s.push_str(&format!(" device={}", self.device));
        }
        if self.vram_mb > 0 {
            s.push_str(&format!(" vram_mb={}", self.vram_mb));
        }
        if self.from_legacy_keys {
            // 老键合成那一路的标记：老键与列表并存时，这行就是「哪一路排在最前」的答案
            s.push_str(" (来自老键 engine/engine_base)");
        }
        if !self.model_allow.is_empty() {
            s.push_str(&format!(" allow={}", self.model_allow.join(",")));
        }
        if !self.model_deny.is_empty() {
            s.push_str(&format!(" deny={}", self.model_deny.join(",")));
        }
        s
    }
}

/// 解析完、继承完的一个渠道。`Config::channels` 按配置文件里的声明顺序排，**渠道之间平等**：
/// 没有「主渠道」这一级。名字叫 `default` 的那一路（顶层 `engine/engine_base` 老键合成的就是它，
/// 只有一段时它就是今天绝大多数装法的唯一那路）沿用顶层 `name` 与台账基路径 —— 那是升级前后
/// 不换档案名、不换流水文件的续身，不是层级。
///
/// **这里没有身份字段**：`link_secret` 认的是桩（这台机器 / 这条隧道），一台桩一份。
/// 中心那边是一条节点档案挂 N 条渠道，渠道靠 `id` 这个标签在请求帧上对上号。
#[derive(Clone, Debug)]
pub struct ChannelSpec {
    /// 渠道标签：日志、台账文件名，以及（卫星带上渠道后）请求帧里那个 `channel` 字段
    pub id: String,
    /// 上报给中心的名字（中心拿它建渠道展示名）。空 = 让中心编号。
    pub name: String,
    /// 这一路的上游。一渠道一上游：并发闸按 scope（kind+base）记账，天然各管各的。
    pub engine: EngineSpec,
}

/// 哪一路占用**旧台账基路径**（`ledger_path` 原值，不带渠道中缀）。`ids` 是配置里的声明顺序。
///
/// 顺序是硬要求：**名字叫 `default` 的那一路优先占用**（顶层 `engine/engine_base` 旧键
/// 合成出来的就是它，老机器的历史流水一直在基路径上）；没有 `default` 时才退回第一段
/// —— 那是 0.1.25 之前「只有一段」时代的落点，不搬文件，升级后历史流水仍接得上。
/// 两条都写基文件会交错（`Sessions::ledger` 是 append 写），所以这个归属必须唯一。
fn legacy_ledger_owner<'a>(ids: &[&'a str]) -> Option<&'a str> {
    if let Some(id) = ids.iter().copied().find(|id| *id == "default") {
        return Some(id);
    }
    ids.first().copied()
}

impl Config {
    /// 这一路的桩侧台账落在哪（规矩见 `channel_ledger_path`）。
    ///
    /// **渠道之间平等**：占用基路径的不是「主渠道」，而是名字叫 `default` 的那一路；
    /// 配置里没有 `default` 时才是第一段（0.1.25 之前只有一路时的落点，不搬文件）。
    pub fn ledger_path_for(&self, ch: &ChannelSpec) -> String {
        let ids: Vec<&str> = self.channels.iter().map(|c| c.id.as_str()).collect();
        let owns_base = matches!(legacy_ledger_owner(&ids), Some(id) if id == ch.id);
        channel_ledger_path(&self.ledger_path, &ch.id, owns_base)
    }

    /// 这台桩是不是「按渠道写」的配置（`[[channels]]` 段）。它决定上报帧带不带 `channel`
    /// 标签：带标签 = 卫星会把这一单的渠道原样送回请求帧，桩按标签挑引擎；
    /// 不带 = 顶层老键那一路，线上绝大多数机器就该看不出差别。
    pub fn labeled(&self) -> bool {
        self.labeled
    }
}

impl ChannelSpec {
    /// 给人看的一行。**渠道之间平等**：这里不再有「主渠道」标记 —— 顶层旧键合成的那一路
    /// 只是名字叫 `default` 的普通渠道。
    pub fn describe(&self) -> String {
        format!(
            "channel={} name={} engine[{}]",
            self.id,
            if self.name.is_empty() {
                "<由中心编号>"
            } else {
                self.name.as_str()
            },
            self.engine.describe(),
        )
    }
}

/// `[[channels]]` 一段里的**非引擎**字段（引擎字段已摊平进引擎清单）。
/// 与引擎行同序保存：流水线丢掉某一段时两边下标必须一起丢，否则展示名会串到别的路上。
#[derive(Debug, Clone, Default)]
struct ChanHint {
    pub name: Option<String>,
}

/// 把解析好的引擎清单配成渠道列表：**一段一路，彼此平等**。
///
/// * `[[channels]]` 段写的每一路都带渠道标签（上报帧里的 `channel`）；顶层老键合成出的
///   那一路叫 `default`，是一条普通渠道，不是「主路」。
/// * 占用老身份的那一路（有 `default` 就是它，没有则第一段）沿用顶层 `name`：中心那条
///   档案的名字不变，改名升级不换档案。
/// * 其余段没写 name 时拼 `<桩名>#<渠道 id>`，中心自动渠道名 = 前缀 + 这个名字，
///   一眼看得出是同机另一路。
fn build_channels(engines: &[EngineSpec], hints: &[ChanHint], node_name: &str) -> Vec<ChannelSpec> {
    let mut out: Vec<ChannelSpec> = Vec::new();
    // 「沿用顶层名字」和「占用台账基路径」必须落在**同一条**渠道上：那一路就是老写法在
    // 新桩里的续身。名字搬走 = 中心档案名变；台账基路径搬走 = 历史流水接不上。
    let ids: Vec<&str> = engines.iter().map(|e| e.id.as_str()).collect();
    let owner = legacy_ledger_owner(&ids);
    for (idx, e) in engines.iter().enumerate() {
        let hint = hints.get(idx).cloned().unwrap_or_default();
        let cname = match hint
            .name
            .as_deref()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            Some(v) => v,
            None if node_name.trim().is_empty() => String::new(),
            None if Some(e.id.as_str()) == owner => node_name.to_string(),
            None => format!("{}#{}", node_name.trim(), e.id),
        };
        out.push(ChannelSpec {
            id: e.id.clone(),
            name: cname,
            engine: e.clone(),
        });
    }
    out
}

/// 一个渠道的 ledger（桩侧自记的请求流水）落盘位置。**按渠道分文件**：
///
/// * 占用老身份的那一路（`owns_base = true`，规矩见 `legacy_ledger_owner`）沿用 `ledger_path`
///   原值 —— 升级前后同一个文件，历史流水接得上。
/// * 其余渠道各写一份：`Sessions::ledger` 是 append 写的，两路往同一个文件里追加会出现
///   交错行，事后想看「这一笔当时为什么慢」就对不上号了。只有一路时不产生新文件。
pub fn channel_ledger_path(base: &str, id: &str, owns_base: bool) -> String {
    if owns_base || base.trim().is_empty() {
        return base.to_string();
    }
    let p = std::path::Path::new(base);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "ledger".to_string());
    let ext = p.extension().map(|s| s.to_string_lossy().to_string());
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let name = match ext {
        Some(e) if !e.is_empty() => format!("{stem}.{id}.{e}"),
        _ => format!("{stem}.{id}"),
    };
    dir.join(name).to_string_lossy().to_string()
}

/// 引擎 id 只用 [a-z0-9_-]：它要进日志、进报错，还可能拼进对外模型名前缀，
/// 别让它带空格/斜杠/引号。非法字符换成 '-' 而不是报错——id 写歪不该让整个桩起不来。
fn sanitize_engine_id(raw: &str, idx: usize, used: &mut Vec<String>) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            let l = c.to_ascii_lowercase();
            if l.is_ascii_alphanumeric() || l == '_' || l == '-' {
                l
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    let mut id = if cleaned.is_empty() {
        format!("e{}", idx + 1)
    } else {
        cleaned
    };
    if !raw.trim().is_empty() && raw.trim() != id {
        // 自动补的 id（没写 id 的那些段）不参与「改了什么」的警告：那是我们起的名字，
        // 不是 provider 写的。[[channels]] 里省 id 是合法写法，不该每段都刷一行。
        eprintln!(
            "[stubd] 警告：引擎 id {:?} 不能直接用，按规则改成 {id}（只认字母数字、_ 和 -）",
            raw
        );
    }
    if used.contains(&id) {
        let mut n = 2;
        loop {
            let candidate = format!("{id}-{n}");
            if !used.contains(&candidate) {
                eprintln!("[stubd] 警告：引擎 id {id} 重复，这一路改叫 {candidate}（重复只是不好点名，两路照配）");
                id = candidate;
                break;
            }
            n += 1;
        }
    }
    used.push(id.clone());
    id
}

/// base 能不能用：http/https + 有主机名。错误文本由调用方转成「警告 + 丢这一路」。
fn check_engine_base(base: &str) -> Result<(), String> {
    let u = url::Url::parse(base).map_err(|e| format!("不是合法 URL（{e}）"))?;
    match u.scheme() {
        "http" | "https" => {}
        other => return Err(format!("协议只认 http:// 或 https://，当前是 {other}://")),
    }
    if u.host_str().unwrap_or("").is_empty() {
        return Err("缺少主机名".to_string());
    }
    Ok(())
}

/// `引擎名=平台名,...` —— 节点级与引擎级共用一份解析，别写两份。
fn parse_alias_list(s: &str) -> Vec<(String, String)> {
    s.split(',')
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
}
/// 别名表合并：节点级一份 + 每路引擎各一份。同一个对外前缀以**引擎级**为准
/// （越具体的一路越知道自己该被叫什么），后写的不覆盖先写的节点级条目时反过来：
/// 引擎级赢，因为别名直接决定消费者输入什么名字能命中这一路。
fn merge_aliases(node: &[(String, String)], engines: &[EngineSpec]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (from, to) in node {
        if !out.iter().any(|(f, _)| f == from) {
            out.push((from.clone(), to.clone()));
        }
    }
    for e in engines {
        for (from, to) in &e.model_alias {
            for slot in out.iter_mut() {
                if slot.0 == *from {
                    slot.1 = to.clone(); // 引擎级覆盖节点级的同名前缀
                }
            }
            if !out.iter().any(|(f, _)| f == from) {
                out.push((from.clone(), to.clone()));
            }
        }
    }
    out
}
#[derive(Clone, Debug)]
pub struct Config {
    /// 实际加载的配置文件（没有加载时是「将会查找」的默认路径）
    pub config_path: String,
    pub center_url: String,
    /// 是否还拨「中心直连隧道」这一条兜底（0.1.23 起默认 false：中心没有推理由口）。
    ///
    /// 关掉时 `center_url` 仍用于登记、取名单、取引导公钥 —— 这三件都走 http(s)，
    /// 与推理通路无关。打开（`center_tunnel = "on"`）只给自建中心和本机联调用。
    ///
    /// 为什么默认值换掉：公开中心 `satnet.direct_tunnel_enabled=false`，桩每 30s 撞一次
    /// 503、每小时再撞一次，日志里全是这条，真正该看见的「已接入哪颗卫星」被盖住。
    pub center_tunnel: bool,
    pub link_secret: String,
    /// 已废弃：中心不再据此定归属。空 = 从未填过；非空只用于 --print-paths 诊断。
    pub account: String,
    /// account 的来源，供 --print-paths 诊断用（cli/env/config file/unset）
    pub account_source: &'static str,
    /// 装机凭据（中心 web 上的 API 密钥）。只在装机那一次有意义：换到 link_secret 之后
    /// 桩就不再需要它。运行时若为空说明已烧掉/从未给出。绝不进日志、--print-paths、ledger。
    pub setup_key: String,
    /// setup_key 的来源（cli/env/config file/unset），供 --print-paths 诊断（只报来源不报值）
    pub setup_key_source: &'static str,
    /// 兼容 override：空 = 不发送 node_id，由中心编号
    pub node_id: String,
    pub name: String,
    pub engine: String,
    pub engine_base: String,
    /// 引擎 api-key；空 = 不带 Authorization。只出站使用，绝不进日志、--print-paths、hello 帧。
    pub api_key: String,
    /// api_key 的来源（cli/env/config file/unset），供 --print-paths 诊断
    pub api_key_source: &'static str,
    /// 全部渠道，按配置文件里的声明顺序排（= 撞名裁决的先后）；`channels[i].engine` 就是那一路
    /// 的上游。第一项 = 主渠道，与上面三个老键同值，所以 hello 帧与所有读 cfg.engine_base/
    /// api_key 的代码一行都不用改。
    pub channels: Vec<ChannelSpec>,
    /// 上报带不带渠道标签（true = 配置是 `[[channels]]` 写的）。见 [`Config::labeled`]。
    pub labeled: bool,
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
    /// 节点级默认超时；解析时已铺进每一路（`EngineSpec::timeout_ms`），运行时读那一层。
    #[allow(dead_code)]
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

    // ---- 中心签名目录（satdir/1，需求 2）----
    /// 信任公钥原文（`kid=b64url[,kid=b64url…]`）。空 = 目录功能关闭。
    pub dir_trust_keys: String,
    /// 目录缓存路径（绝对路径）。启用目录时非空。
    pub dir_cache: String,
    /// 取目录用的中心 http(s) 基址。
    pub dir_center_base: String,
    pub dir_stale_grace_secs: i64,
    pub dir_refresh_secs: u64,
    /// 是否消费目录：`dir_cache` 非空即为 true（默认就非空 = 默认消费），
    /// **不再要求先人工配 `dir_trust_keys`** —— 中心公钥由中心在已认证的隧道上自报、桩 TOFU 钉住。
    /// 只有 `dir_cache = ""` 是明确关闭：桩不读任何「名单」，只连 center_url。
    pub dir_enabled: bool,

    // ---- 本机直连入口（需求 1；端口口径见需求 9）----
    /// 本机入口是否启用。关了就是纯供给节点。
    pub local_enabled: bool,
    /// 监听地址，默认 `127.0.0.1:19191`（测试可覆盖，默认值不改）。
    pub local_listen: String,
    pub local_cert: String,
    pub local_key: String,
    /// 令牌所在**环境变量名**（令牌本身不进配置文件）。
    pub local_token_env: String,
    /// 解析出来的令牌明文（空 = 不鉴权，只允许回环绑定）。
    pub local_token: String,
    /// 证书剩余寿命低于这个天数就在启动日志点名。
    pub local_warn_days: i64,
    /// 同时挂几条卫星隧道（需求 2）。
    pub sat_max_connections: usize,
    /// 是否接受 `update` 帧（中心下发的自更新）。见 FileConfig 同名键。
    pub allow_self_update: bool,
    /// 自更新装完后是否自己另起进程重启。见 FileConfig 同名键。
    pub self_update_restart: bool,
    /// 状态目录（journal / 待回执文件落在这里）。**不是配置项**：与身份、账本同源。
    pub state_dir: String,
    /// 额外的信任根（PEM CA bundle）：**逃生口/自用场景**（需求 8）。只**追加**在
    /// webpki 公共根与内置卫星 CA（`assets/satnet-ca.crt`）之后，链与主机名照常校验，
    /// 不加任何「跳过校验」的开关。自建 CA 的卫星已内置，这里主要给自建内网 CA 的引擎用。
    pub ca_file: Option<PathBuf>,

    // ---- 消费侧中继（桩 → 卫星 /v1/*，出示**中心记录的那张 apikey**）----
    /// `off` / `auto` / `<sat_id>` / `https://host:port`。空或 off = 不启用。
    pub relay: String,
    /// 凭据所在**环境变量名**（凭据本身不进配置文件、不进日志、不进 --print-paths）。
    pub relay_token_env: String,
    /// 解析出来的 apikey 明文（只在内存里；空 = 没配）。
    pub relay_token: String,
    /// 卫星 404/408/429/5xx 时是否退回本地引擎。401/403 一类永不退。
    pub relay_fallback_engine: bool,
    /// 一单中继的硬上限（ms，含首字节等待）。
    pub relay_timeout_ms: u64,
}

/// 本机入口默认监听：需求 9 说对外端口是 19191，桩这边绑回环（不同机器/不同绑定，
/// 与卫星的 19191 不冲突）。测试要换端口用 `--local-listen`，**默认值不动**。
pub const DEFAULT_LOCAL_LISTEN: &str = "127.0.0.1:19191";
/// 本机入口令牌所在环境变量的默认名字。
pub const DEFAULT_LOCAL_TOKEN_ENV: &str = "STUB_LOCAL_TOKEN";
/// 消费中继默认**关**：从 0.1.10 升上来的机器不该因为升级就多出一条出站路径。
/// 开它要两件事：`relay = auto`（或点名卫星）+ 环境变量里放中心发的 apikey。
pub const DEFAULT_RELAY: &str = "off";
/// 消费凭据所在环境变量的默认名字。名字里带 SATNET 而不是 STUB：这张 key 是**中心的**，
/// 换一台机器照样能用，它不属于这台桩。
pub const DEFAULT_RELAY_TOKEN_ENV: &str = "SATNET_API_KEY";
pub const DEFAULT_RELAY_TIMEOUT_MS: u64 = 300_000;
/// 同时挂几台卫星。连多台的前提是并发闸按引擎记账（`enginepool`），
/// 否则 `max_concurrency=1` 的机器会被每台卫星各超卖一份。
pub const DEFAULT_SAT_MAX_CONNECTIONS: usize = 3;
pub const MAX_SAT_CONNECTIONS: usize = 8;

/// `host:port` 拆解。IPv6 用 `[::1]:19191` 写法。
pub fn split_host_port(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (host, port) = if s.starts_with('[') {
        let (h, rest) = s[1..].split_once(']')?;
        let p = rest.strip_prefix(':')?;
        (h.to_string(), p)
    } else {
        let (h, p) = s.rsplit_once(':')?;
        (h.to_string(), p)
    };
    if host.trim().is_empty() {
        return None;
    }
    let port: u16 = port.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((host.trim().to_string(), port))
}

/// 是不是回环地址（只服务本机入口的鉴权判断，不参与任何身份判断）。
pub fn host_is_loopback(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h == "localhost" || h == "::1" || h == "0:0:0:0:0:0:0:1" || h.starts_with("127.")
}

/// 目录过期后的默认宽限秒数。中心不可达时旧目录还能用这么久；
/// 再旧就等于「不认识现在的网络」，不猜。
pub const DEFAULT_DIR_STALE_GRACE: i64 = 300;
/// 目录刷新默认周期（秒）。目录 TTL 中心侧默认 3600，取 1/12 保证过期前多轮刷新。
pub const DEFAULT_DIR_REFRESH_SECS: u64 = 300;

/// 从隧道地址推中心取目录用的 http(s) 基址：`wss://h:443/satnet/tunnel` → `https://h:443`。
///
/// 推不出来（协议不是 ws/wss/http/https）就原样返回 —— 真正去取目录时会得到
/// 「协议只认 http/https」这条指名错误，比在这里静默换成别的地方好。
fn http_base_of(center_url: &str) -> String {
    let Ok(mut u) = url::Url::parse(center_url) else {
        return center_url.to_string();
    };
    let scheme = match u.scheme() {
        "wss" | "https" => "https",
        "ws" | "http" => "http",
        _ => return center_url.to_string(),
    };
    if u.set_scheme(scheme).is_err() {
        return center_url.to_string();
    }
    let _ = u.set_path("");
    let _ = u.set_query(None);
    let _ = u.set_fragment(None);
    u.to_string().trim_end_matches('/').to_string()
}

/// 装机登记用的 http(s) 基址：中心那条 POST /satnet/enroll 与取目录同一套地址推导。
/// 之所以单独暴露一个名字：登记是「桩这辈子第一次联系中心」，出错时日志里要能看出
/// 它打到了哪儿——跟取目录混在同一个调用点上会看不清。
pub fn enroll_http_base(center_url: &str) -> String {
    http_base_of(center_url)
}

/// 登记成功之后把 setup_key 从配置文件里删掉（用后即焚）。
///
/// 为什么必须删：那枚 key 是**能花钱的凭据**——它跟用户在 web 上消费用的是同一枚。
/// 装机只需要它一次；留在别人机器上的配置文件里，就等于把一张卡长期放在别人抽屉里。
/// 删不掉也不影响服务（中心只在建档那一刻看它），所以这里返回「删了没有」而不报错。
pub fn strip_setup_key_from_config(path: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let trimmed = path.trim_end();
    let Some(text) = strip_setup_key_text(trimmed, &text) else {
        return false;
    };
    if std::fs::write(trimmed, text).is_err() {
        return false;
    }
    // 配置文件里剩下的 link_secret 是本机身份，权限必须还是 0600。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(trimmed, std::fs::Permissions::from_mode(0o600));
    }
    true
}

/// 纯函数版本：TOML 删掉顶层 `setup_key = ...` 那一行，JSON 删掉那个字段。
/// 没有该键时返回 None（不写文件、不改 mtime）——「没东西可删」不该看起来像改过配置。
fn strip_setup_key_text(path: &str, text: &str) -> Option<String> {
    if path.ends_with(".json") {
        let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = v.as_object_mut()?;
        if obj.remove("setup_key").is_none() {
            return None;
        }
        return serde_json::to_string_pretty(&v).ok();
    }
    let mut out = String::with_capacity(text.len());
    let mut removed = false;
    // 只删顶层的 setup_key：进了 `[table]` / `[[engine]]` 段之后的同名键不是这个语义
    // （那是某个引擎自己的配置项），顺手删会把别人的配置删掉。
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_section = true;
        }
        if !in_section {
            let key = line.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
            if key == "setup_key" {
                removed = true;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if removed {
        Some(out)
    } else {
        None
    }
}

/// 换发身份：把配置里**顶层**的 `link_secret` 换成一把新的。
///
/// 只用在一件事上：中心已经把本机这枚 link_secret 作废了（节点在 web 上被删掉、或挪去
/// 别的账号），而安装器重跑时照旧复用配置文件里那一枚。不换就等于拿一把作废的钥匙一直敲
/// 门：桩进程活着、日志里一串串 401、界面上永远「离线 + 一个模型都没有」，而唯一能走通的
/// 办法是让人手工删掉配置文件 —— 那是把人往「删了重跑」上推，不是修复。
///
/// 返回 false 的几种情况都是「不敢动」：文件读不出、顶层没有这一行（说明这台机器的身份
/// 不是从这份配置来的，凭空写进去等于造第二把身份）、或这一行出现了不止一次（哪条生效
/// 判定不了）。换完之后作废与否仍由中心判：这里只是把钥匙换掉。
pub fn replace_link_secret_in_config(path: &str, new_secret: &str) -> bool {
    let new_secret = new_secret.trim();
    if new_secret.is_empty() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let trimmed = path.trim_end();
    let Some(text) = replace_link_secret_text(trimmed, &text, new_secret) else {
        return false;
    };
    if std::fs::write(trimmed, text).is_err() {
        return false;
    }
    // 配置文件里剩下的是本机身份，权限必须还是 0600。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(trimmed, std::fs::Permissions::from_mode(0o600));
    }
    true
}

/// 纯函数版本：换掉顶层 `link_secret = ...` 那一行（JSON 换那个字段）。
///
/// `[table]` / `[[engine]]` 段内的同名键不动 —— 那是某条引擎自己的配置项，不是本机身份。
/// 顶层出现 0 次或 2 次以上都返回 None：前者说明身份不在这里，后者说明哪条生效判定不了，
/// 两种都不能「顺手挑一条改」。
fn replace_link_secret_text(path: &str, text: &str, new_secret: &str) -> Option<String> {
    // 空身份一律不写：宁可不动文件，也不能让配置里出现一把谁都连不上的空钥匙。
    if new_secret.trim().is_empty() {
        return None;
    }
    if path.ends_with(".json") {
        let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = v.as_object_mut()?;
        if obj.get("link_secret").is_none() {
            return None;
        }
        obj.insert(
            "link_secret".to_string(),
            serde_json::Value::String(new_secret.to_string()),
        );
        return serde_json::to_string_pretty(&v).ok();
    }
    let mut out = String::with_capacity(text.len());
    let mut hits = 0usize;
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_section = true;
        }
        if !in_section {
            let key = line.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
            if key == "link_secret" {
                hits += 1;
                if hits == 1 {
                    // 连行尾一起换掉：只 push 内容不 push 换行，会把下一行**粘**到这一行尾巴上
                    // —— 文件从这一行起就不再是 TOML，换身份反而把配置弄坏（现场实测撞到的）。
                    out.push_str(&format!("link_secret = \"{new_secret}\"\n"));
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if hits == 1 {
        Some(out)
    } else {
        None
    }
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
    let pick2 = |k: &str| {
        get(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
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
    let pick = |k: &str| {
        get(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };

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
                PathBuf::from(&profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("stubd"),
                PathBuf::from(&profile)
                    .join("AppData")
                    .join("Local")
                    .join("stubd"),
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
        .or_else(|| {
            home.as_ref()
                .map(|h| PathBuf::from(h).join(".config").join("stubd"))
        });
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

/// `on/off` 类开关：与 `center_tunnel` 的取值口径一致（on/true/1/yes 与 off/false/0/no）。
/// 读不懂就**停下**而不是按默认值跑：一个写错的 `allow_self_update = "of"` 若被当成
/// 「没写」，等于在运营者以为关掉的时候留着远端换程序的口子。
fn parse_switch(raw: Option<String>, key: &str, dflt: bool) -> Result<bool> {
    let Some(v) = raw
        .map(|x| x.trim().to_ascii_lowercase())
        .filter(|x| !x.is_empty())
    else {
        return Ok(dflt);
    };
    if matches!(v.as_str(), "on" | "true" | "1" | "yes" | "allow") {
        return Ok(true);
    }
    if matches!(v.as_str(), "off" | "false" | "0" | "no" | "deny") {
        return Ok(false);
    }
    Err(anyhow!(
        "{key} = {v:?} 不识别：只能写 on（{key} 生效）或 off（明确关掉）；\
           写错开关时宁可停下来，也不要按默认值继续跑"
    ))
}

/// 配置文件里认得的键（与 FileConfig 一一对应）。
/// 加字段时同步这里：拼错的键会被点名，而不是静默失效。
const KNOWN_KEYS: &[&str] = &[
    "center_url",
    "center_tunnel",
    "link_secret",
    "setup_key",
    "account",
    "node_id",
    "name",
    "engine",
    "engine_base",
    "channels",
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
    "dir_trust_keys",
    "dir_cache",
    "dir_center_base",
    "dir_stale_grace_secs",
    "dir_refresh_secs",
    "local_listen",
    "local_cert",
    "local_key",
    "local_token_env",
    "local_warn_days",
    "sat_max_connections",
    "allow_self_update",
    "self_update_restart",
    "ca_file",
    "relay",
    "relay_token_env",
    "relay_fallback",
    "relay_timeout_ms",
];

/// 拼错的配置键过去会静默失效（实测把 link_token 写进去没人报错，
/// 然后花半天查「为什么中心拒绝握手」）。发布给外部 provider 后这类
/// 摩擦成本最高，所以这里把不认识的键挑出来给调用方点名。
/// `[[channels]]` 段里认识的键（渠道段 = 引擎段 + 一个展示名）。
/// 列表里的每一路是一个子表，顶层拼写检查看不到，
/// 所以单独查一遍：`api_keyn = "..."` 这种手抖过去会静默失效，密钥根本没带上，
/// 现场只看到上游 401，谁也不会想到是配置里多打了一个字母。
const ENGINE_KEYS: &[&str] = &[
    "id",
    "kind",
    "base",
    "api_key",
    "api_key_env",
    "timeout_ms",
    "max_concurrency",
    "prefix",
    "device",
    "vram_mb",
    "cold_start_ms",
    "sla_ttft_ms",
    "model_allow",
    "model_deny",
    "model_alias",
    // 展示名（只有渠道段带；身份字段不在这里，见 IDENTITY_KEYS）
    "name",
    // 已退役的身份字段：写在这里会被点名（见 IDENTITY_KEYS），不能静默收下
    "link_secret",
    "secret_file",
];

/// **身份字段**：只能出现在节点级。出现在 `[[engines]]` / `[[channels]]` 段里 = 直接停。
const IDENTITY_KEYS: &[&str] = &["link_secret", "secret_file"];

/// 渠道段里写身份 = 把一台桩当几台用。中心按 `link_secret` 认**桩**（一条节点档案），
/// 渠道只是这条节点下面的一路上游，靠请求帧上的渠道标签对上号。在段里写 `link_secret`
/// 换不来第二条档案，只换来一个「以为有两条」的运维 —— 所以停，不静默忽略。
/// 真要两条档案：起两个桩进程（两份 config、两个数据目录），那才是两台机器的形状。
fn identity_keys_in_sections(text: &str, is_toml: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if is_toml {
        let t: toml::value::Table = match toml::from_str(text) {
            Ok(t) => t,
            Err(_) => return out,
        };
        for table in ["channels"] {
            let Some(toml::Value::Array(rows)) = t.get(table) else {
                continue;
            };
            for (i, row) in rows.iter().enumerate() {
                let toml::Value::Table(row) = row else {
                    continue;
                };
                for k in row.keys() {
                    if IDENTITY_KEYS.contains(&k.as_str()) {
                        out.push(format!("{table}[{i}].{k}"));
                    }
                }
            }
        }
    } else if let Ok(t) = serde_json::from_str::<serde_json::Value>(text) {
        for table in ["channels"] {
            let Some(rows) = t.get(table).and_then(|v| v.as_array()) else {
                continue;
            };
            for (i, row) in rows.iter().enumerate() {
                let Some(row) = row.as_object() else { continue };
                for k in row.keys() {
                    if IDENTITY_KEYS.contains(&k.as_str()) {
                        out.push(format!("{table}[{i}].{k}"));
                    }
                }
            }
        }
    }
    out
}

fn unknown_keys(text: &str, is_toml: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if is_toml {
        let t: toml::value::Table = match toml::from_str(text) {
            Ok(t) => t,
            Err(_) => return out, // 语法错另有报错路径，这里不重复念
        };
        for k in t.keys() {
            if !KNOWN_KEYS.contains(&k.as_str()) {
                out.push(k.clone());
            }
        }
        // 子表里的键：查 channels 这张（别的键下面不该再有表）
        for (table, rows) in [("channels", t.get("channels"))] {
            let Some(toml::Value::Array(rows)) = rows else {
                continue;
            };
            for (i, row) in rows.iter().enumerate() {
                let toml::Value::Table(row) = row else {
                    continue;
                };
                for k in row.keys() {
                    if !ENGINE_KEYS.contains(&k.as_str()) {
                        // 带上第几路：多路配置里「哪一路写错了」比「写了个不认识的键」有用
                        out.push(format!("{table}[{i}].{k}"));
                    }
                }
            }
        }
    } else {
        let t = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text);
        if let Ok(t) = t {
            for k in t.keys() {
                if !KNOWN_KEYS.contains(&k.as_str()) {
                    out.push(k.clone());
                }
            }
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
        return Err(anyhow!(
            "api-key 只剩一个 \"Bearer\"，没有实际密钥（--api-key 传错了）"
        ));
    }
    let mut stripped_prefix = false;
    if let Some(head) = v.get(..7) {
        if head.eq_ignore_ascii_case("bearer ") {
            v = v[7..].trim().to_string();
            stripped_prefix = true;
        }
    }
    if v.is_empty() {
        return Err(anyhow!(
            "api-key 只剩一个 \"Bearer\"，没有实际密钥（--api-key 传错了）"
        ));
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
        eprintln!(
            "[stubd] 提示：--api-key 里粘了 \"Bearer \" 前缀，已去掉（桩自己会加这个前缀）。"
        );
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

/// `[channels]`（单表）和 `[[channels]]`（表数组）在 TOML 里是**两个类型**：写成一个方括号时
/// serde 只会说「invalid type: map, expected a sequence」，这句话本身不告诉人该改哪儿。
/// 只在真写了 `[channels]` 时补那一句——别的类型错误不该跟着乱指渠道。
fn channels_shape_hint(text: &str) -> &'static str {
    let single_table = text.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("[channels]") || t.starts_with("[channels.")
    });
    if single_table {
        "\n  提示：渠道列表写成表数组 [[channels]]（一段两个方括号）。\n  \
         单个 [channels] 表只能装一路，且它不是列表——桩在解析这一步就停，不会退回老键。"
    } else {
        ""
    }
}

/// `[[engines]]` 这个段名**已经删掉**（它表达的正是现在 `[[channels]]` 表达的东西，只是当年
/// 还以为每段各自带身份）。写了它就直接停，并把改名方法写清楚：字段一模一样，顶层那枚
/// `link_secret` 一行都不用动 —— 中心的档案、历史结算、逐模型供应选择都不变。
/// 这里不能"兼容收下"：一旦收下，同一份文件里 `[[engines]]` 与 `[[channels]]` 谁生效就没答案了。
fn retired_engines_sections(text: &str, is_toml: bool) -> bool {
    if is_toml {
        text.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with("[[engines]]") || t.starts_with("[engines]") || t.starts_with("[engines.")
        }) || text
            .lines()
            .any(|l| l.trim_start().starts_with("engines") && l.contains('='))
    } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        v.get("engines").is_some()
    } else {
        false
    }
}

impl Config {
    pub fn resolve(cli: &Cli) -> Result<Config> {
        let mut file = FileConfig::default();
        let explicit_config =
            cli.config.is_some() || std::env::var_os("STUB_CONFIG").is_some_and(|v| !v.is_empty());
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
            let text =
                std::fs::read_to_string(&path).map_err(|e| config_access_error(&path, &e))?;
            // Windows PowerShell 写出来的 UTF-8 常带 BOM。BOM 不算空白，TOML 会把
            // 它并进第一个键名（报 invalid key），桩起不来且线索很难懂，这里吃掉。
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
            // 两种格式都支持：.toml（生产，人手写）与 .json（harness，程序生成）
            let is_toml = path.ends_with(".toml") || !text.trim_start().starts_with('{');
            if retired_engines_sections(&text, is_toml) {
                return Err(anyhow!(
                    "{path} 里写了 [[engines]] —— 这个段名已经删掉了，现在的名字是 [[channels]]。\n  \
                     改法：把那几段整段改名成 [[channels]]，字段一模一样，一路都不用删；\n  \
                     改名前后 link_secret 不变、台账主文件不变、中心那条节点档案不变\n  \
                     （身份仍只有顶层那一枚 link_secret，中心那边 = 一条节点档案挂多条渠道记录）。\n  \
                     只有一路上游且不想动配置，就把那几段删掉、\n  \
                     用顶层 engine / engine_base / api_key（等价于一段不带标签的渠道）。"
                ));
            }
            for k in unknown_keys(&text, is_toml) {
                eprintln!(
                    "[stubd] 警告：{path} 里的键 `{k}` 不被识别，已忽略（拼写？可用键见随包 config.example.toml）"
                );
            }
            let misplaced = identity_keys_in_sections(&text, is_toml);
            if !misplaced.is_empty() {
                return Err(anyhow!(
                    "渠道不带身份：{} 写在引擎/渠道段里了。\n  \
                     link_secret 认的是**桩**（这台机器 / 这条隧道），一台桩一份；\n  \
                     渠道是这条节点档案下面的一路上游，靠帧上的渠道标签对上号。\n  \
                     要两条中心档案就起**两个桩进程**（两份 config、两个数据目录），\n  \
                     把 {} 这一行删掉、留在节点级。",
                    misplaced.join(", "),
                    misplaced
                        .first()
                        .map(|s| s.split('.').next().unwrap_or("?").to_string())
                        .unwrap_or_default()
                ));
            }
            file = if is_toml {
                toml::from_str::<FileConfig>(&text).map_err(|e| {
                    anyhow!(
                        "解析配置文件 {path} 失败: {}{}",
                        e,
                        channels_shape_hint(&text)
                    )
                })?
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
        let pick_i64 = |cli_v: Option<i64>, envk: &str, file_v: Option<i64>| -> Option<i64> {
            cli_v
                .or_else(|| env(envk).and_then(|v| v.trim().parse().ok()))
                .or(file_v)
        };

        // 中心侧变量沿用 SATNET_ 前缀（与中心进程同源），但 provider 手写的 STUB_ 也接受：
        // 实测踩坑——同一份配置里 STUB_ENGINE/STUB_NAME 生效而 STUB_LINK_SECRET 被忽略，非常费解。
        let center_url = pick(cli.center.as_deref(), "SATNET_CENTER_URL", file.center_url)
            .or_else(|| env("STUB_CENTER_URL"))
            .unwrap_or_else(|| DEFAULT_CENTER_URL.to_string());
        // 中心直连隧道：默认关。认 off/false/0 与 on/true/1 —— 不接受「auto」，
        // 因为「要不要拨中心」这件事没人能替运营者猜：拨了就是有一条不经卫星的推理路。
        let center_tunnel = match pick(
            None,
            "SATNET_CENTER_TUNNEL",
            file.center_tunnel
                .clone()
                .or_else(|| env("STUB_CENTER_TUNNEL")),
        )
        .map(|v| v.trim().to_ascii_lowercase())
        {
            None => false,
            Some(v) => {
                if matches!(v.as_str(), "on" | "true" | "1" | "keep" | "legacy") {
                    true
                } else if matches!(v.as_str(), "off" | "false" | "0" | "none") {
                    false
                } else {
                    return Err(anyhow!(
                        "center_tunnel = {v:?} 不认识：写 off（推理只走卫星名单，默认）\
                         或 on（自建中心/本机联调，桩继续拨 center_url）"
                    ));
                }
            }
        };
        // 自更新两个开关：写法与 center_tunnel 同一套（on/true/1 与 off/false/0）。
        // 这里不接受 "auto"：「这台机器能不能被远端换掉自己的可执行文件」没有人能替
        // 运营者猜，默认开是因为它已经带了中心签发 + 本机核销这两层授权。
        let allow_self_update = parse_switch(
            pick(
                None,
                "STUB_ALLOW_SELF_UPDATE",
                file.allow_self_update.clone(),
            ),
            "allow_self_update",
            true,
        )?;
        let self_update_restart = parse_switch(
            pick(
                None,
                "STUB_SELF_UPDATE_RESTART",
                file.self_update_restart.clone(),
            ),
            "self_update_restart",
            true,
        )?;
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
        let node_id =
            pick(cli.node_id.as_deref(), "STUB_NODE_ID", file.node_id).unwrap_or_default();
        let (account, account_source) = pick_src(
            cli.account.as_deref(),
            &["STUB_ACCOUNT", "SATNET_ACCOUNT"],
            file.account,
        );
        // 装机凭据：中心 web 上那枚 API 密钥。给了就只在装机这一步用一次。
        let (setup_key, setup_key_source) = pick_src(
            cli.setup_key.as_deref(),
            &["SATNET_SETUP_KEY", "STUB_SETUP_KEY"],
            file.setup_key,
        );
        if !account.is_empty() {
            // 废弃但要可操作：老脚本还带着 --account，直接报错会让升级变成重装。
            eprintln!(
                "[stubd] 提示：account=\"{account}\" 已废弃并被忽略——中心不再按账号名定归属。\
                 装机时用 --setup-key 出示你在中心 web 上的 API 密钥（它换一次 link_secret 建档）。"
            );
        }
        if setup_key_source == "config file" && !setup_key.is_empty() {
            // 密钥躺在配置文件里 = 一枚能花钱的凭据长期留在别人机器上。0.1.36 起安装器不写它了，
            // 读到的是老装机留下的尾巴；这里说明白它会被烧掉，免得 provider 以为「写进配置才是正解」。
            eprintln!(
                "[stubd] 提示：配置里还写着一行 setup_key —— 装机用的一次性凭据（那枚 key 能花钱），\
                 0.1.36 起安装器不再写它；这台已登记过就手工删掉，没登记过的话桩登记成功后会自己删。"
            );
        }
        // 引擎密钥：命令行 > 环境变量 > 配置文件，和其余项走同一条优先级链。
        let (api_key_raw, api_key_source) = pick_src(
            cli.api_key.as_deref(),
            &["STUB_API_KEY", "STUB_ENGINE_API_KEY"],
            file.api_key,
        );

        let node_alias = parse_alias_list(
            &pick(
                cli.model_alias.as_deref(),
                "STUB_MODEL_ALIAS",
                file.model_alias,
            )
            .unwrap_or_default(),
        );

        // ---- 节点级标量：既是老键的落点，也是每一路没写那个字段时的缺省值 ----------
        // 提到变量上是因为引擎列表要用同一套值，写在 Config 字面量里就没法两边共用。
        let max_concurrency = cli
            .max_concurrency
            .or_else(|| env("STUB_MAX_CONCURRENCY").and_then(|v| v.parse().ok()))
            .or(file.max_concurrency)
            .unwrap_or(2);
        let engine_timeout_ms = cli
            .engine_timeout_ms
            .or_else(|| env("STUB_ENGINE_TIMEOUT_MS").and_then(|v| v.parse().ok()))
            .or(file.engine_timeout_ms)
            .unwrap_or(90_000);
        let node_device =
            pick(cli.device.as_deref(), "STUB_DEVICE", file.device).unwrap_or_default();
        let node_vram_mb = pick_i64(cli.vram_mb, "STUB_VRAM_MB", file.vram_mb).unwrap_or(0);
        let node_cold_start_ms =
            pick_i64(cli.cold_start_ms, "STUB_COLD_START_MS", file.cold_start_ms).unwrap_or(0);
        let node_sla_ttft_ms =
            pick_i64(cli.sla_ttft_ms, "STUB_SLA_TTFT_MS", file.sla_ttft_ms).unwrap_or(0);
        let node_allow = split_list(
            &pick(
                cli.model_allow.as_deref(),
                "STUB_MODEL_ALLOW",
                file.model_allow,
            )
            .unwrap_or_default(),
        );
        // 节点级名单只收窄目录，不放开任何东西；引擎级还各有一份，两层的交集在 session.rs 里算
        // （文档 09 §5：引擎级、节点级、中心供应页三层都是 AND）。
        let node_deny = split_list(
            &pick(
                cli.model_deny.as_deref(),
                "STUB_MODEL_DENY",
                file.model_deny,
            )
            .unwrap_or_default(),
        );

        // ---- 渠道列表（[[channels]]）------------------------------------------------
        // 顶层老键（engine / engine_base / api_key）也合成一段，排在最前，名字叫 `default`：
        // 它就是一条普通渠道，不是「主渠道」。排最前只是 hello 帧顶层的 engine/engine_base
        // 取的是第一项，中心看到的渠道类型不会因为多写了几段而变。
        // `[[engines]]` 这个旧名**已经删掉**：写到它就直接停（那条专门的报错在 unknown-key 检查里）。
        let mut chan_rows: Vec<ChannelFile> = std::mem::take(&mut file.channels);
        let rows_from_channels = !chan_rows.is_empty();
        // **没写 id 的渠道**：只有一段时自动叫 `default`（与台账基路径同名，见
        // `legacy_ledger_owner`）；两段以上还没写 id 就是「没打算给它们起名字」—— 中心按
        // `node + 渠道 id` 记账，没名字的两条会撞成同一条档案，两笔钱记成一笔。不能猜，直接停。
        let no_id: Vec<usize> = chan_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.engine
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .is_none()
            })
            .map(|(i, _)| i + 1)
            .collect();
        match no_id.len() {
            0 => {}
            1 => {
                chan_rows[no_id[0] - 1].engine.id = Some("default".to_string());
                eprintln!(
                    "[stubd] 提示：只有一段 [[channels]] 没写 id，按 `default` 跑（台账仍落在 ledger_path 原值上）。多写一段时每一段都必须有自己的 id。"
                );
            }
            n => {
                return Err(anyhow!(
                    "配置里有 {n} 段 [[channels]] 没写 id（第 {} 段）。渠道 id 是中心给这一路记账的键：\n  \
                     两条没名字的渠道会撞成同一条档案，两笔钱记成一笔。\n  \
                     只有一段时可以省略（自动叫 default）；多段时请各自写 id = \"local\" / \"vendor\" 这样的小写名字。",
                    no_id
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        // 展示名提示与 engine_files **同序**：base 不合法那一段在下面会被丢掉，两边必须一起丢。
        let mut chan_hints: Vec<ChanHint> = Vec::new();
        let mut engine_files: Vec<(EngineFile, &'static str)> = Vec::new();
        // 「写过老键」要看得比「CLI 传过没有」细：只填了 link_secret 的配置既没老键也没列表，
        // 这时合成一路空 base 的引擎只会先白警告一句「base="" 不是合法 URL」，再报那条真正
        // 该看懂的致命错。所以这里问的是「有没有任何一处真的写了值」。
        let legacy_base = pick(
            cli.engine_base.as_deref(),
            "STUB_ENGINE_BASE_URL",
            file.engine_base,
        );
        let legacy_kind = pick(cli.engine.as_deref(), "STUB_ENGINE", file.engine);
        // 只有 base 才算「配了一路引擎」。kind（engine = "auto" / "ollama"）单独一行不够格：
        // 桩没有按 kind 兜底的默认 base，合成出来的是 base="" 的幽灵渠道，下一句就被
        // check_engine_base 丢掉 —— 代价是每次启动先刷两句「老键与列表并存」「base="" 不是合法
        // URL」，而 0.1.31 装完的配置正是这个形状（示例里带的 engine = "auto" + [[channels]]）。
        // 只写了 api_key 而没有 base，那把密钥没有去处（上面那条单独点名）。
        let legacy_present = legacy_base.is_some();
        if !api_key_raw.trim().is_empty() && !legacy_present && rows_from_channels {
            eprintln!(
                "[stubd] 警告：配了节点级 api_key，但没有 engine_base，只有 [[channels]] —— 引擎级密钥**不继承**节点级那把（会把本机 key 发给第三方），这一行不起作用。要给哪一路就在那一路里写 api_key / api_key_env。"
            );
        }
        // 合成条件只看「老键真写了值」，不看有没有列表：只有老键 = 今天；老键 + 列表 =
        // 老键那一路排最前（并存另有一条警告）。两边都没写值的空配置**不合成**，
        // 免得先白警告一句 base="" 再报那条真正该看懂的致命错。
        if legacy_present {
            if rows_from_channels {
                eprintln!(
                    "[stubd] 警告：engine/engine_base 与 [[channels]] 并存 —— 老键合成一路（id=default）排在最前，\n  \
                     并**不带渠道标签**；其余各段按声明顺序、各自带标签。只想走列表就把老键那两行删掉，\n  \
                     否则老键那一路永远是「不带标签的单」被派到的那一路。"
                );
            }
            engine_files.push((
                EngineFile {
                    id: Some("default".to_string()),
                    kind: legacy_kind.clone(),
                    base: legacy_base.clone(),
                    // 老键的密钥只跟老键的 base 走（这一路就是节点级那一跳）
                    api_key: Some(api_key_raw.clone()),
                    ..Default::default()
                },
                api_key_source,
            ));
            // 老键合成出来的这一行就是**主渠道**：身份沿用顶层那枚 link_secret、名字沿用顶层
            // name。老配置一个字不改也照跑，中心看到的还是同一条档案、同一批历史结算。
            chan_hints.push(ChanHint::default());
        }
        for cf in chan_rows.into_iter() {
            let ef = cf.engine;
            // 这一路的密钥来源先记个标签：写死在文件里、指向环境变量、还是没有。
            // 注意**不看节点级 api_key**（下面 normalize 那一步同理），否则本机 llama-server 的
            // --api-key 会被当 Bearer 发给列表里那些第三方 host。
            let key_source = if ef.api_key.as_deref().is_some() {
                // 标签按**写法**报：写的是 [[channels]] 就说 [[channels]]。排查时
                // 「这一路的 key 从哪一段来的」必须对得上文件里真正写的那一段。
                "config file [[channels]]"
            } else if ef.api_key_env.as_deref().is_some() {
                // 变量到底设没设上，要到解析密钥那一步才知道；这里先记下写法
                "api_key_env"
            } else {
                "unset"
            };
            engine_files.push((ef, key_source));
            chan_hints.push(ChanHint { name: cf.name });
        }

        let mut engines: Vec<EngineSpec> = Vec::new();
        // 与 engines 同序的身份提示：base 不合法那一段在下面 continue 掉了，它的身份提示
        // 也必须跟着掉 —— 否则第二段的密钥会配到第一段引擎上。
        let mut kept_hints: Vec<ChanHint> = Vec::new();
        let mut used_ids: Vec<String> = Vec::new();
        for (idx, (ef, key_source)) in engine_files.iter().enumerate() {
            let base = ef.base.clone().unwrap_or_default().trim().to_string();
            if let Err(why) = check_engine_base(&base) {
                eprintln!(
                    "[stubd] 警告：第 {} 路引擎（base={base:?}）{why} —— 这一路整段忽略，其余照跑",
                    idx + 1
                );
                continue;
            }
            let id = sanitize_engine_id(ef.id.as_deref().unwrap_or(""), idx, &mut used_ids);
            let kind = ef
                .kind
                .clone()
                .unwrap_or_else(|| "auto".to_string())
                .trim()
                .to_ascii_lowercase();
            let kind = match kind.as_str() {
                "auto" | "ollama" | "openai" => kind,
                other => {
                    eprintln!("[stubd] 警告：引擎 {id} 的 kind={other:?} 不认识，按 auto 处理（auto 会先探 Ollama 再探 OpenAI 兼容）");
                    "auto".to_string()
                }
            };
            // 这一路自己的密钥。**不继承节点级 api_key**：节点级那把多半是本地 llama-server 的
            // --api-key，继承了就会被当 Bearer 发给第三方 host —— 把 key 送到不相干的域名是
            // 这类改造最容易顺手写出来的洞。接第三方就在这一路里写 api_key 或 api_key_env。
            let engine_key = if let Some(raw) = ef.api_key.as_deref() {
                normalize_api_key(raw)?.unwrap_or_default()
            } else if let Some(var) = ef.api_key_env.as_deref() {
                match env(var) {
                    Some(v) => normalize_api_key(&v)?.unwrap_or_default(),
                    None => {
                        eprintln!(
                            "[stubd] 警告：引擎 {id} 写了 api_key_env = {var:?}，但环境里没有这个变量 —— 这一路不带密钥（在启动器里补上变量再重启）"
                        );
                        String::new()
                    }
                }
            } else {
                String::new()
            };
            // 来源标签只说「有没有、从哪来」，值本身不进标签：这一行会被贴进工单。
            // 看的是这一路自己的密钥，节点级那把的来源不算到这里。
            let key_source = if engine_key.is_empty() {
                "unset"
            } else {
                key_source
            };
            let mut prefix = ef.prefix.clone().unwrap_or_default().trim().to_string();
            if !prefix.is_empty() && !prefix.ends_with('/') {
                prefix.push('/');
                eprintln!("[stubd] 警告：引擎 {id} 的 prefix 补上尾斜杠 → {prefix}（对外名会是 {prefix}模型名）");
            }
            // 硬件标注只有第一路继承节点级：拿本机显存去标一路云 API，中心的 SLA 评分
            // 就会把那一当成本地卡来比。
            let first = idx == 0;
            engines.push(EngineSpec {
                id,
                kind,
                base: base.clone(),
                api_key: engine_key,
                api_key_source: key_source,
                api_key_env: ef.api_key_env.clone().unwrap_or_default(),
                timeout_ms: ef.timeout_ms.unwrap_or(engine_timeout_ms),
                max_concurrency: ef.max_concurrency.unwrap_or(max_concurrency),
                prefix,
                device: ef
                    .device
                    .clone()
                    .or_else(|| {
                        if first {
                            Some(node_device.clone())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default(),
                vram_mb: ef
                    .vram_mb
                    .or(if first { Some(node_vram_mb) } else { None })
                    .unwrap_or(0),
                cold_start_ms: ef.cold_start_ms.unwrap_or(node_cold_start_ms),
                sla_ttft_ms: ef.sla_ttft_ms.unwrap_or(node_sla_ttft_ms),
                model_allow: split_list(&ef.model_allow.clone().unwrap_or_default()),
                model_deny: split_list(&ef.model_deny.clone().unwrap_or_default()),
                model_alias: alias_pairs(&ef.model_alias),
                from_legacy_keys: ef.id.as_deref() == Some("default") && idx == 0,
            });
            kept_hints.push(chan_hints.get(idx).cloned().unwrap_or_default());
        }
        // 同一个 base 写多段是**合法**的：一台网关挂两把 key、或两套不同的名单。只提醒一句，
        // 免得看日志的人以为重复 = 配错了；真正会受影响的是对外撞名时谁赢（按声明顺序）。
        {
            let mut counts: std::collections::BTreeMap<&str, usize> =
                std::collections::BTreeMap::new();
            for e in &engines {
                *counts.entry(e.base.as_str()).or_insert(0) += 1;
            }
            let dup: Vec<&str> = counts
                .into_iter()
                .filter(|(_, n)| *n > 1)
                .map(|(b, _)| b)
                .collect();
            if !dup.is_empty() {
                eprintln!(
                    "[stubd] 提示：{} 路引擎地址重复（{}）—— 同一网关写多段是合法的（各自的密钥与名单不同），\n  \
                     目录里两边都有的模型按声明顺序只露一次；上报帧里两条路各自算一条，\n  \
                     中心那边是两条渠道行、各自一把密钥。",
                    dup.len(),
                    dup.join(", ")
                );
            }
        }
        // 「一个能用的引擎都没有」是四种致命错误之一。但 --print-* 是诊断开关，
        // 配置写坏时恰恰要靠它看清哪里坏了，所以那两种模式下只警告、不拦。
        let diagnostics = cli.print_paths || cli.print_channels || cli.print_dir;
        if engines.is_empty() && !diagnostics {
            return Err(anyhow!(
                "一个能用的渠道都没有：engine_base 或 [[channels]] 至少要有一路写得能用\n  \
                 （http/https + 主机名）。上面每一条被忽略的渠道都单独点过名，照那条改就行。"
            ));
        }
        // 诊断模式（--print-channels）自己会把每一路摊开，那句比这条详细，不重复念
        if engines.len() > 1 && !diagnostics {
            let ids: Vec<&str> = engines.iter().map(|e| e.id.as_str()).collect();
            eprintln!(
                "[stubd] 提示：配了 {} 路渠道（{}）。每一路各自接进隧道、各自一本台账、各自一套名单；\n  \
                 上报按路带 channel 标签，卫星把这一单的渠道原样送回请求帧，桩按标签挑引擎。\n  \
                 身份仍只有本桩那一枚 link_secret：中心那边是一条节点档案挂多条渠道记录。",
                engines.len(),
                ids.join(", ")
            );
        }
        // 渠道身份：一段一路。主渠道沿用顶层那枚（改名升级不换身份，中心档案与历史账不动）。
        // 顶层 name = 主渠道在中心那条档案的名字。原先在字面量里现取，这里提前取一次：
        // 其余渠道没写 name 时要拿它拼 `<name>#<id>`，中心自动渠道名 = 前缀 + 这个名字。
        let node_name =
            pick(cli.name.as_deref(), "STUB_NAME", file.name.clone()).unwrap_or_default();
        let channels = build_channels(&engines, &kept_hints, &node_name);
        // hello / capacity 帧里的 max_concurrency、cold_start_ms、sla_ttft_ms 必须等于**真正执行的那道闸**：
        // 中心按帧里的数字排队，桩按自己的闸放行，两边不一致时多塞进来的请求只会变成 429 重试。
        // 这一版只把排在最前那一路接进隧道，所以帧里报的就是那一路的实际值
        // （引擎级没写时它本来就等于节点级标量，这里等于没改）。
        let first = engines.first();
        let max_concurrency = first.map(|e| e.max_concurrency).unwrap_or(max_concurrency);
        let engine_timeout_ms = first.map(|e| e.timeout_ms).unwrap_or(engine_timeout_ms);
        let node_device = first.map(|e| e.device.clone()).unwrap_or(node_device);
        let node_vram_mb = first.map(|e| e.vram_mb).unwrap_or(node_vram_mb);
        let node_cold_start_ms = first.map(|e| e.cold_start_ms).unwrap_or(node_cold_start_ms);
        let node_sla_ttft_ms = first.map(|e| e.sla_ttft_ms).unwrap_or(node_sla_ttft_ms);

        // 老键（engine / engine_base / api_key）= 排在最前那一路的快照：hello 帧、Engine 构造、
        // --self-check 等老代码读它们，一行都不用改。这一版也只把这一路接进隧道（文档 09 §4 的
        // 「按模型派到各路」是下一步）。快照先算好，`engines` 移进 Config 之后就读不到了。
        let legacy = engines.first().cloned().unwrap_or_default();
        let merged_alias = merge_aliases(&node_alias, &engines);
        // ---- 中心签名的卫星目录（satdir/1，需求 2）----
        // **默认开着**。0.1.11 及以前要人工写 `dir_trust_keys` 才启用，而这串 `kid=公钥`
        // 没有任何安装脚本会写、运维也没地方抄（中心的管理接口里才有），结果就是目录这套
        // 东西实现了却没人用得上：桩永远只连 center_url —— 也就是这次要关掉的 A 那条直通路。
        //
        // 现在这一环不再需要带外动作：
        //   * `dir_cache` 有默认路径（状态目录下 `satdir.json`）→ 目录默认启用；
        //   * 中心公钥由中心在**已经用 link_secret + TLS 建好的那条隧道**的 hello_ack 里自报，
        //     桩按 TOFU 钉住（`satdir::adopt_center_key`），下一刷目录就验得过；
        //   * 想彻底关掉（气隙/离线）：`dir_cache = ""`。
        // 带外配置仍然支持，而且更快（首刷就能验过）；密钥轮换时更是**必须**在配置里
        // 显式并放新旧两把 —— 钉住的那把不会被来路上的新公钥覆盖。
        let dir_trust_keys = pick(
            cli.dir_trust_keys.as_deref(),
            "SATNET_DIR_TRUST_KEYS",
            file.dir_trust_keys,
        )
        .unwrap_or_default();
        // 这里**不走 `pick`**：`pick` 把空串归一成「没写」，而 `dir_cache = ""` 是明确的
        // 关闭表态（气隙 / 离线部署）。被默认值顶回去 = 升级后气隙桩悄悄开始消费陌生名单。
        let dir_cache = {
            let raw = cli
                .dir_cache
                .as_deref()
                .map(|s| s.to_string())
                .or_else(|| env("SATNET_DIR_CACHE"))
                .or_else(|| file.dir_cache.clone());
            match raw {
                Some(v) => v, // 写了就用写的，空串也照收（= 明确关闭）
                None => state_dir()
                    .join("satdir.json")
                    .to_string_lossy()
                    .to_string(),
            }
        };
        let dir_enabled = !dir_cache.trim().is_empty();
        if dir_enabled {
            // 解不开就退出：带着一份「谁都验不过」的白名单启动，症状是「卫星名单永远拿不到」，
            // 现场得猜半天；不如在这里把写错的那一把点名。
            if !dir_trust_keys.trim().is_empty() {
                let keys = crate::satdir::TrustKeys::parse(&dir_trust_keys)
                    .map_err(|e| anyhow!("dir_trust_keys 不可用：{e}"))?;
                eprintln!(
                    "[stubd] 目录：信任 {} 把签名公钥（{}）",
                    keys.len(),
                    keys.kids().join(", ")
                );
            } else {
                eprintln!(
                    "[stubd] 目录：没写 dir_trust_keys —— 连上中心后按 hello_ack 里中心自报的公钥 TOFU 钉住，\n  \
                     无需人工配置（首次连接那一刷验不过，属预期）。想跳过这一等就把中心的 kid=base64url 公钥\n  \
                     写进 dir_trust_keys；要彻底关掉目录就写 dir_cache = \"\"。"
                );
            }
            if !std::path::Path::new(dir_cache.trim()).is_absolute() {
                return Err(anyhow!(
                    "dir_cache 必须是绝对路径（当前 {dir_cache}）：\n  \
                     缓存放相对路径 = 换个目录跑就读到另一份名单。"
                ));
            }
        } else {
            eprintln!(
                "[stubd] 目录：已显式关闭（dir_cache=\"\"）：桩不看任何名单，只连 center_url。\n  \
                 注意 center 关掉直通（satnet.direct_tunnel_enabled=false）后，这种桩不会有任何推理通路。"
            );
        }
        let dir_center_base = match pick(
            cli.dir_center_base.as_deref(),
            "SATNET_DIR_CENTER_BASE",
            file.dir_center_base,
        ) {
            Some(v) => v,
            // 没单独配就从隧道地址推：wss→https / ws→http，并把隧道路径去掉。
            None => http_base_of(&center_url),
        };
        let dir_stale_grace_secs = cli
            .dir_stale_grace_secs
            .or_else(|| env("SATNET_DIR_STALE_GRACE_SECS").and_then(|v| v.trim().parse().ok()))
            .or(file.dir_stale_grace_secs)
            .unwrap_or(DEFAULT_DIR_STALE_GRACE);
        if !(0..=86_400).contains(&dir_stale_grace_secs) {
            return Err(anyhow!(
                "dir_stale_grace_secs={dir_stale_grace_secs} 越界（0..=86400）：\n  \
                 宽限比一天还长等于「永远用旧名单」，那正是目录签名要防的事。"
            ));
        }
        let dir_refresh_secs = cli
            .dir_refresh_secs
            .or_else(|| env("SATNET_DIR_REFRESH_SECS").and_then(|v| v.trim().parse().ok()))
            .or(file.dir_refresh_secs)
            .unwrap_or(DEFAULT_DIR_REFRESH_SECS)
            .max(10);

        // ---- 本机直连入口（需求 1；19191 是对外端口口径，桩绑回环）----
        let local_listen = pick(
            cli.local_listen.as_deref(),
            "STUB_LOCAL_LISTEN",
            file.local_listen,
        )
        .unwrap_or_else(|| DEFAULT_LOCAL_LISTEN.to_string());
        let (local_host, local_port) = match split_host_port(&local_listen) {
            Some(v) => v,
            None => {
                return Err(anyhow!(
                    "local_listen={local_listen:?} 不是 host:port（默认 {}）：\n  \
                     例：127.0.0.1:19191 / [::1]:19191 / 0.0.0.0:19191",
                    DEFAULT_LOCAL_LISTEN
                ))
            }
        };
        let local_tls_dir = state_dir().join("local-tls");
        let local_cert = pick(
            cli.local_cert.as_deref(),
            "STUB_LOCAL_CERT",
            file.local_cert,
        )
        .unwrap_or_else(|| local_tls_dir.join("leaf.crt").to_string_lossy().to_string());
        let local_key = pick(cli.local_key.as_deref(), "STUB_LOCAL_KEY", file.local_key)
            .unwrap_or_else(|| local_tls_dir.join("leaf.key").to_string_lossy().to_string());
        let local_token_env = pick(
            cli.local_token_env.as_deref(),
            "STUB_LOCAL_TOKEN_ENV",
            file.local_token_env,
        )
        .unwrap_or_else(|| DEFAULT_LOCAL_TOKEN_ENV.to_string());
        // 令牌只从环境变量读：配置文件会被面板读/导出，本机入口的钥匙不该落盘。
        let local_token = if local_token_env.trim().is_empty() {
            String::new()
        } else {
            env(local_token_env.trim())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let local_warn_days = cli
            .local_warn_days
            .or_else(|| env("STUB_LOCAL_WARN_DAYS").and_then(|v| v.trim().parse().ok()))
            .or(file.local_warn_days)
            .unwrap_or(30)
            .clamp(0, 3650);
        let sat_max_connections = cli
            .sat_max_connections
            .or_else(|| env("STUB_SAT_MAX_CONNECTIONS").and_then(|v| v.trim().parse().ok()))
            .or(file.sat_max_connections)
            .unwrap_or(DEFAULT_SAT_MAX_CONNECTIONS)
            .clamp(1, MAX_SAT_CONNECTIONS);
        // 追加信任根：只接受绝对路径（与隧道/引擎里「少用相对路径」的规矩一致，
        // 桩常被 systemd 以不同 WorkingDirectory 拉起）
        let ca_file = match cli
            .ca_file
            .as_deref()
            .or(env("STUB_CA_FILE").as_deref())
            .or(file.ca_file.as_deref())
        {
            None => None,
            Some(p) => {
                let p = PathBuf::from(p.trim());
                if !p.is_absolute() {
                    return Err(anyhow!(
                        "ca_file 必须是绝对路径（给的是 `{}`）：桩的工作目录不由你定，相对路径迟早指错文件",
                        p.display()
                    ));
                }
                if !p.exists() {
                    return Err(anyhow!(
                        "ca_file `{}` 不存在：追加信任根这件事容不得拼错路径",
                        p.display()
                    ));
                }
                Some(p)
            }
        };
        let local_enabled = !cli.no_local
            && env("STUB_LOCAL_DISABLE")
                .map(|v| v.trim() != "1")
                .unwrap_or(true);
        if local_enabled && !host_is_loopback(&local_host) && local_token.is_empty() {
            return Err(anyhow!(
                "本机入口绑到非回环地址 {local_host}:{local_port}，但没有访问令牌：\n  \
                 设 {}=\"<一段足够长的随机串>\"，或把 local_listen 改回 127.0.0.1:19191。\n  \
                 （0.0.0.0 绑定的桩同网段谁都能花这台机器的引擎；这一条不能「先开着再说」。）",
                if local_token_env.trim().is_empty() {
                    DEFAULT_LOCAL_TOKEN_ENV
                } else {
                    local_token_env.trim()
                }
            ));
        }
        if local_enabled && local_host.parse::<std::net::IpAddr>().is_ok() {
            // 绑 0.0.0.0/:: 时令牌必须有——上面已判过，这里只挡「令牌有了但绑全网」的
            // 提醒：日志里说清楚哪些地址能连进来。
            if local_host == "0.0.0.0" || local_host == "::" {
                eprintln!(
                    "[stubd] 本机入口绑 {local_host}:{local_port}（全网卡）：\
                     已启用令牌鉴权（{}），请确认只有可信网段可达。",
                    local_token_env
                );
            }
        }

        // ---- 消费侧中继（桩 → 卫星 /v1/*）----
        // 只在这里把「开关 + 凭据变量名 + 超时」解析出来；**能不能真用**由 relay::from_config
        // 判（它才知道目录开没开、卫星能不能解析）。这里不报错，是为了让 --print-paths 这类
        // 离线诊断在没配 apikey 的机器上照样跑得通。
        let relay = pick(cli.relay.as_deref(), "STUB_RELAY", file.relay)
            .unwrap_or_else(|| DEFAULT_RELAY.to_string())
            .trim()
            .to_string();
        let relay_token_env = pick(
            cli.relay_token_env.as_deref(),
            "STUB_RELAY_TOKEN_ENV",
            file.relay_token_env,
        )
        .unwrap_or_else(|| DEFAULT_RELAY_TOKEN_ENV.to_string())
        .trim()
        .to_string();
        // 与本机入口令牌同规矩：明文只从环境变量读，不落配置文件。
        let relay_token = if relay_token_env.is_empty() {
            String::new()
        } else {
            env(&relay_token_env).unwrap_or_default().trim().to_string()
        };
        let relay_fallback_engine = match pick(
            cli.relay_fallback.as_deref(),
            "STUB_RELAY_FALLBACK",
            file.relay_fallback,
        )
        .map(|v| v.trim().to_ascii_lowercase())
        {
            None => true,
            Some(v) if v.is_empty() => true,
            Some(v) => {
                if matches!(v.as_str(), "auto" | "engine" | "on" | "true" | "1") {
                    true
                } else if matches!(v.as_str(), "off" | "none" | "false" | "0") {
                    false
                } else {
                    return Err(anyhow!(
                        "relay_fallback = {v:?} 不认识：写 auto（卫星排不出算力时退回本地引擎）\
                         或 off（卫星不行就直接报错，别用本机引擎糊过去）。"
                    ));
                }
            }
        };
        let relay_timeout_ms = cli
            .relay_timeout_ms
            .or_else(|| env("STUB_RELAY_TIMEOUT_MS").and_then(|v| v.trim().parse().ok()))
            .or(file.relay_timeout_ms)
            .unwrap_or(DEFAULT_RELAY_TIMEOUT_MS)
            .clamp(1_000, 3_600_000);

        Ok(Config {
            config_path: path,
            center_url,
            center_tunnel,
            link_secret,
            account,
            account_source,
            setup_key,
            setup_key_source,
            node_id,
            // 展示名默认留空：桩不编名字，中心也不兜底组名（历史上中心写过「账号 · 设备」）。
            // 没名字的档案在新中心按 node_id 显示；已登记的档案之后补一次 --name 就会被补上
            // （中心只给「还没有名字」的档案补名，不改已有名字），不用重装、不换 link_secret。
            // （以前默认 local-gpu，会让中心里一排机器都叫 local-gpu，分不清是谁的哪台）。
            name: node_name,
            engine: legacy.kind,
            api_key: legacy.api_key,
            api_key_source: legacy.api_key_source,
            channels,
            // **上报帧带不带渠道标签**只看配置是不是 `[[channels]]` 写的：顶层老键那一路
            // （名字叫 default）继续不带标签上线，中心和老卫星看到的是今天的样子。桩内部
            // 已经把它当成一条普通渠道（pick_channel 按 default 对号），只是不往外改协议。
            labeled: rows_from_channels,
            // 老键三个值 = 排在最前那一路（没配列表时它就是唯一那一路），
            // 所以 hello 帧与所有读 cfg.engine_base 的老代码一行都不用改。
            engine_base: legacy.base,
            max_concurrency,
            body_chunk_bytes: env("STUB_BODY_CHUNK_BYTES")
                .and_then(|v| v.parse().ok())
                .or(file.body_chunk_bytes)
                .unwrap_or(32 * 1024),
            ledger_path: env("STUB_LEDGER_PATH")
                .or(file.ledger_path)
                .unwrap_or_else(|| {
                    state_dir()
                        .join("ledger.jsonl")
                        .to_string_lossy()
                        .to_string()
                }),
            advertise_interval_secs: env("STUB_ADVERTISE_INTERVAL")
                .and_then(|v| v.parse().ok())
                .or(file.advertise_interval_secs)
                .unwrap_or(15),
            // 节点级一份 + 每路引擎各一份，拼起来按最长前缀匹配（文档 09 §5）。
            model_alias: merged_alias,
            // 供给目录 = 引擎自己列出的模型，默认全部广播（含云端代跑、闭源、
            // 订阅转 API）。平台不判断「是否本地算力」——那是定价/SLA/质量信号的职责。
            // 引擎级还各有一份收窄名单，两层的交集在 session.rs 里算（文档 09 §5）。
            model_allow: node_allow,
            model_deny: node_deny,
            engine_timeout_ms,

            group: pick(cli.group.as_deref(), "STUB_GROUP", file.group).unwrap_or_default(),
            weight: pick_i64(cli.weight, "STUB_WEIGHT", file.weight).unwrap_or(0),
            priority: pick_i64(cli.priority, "STUB_PRIORITY", file.priority).unwrap_or(0),
            tags: pick(cli.tags.as_deref(), "STUB_TAGS", file.tags)
                .unwrap_or_else(|| "satnet".to_string()),
            device: node_device.clone(),
            vram_mb: node_vram_mb,

            cold_start_ms: node_cold_start_ms,
            sla_ttft_ms: node_sla_ttft_ms,
            dir_trust_keys,
            dir_cache,
            dir_center_base,
            dir_stale_grace_secs,
            dir_refresh_secs,
            dir_enabled,
            local_enabled,
            local_listen: format!("{local_host}:{local_port}"),
            local_cert,
            local_key,
            local_token_env,
            local_token,
            local_warn_days,
            sat_max_connections,
            allow_self_update,
            self_update_restart,
            state_dir: state_dir().to_string_lossy().to_string(),
            ca_file,
            relay,
            relay_token_env,
            relay_token,
            relay_fallback_engine,
            relay_timeout_ms,
        })
        // 冷启动预算的「省略时取默认值」不在这里做：Engine::cold_budget() 与报告帧各自都有
        // 那一句 fallback，两处都填 0 反而是今天的语义（引擎侧对「不在显存里」的模型才用默认值）。
    }
}

#[cfg(test)]
mod tests {
    use super::{
        base_dirs_from, channel_ledger_path, identity_keys_in_sections, merge_aliases,
        parse_alias_list, replace_link_secret_text, Config, EngineSpec,
    };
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
        assert_eq!(
            state,
            std::path::PathBuf::from("/home/u/.local/share/stubd")
        );
        assert_eq!(src, "XDG");
        assert!(!fb);

        let (cfg, state, src, fb) = base_dirs_from("linux", &lookup(&[("HOME", "/home/u")]));
        assert_eq!(cfg, std::path::PathBuf::from("/home/u/.config/stubd"));
        assert_eq!(
            state,
            std::path::PathBuf::from("/home/u/.local/share/stubd")
        );
        assert_eq!(src, "HOME");
        assert!(!fb);
    }

    #[test]
    fn windows_prefers_appdata_over_home() {
        // Windows 服务/计划任务里常见：HOME 缺失，只有 APPDATA/LOCALAPPDATA。
        let (cfg, state, src, fb) = base_dirs_from(
            "windows",
            &lookup(&[
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
                ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
            ]),
        );
        assert_eq!(
            cfg,
            std::path::PathBuf::from(r"C:\Users\u\AppData\Roaming").join("stubd")
        );
        assert_eq!(
            state,
            std::path::PathBuf::from(r"C:\Users\u\AppData\Local").join("stubd")
        );
        assert_eq!(src, "APPDATA/LOCALAPPDATA");
        assert!(!fb);
    }

    #[test]
    fn windows_falls_back_to_userprofile_not_cwd() {
        let (cfg, state, src, fb) =
            base_dirs_from("windows", &lookup(&[("USERPROFILE", r"C:\Users\u")]));
        assert_eq!(
            cfg,
            std::path::PathBuf::from(r"C:\Users\u")
                .join("AppData")
                .join("Roaming")
                .join("stubd")
        );
        assert_eq!(
            state,
            std::path::PathBuf::from(r"C:\Users\u")
                .join("AppData")
                .join("Local")
                .join("stubd")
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
        assert_eq!(
            u,
            vec!["link_token".to_string(), "max_concurency".to_string()]
        );
        assert!(super::unknown_keys("center_url=\"ws://x\"\nlink_secret=\"s\"\n", true).is_empty());
    }

    /// 用后即焚的删除逻辑必须只删顶层那一行。
    /// 场景不是假想：装机脚本会把 setup_key 写进配置文件，登记成功后如果删错行
    /// （删了某个 `[[engine]]` 段里的同名键、或把 link_secret 一起带走），
    /// 结果是「登记成功了但引擎配置坏了 / 本机身份没了」——比不删更糟。
    #[test]
    fn strip_setup_key_removes_only_the_top_level_line() {
        let src = "link_secret = \"0123456789abcdef0123\"\nsetup_key = \"sk-abc\"\nengine_base = \"http://127.0.0.1:11434\"\n\n[[engine]]\nid = \"ollama\"\nsetup_key = \"engine-own-field-keep-me\"\n";
        let out = super::strip_setup_key_text("/etc/stubd/config.toml", src)
            .expect("顶层 setup_key 应被删掉");
        assert!(!out.contains("sk-abc"), "顶层 setup_key 还在：{out}");
        assert!(
            out.contains("link_secret = \"0123456789abcdef0123\""),
            "link_secret 被顺手删了：{out}"
        );
        assert!(
            out.contains("engine-own-field-keep-me"),
            "[[engine]] 段里的同名键不该被删：{out}"
        );
    }

    /// 没有可删的东西时必须返回 None —— 调用方据此不写文件。
    /// 否则每次启动都会重写一遍配置：一个只读挂载的配置文件会被这条路径莫名报错，
    /// 而「改过配置」的假象也会误导排查（mtime 变了）。
    #[test]
    fn strip_setup_key_reports_nothing_to_remove() {
        let src =
            "link_secret = \"0123456789abcdef0123\"\nengine_base = \"http://127.0.0.1:11434\"\n";
        assert!(super::strip_setup_key_text("/etc/stubd/config.toml", src).is_none());
    }

    #[test]
    fn strip_setup_key_handles_json_config() {
        let src = r#"{"link_secret":"0123456789abcdef0123","setup_key":"sk-abc"}"#;
        let out =
            super::strip_setup_key_text("/etc/stubd/config.json", src).expect("json 配置也要能删");
        assert!(!out.contains("sk-abc"), "json 里的 setup_key 还在：{out}");
        assert!(
            out.contains("0123456789abcdef0123"),
            "link_secret 不该被动：{out}"
        );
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
        assert!(fc
            .engine_base
            .as_deref()
            .unwrap_or("")
            .starts_with("http://"));
        // 示例配置不能再教人填 account：归属只来自 setup-key，account 已废弃。
        // 这条断言就是防止「文档退回旧写法」—— 装过机的人照着示例抄，示例写错就等于流程写错。
        assert!(
            fc.account.is_none(),
            "示例配置不该再出现有效的 account：归属由 setup-key 决定，account 已废弃"
        );
        // setup_key 不许在示例里占一行（连注释占位都不行）：安装器不写它、桩也不该读它。
        // 有人照示例抄、把占位取消注释 = 那枚能花钱的 key 落到盘上。示例只能教「怎么一次性给」。
        let setup_lines: Vec<&str> = text
            .lines()
            .filter(|l| {
                let t = l.trim().strip_prefix('#').unwrap_or(l.trim()).trim_start();
                t.starts_with("setup_key")
            })
            .collect();
        assert!(
            setup_lines.is_empty(),
            "示例配置不该给 setup_key 留行（含注释占位）：{setup_lines:?}"
        );
        assert!(
            text.contains("--setup-key") && text.contains("SATNET_SETUP_KEY"),
            "示例必须写清 setup-key 只能从命令行/环境变量给一次"
        );
    }

    /// 登记走的是**中心 web**，配置里存的却是隧道地址：这两者的换算必须可测。
    /// 装错一个字母，桩首次开机就联系不上中心，而那份配置看起来完全正常。
    #[test]
    fn enroll_base_is_derived_from_the_tunnel_url() {
        assert_eq!(
            super::enroll_http_base("wss://sat.example:19191/satnet/tunnel"),
            "https://sat.example:19191"
        );
        assert_eq!(
            super::enroll_http_base("ws://127.0.0.1:19191/satnet/tunnel"),
            "http://127.0.0.1:19191"
        );
        // 已经写成 http(s) 的配置原样能用（有人直接把 center_url 填成 web 地址）
        assert_eq!(
            super::enroll_http_base("https://x.ei.ac.cn"),
            "https://x.ei.ac.cn"
        );
        // 认不出的协议**原样返回**而不是瞎猜一个：宁可让日志里出现那条真 URL
        assert_eq!(
            super::enroll_http_base("socks://h:1/satnet/tunnel"),
            "socks://h:1/satnet/tunnel"
        );
    }

    /// 引擎列表的两条硬规矩：声明顺序 = 撞名裁决顺序（不能随引擎重启快慢变），
    /// 以及老键与列表并存时老键那一路排最前（老中心的渠道类型因此不因「加了列表」而变）。
    #[test]
    fn engine_order_is_declaration_order_and_legacy_keys_come_first() {
        let fc: super::FileConfig = toml::from_str(
            r#"
            engine_base = "http://127.0.0.1:8080/v1"
            [[channels]]
            id = "local"
            base = "http://127.0.0.1:8080/v1"
            [[channels]]
            id = "vendor"
            base = "https://api.vendor.example/v1"
            "#,
        )
        .expect("[[channels]] 表数组必须能解析");
        assert_eq!(fc.channels.len(), 2);
        assert_eq!(fc.channels[0].engine.id.as_deref(), Some("local"));
        assert_eq!(
            fc.channels[1].engine.base.as_deref(),
            Some("https://api.vendor.example/v1"),
            "https 引擎是接第三方 API 的硬前缀，解析层不能把它挑掉"
        );
    }

    /// 同一个网关挂两路不同 key 是合法用法（配额分开），不能因为 base 相同就报错。
    #[test]
    fn same_base_twice_with_two_keys_is_legal() {
        let fc: super::FileConfig = toml::from_str(
            r#"
            [[channels]]
            id = "team-a"
            base = "https://api.vendor.example/v1"
            api_key = "sk-a"
            [[channels]]
            id = "team-b"
            base = "https://api.vendor.example/v1"
            api_key = "sk-b"
            "#,
        )
        .expect("重复 base 必须能解析");
        assert_eq!(fc.channels.len(), 2);
    }

    /// 引擎级密钥**不继承**节点级 api_key：节点级那把多半是本地 llama-server 的 --api-key，
    /// 继承了就会被当 Bearer 发给第三方 host。这条是安全边界，必须有测试钉着。
    #[test]
    fn engine_key_does_not_inherit_the_node_key() {
        let fc: super::FileConfig = toml::from_str(
            r#"
            api_key = "sk-local-llama"
            [[channels]]
            id = "vendor"
            base = "https://api.vendor.example/v1"
            "#,
        )
        .expect("解析");
        assert!(
            fc.channels[0].engine.api_key.is_none(),
            "列表里没写密钥就必须是 None"
        );
    }

    /// 密钥写进文件会被备份/截图带走，所以列表里推荐写变量名。
    #[test]
    fn api_key_env_is_a_name_not_a_value() {
        let fc: super::FileConfig = toml::from_str(
            r#"
            [[channels]]
            id = "vendor"
            base = "https://api.vendor.example/v1"
            api_key_env = "VENDOR_KEY"
            "#,
        )
        .expect("api_key_env 必须能解析");
        assert_eq!(
            fc.channels[0].engine.api_key_env.as_deref(),
            Some("VENDOR_KEY")
        );
        assert!(fc.channels[0].engine.api_key.is_none());
    }

    /// 示例配置是用户照着抄的那份：表数组形态、https 一路、api_key_env 都要在里面，
    /// 否则文档与代码会各漂各的。
    #[test]
    fn shipped_example_shows_the_engines_table() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging/config.example.toml");
        let text = std::fs::read_to_string(path).expect("示例配置必须随仓库存在");
        let fc: super::FileConfig = toml::from_str(&text).expect("示例配置必须能解析");
        assert!(
            fc.channels.is_empty(),
            "示例默认仍走老键单引擎：[[channels]] 只做注释里的样子，免得新手一上来就配两套"
        );
        let commented = text.contains("[[channels]]") && text.contains("https://");
        assert!(commented, "示例里要能看到 [[channels]] 与 https 引擎的写法");
    }

    // ================= 引擎列表（[[channels]]）=================
    // 这一组测试钉的是设计里那几条「不照做就会出错」的规则：声明顺序 = 撞名裁决顺序、
    // 引擎级密钥不继承节点级、坏一路只丢一路、硬件标注只给第一路。

    /// 写一份临时配置并解析。目录用进程号隔开，测试之间不互相踩。
    fn resolve_toml(tag: &str, body: &str, extra: &[&str]) -> anyhow::Result<Config> {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!(
            "stubd-engines-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("config.toml");
        std::fs::write(&file, body).expect("写临时配置");
        let mut argv = vec!["stubd", "--config", file.to_str().unwrap()];
        argv.extend_from_slice(extra);
        let cli = super::Cli::parse_from(argv);
        let r = super::Config::resolve(&cli);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    const SECRET: &str = "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\n";

    #[test]
    fn engines_table_keeps_declaration_order_and_per_engine_fields() {
        let cfg = resolve_toml(
            "order",
            &format!(
                "{SECRET}
                 [[channels]]
                 id = \"vendor\"
                 kind = \"openai\"
                 base = \"https://api.vendor.example/v1\"
                 api_key = \"sk-vendor\"
                 timeout_ms = 30000
                 max_concurrency = 1
                 prefix = \"vendor\"
                 model_allow = \"gpt-4o-mini, gpt-4o \"
                 [[channels]]
                 id = \"local\"
                 base = \"http://127.0.0.1:8080/v1\"
                 device = \"GTX 1080 8GB\"
                 vram_mb = 8192"
            ),
            &[],
        )
        .expect("两路引擎应能解析");
        assert_eq!(cfg.channels.len(), 2);
        // 顺序就是文件里的声明顺序，不是「谁先应答」
        assert_eq!(cfg.channels[0].engine.id, "vendor");
        assert_eq!(cfg.channels[1].engine.id, "local");
        assert_eq!(cfg.channels[0].engine.kind, "openai");
        assert_eq!(cfg.channels[0].engine.api_key, "sk-vendor");
        assert_eq!(
            cfg.channels[0].engine.api_key_source,
            "config file [[channels]]"
        );
        assert_eq!(
            cfg.channels[0].engine.timeout_ms, 30000,
            "引擎级 timeout 覆盖节点级"
        );
        assert_eq!(cfg.channels[0].engine.max_concurrency, 1, "这一路自己的闸");
        assert_eq!(
            cfg.channels[0].engine.prefix, "vendor/",
            "prefix 自动补尾斜杠"
        );
        assert_eq!(
            cfg.channels[0].engine.model_allow,
            vec!["gpt-4o-mini", "gpt-4o"]
        );
        // 没写标量的那一路用内置缺省（90s）；而 cfg 上那两个标量跟着「真正执行的那一路」走，
        // 因为 hello/capacity 帧得说出实际生效的闸（见 node_level_scalars_follow_the_engine_in_use）
        assert_eq!(cfg.channels[1].engine.timeout_ms, 90_000);
        assert_eq!(
            cfg.engine_timeout_ms, 30_000,
            "帧里的超时 = 正在执行那一路的超时"
        );
        assert_eq!(
            cfg.max_concurrency, 1,
            "帧里的并发上限 = 正在执行那一路的闸"
        );
        // describe() 给人看，永远不带密钥值：这行会被贴进工单
        let d = cfg.channels[0].engine.describe();
        assert!(d.contains("key=set") && !d.contains("sk-vendor"), "{d}");
    }

    /// 只有第一路继承节点级硬件标注。拿本机显存去标一路云 API，中心的 SLA 评分就会
    /// 把那一路当本地卡来比，比出来的是错的。
    #[test]
    fn hardware_labels_only_inherit_into_the_first_engine() {
        let cfg = resolve_toml(
            "hw",
            &format!(
                "{SECRET}
                 device = \"GTX 1080 8GB\"
                 vram_mb = 8192
                 [[channels]]
                 id = \"a\"
                 base = \"http://127.0.0.1:8080/v1\"
                 [[channels]]
                 id = \"b\"
                 base = \"https://api.vendor.example/v1\""
            ),
            &[],
        )
        .expect("解析");
        assert_eq!(cfg.channels[0].engine.vram_mb, 8192);
        assert_eq!(cfg.channels[1].engine.vram_mb, 0, "第二路不该带上本机显存");
        assert!(cfg.channels[1].engine.device.is_empty());
    }

    /// 引擎级密钥不继承节点级那把 —— 节点级的多半是本地 llama-server 的 --api-key，
    /// 继承了就会被当 Bearer 发给第三方域名。
    #[test]
    fn engine_key_never_inherits_the_node_key() {
        let cfg = resolve_toml(
            "key",
            &format!(
                "{SECRET}
                 api_key = \"sk-local-llama\"
                 engine_base = \"http://127.0.0.1:8080/v1\"
                 [[channels]]
                 id = \"vendor\"
                 base = \"https://api.vendor.example/v1\""
            ),
            &[],
        )
        .expect("解析");
        // 老键合成一路排在最前，带着节点级那把
        assert_eq!(cfg.channels[0].engine.id, "default");
        assert!(cfg.channels[0].engine.from_legacy_keys);
        assert_eq!(cfg.channels[0].engine.api_key, "sk-local-llama");
        // 列表里那一路没写密钥 = 没有密钥，不是「跟着节点级走」
        let vendor = cfg
            .channels
            .iter()
            .map(|c| &c.engine)
            .find(|e| e.id == "vendor")
            .expect("vendor 在");
        assert_eq!(vendor.api_key, "", "引擎级 api_key 不得继承节点级");
        assert_eq!(vendor.api_key_source, "unset");
    }

    /// 密钥写进文件会被备份/截图带走，所以支持只写变量名。
    #[test]
    fn api_key_env_reads_the_named_variable() {
        let var = "STUB_TEST_ENGINE_KEY_ENV";
        // 测试进程内设置环境变量：变量名唯一，且读完就删
        std::env::set_var(var, "sk-from-env");
        let cfg = resolve_toml(
            "envkey",
            &format!(
                "{SECRET}
                 [[channels]]
                 id = \"vendor\"
                 base = \"https://api.vendor.example/v1\"
                 api_key_env = \"{var}\""
            ),
            &[],
        )
        .expect("解析");
        assert_eq!(cfg.channels[0].engine.api_key, "sk-from-env");
        assert_eq!(cfg.channels[0].engine.api_key_source, "api_key_env");
        std::env::remove_var(var);

        // 变量没设上时这一路不带密钥，但**不能**退回去用节点级那把
        let cfg2 = resolve_toml(
            "envkey-missing",
            &format!(
                "{SECRET}
                 api_key = \"sk-local-llama\"
                 [[channels]]
                 id = \"vendor\"
                 base = \"https://api.vendor.example/v1\"
                 api_key_env = \"{var}\""
            ),
            &[],
        )
        .expect("解析");
        let vendor = cfg2
            .channels
            .iter()
            .map(|c| &c.engine)
            .find(|e| e.id == "vendor")
            .expect("vendor 在");
        assert_eq!(vendor.api_key, "");
    }

    /// `--print-engines` 那一行是给人贴进工单的：变量名要打得出来（不然不知道去哪台 unit 找），
    /// 值一个字符都不能漏。
    #[test]
    fn describe_names_the_env_variable_but_never_its_value() {
        let var = "STUB_TEST_DESCRIBE_ENV";
        std::env::set_var(var, "sk-must-not-be-printed");
        let cfg = resolve_toml(
            "describe-env",
            &format!(
                "{SECRET}
                 [[channels]]
                 id = \"vendor\"
                 base = \"https://api.vendor.example/v1\"
                 api_key_env = \"{var}\""
            ),
            &[],
        )
        .expect("解析");
        std::env::remove_var(var);
        let d = cfg.channels[0].engine.describe();
        assert!(d.contains(&format!("set(env={var})")), "得点名变量：{d}");
        assert!(!d.contains("sk-must-not-be-printed"), "密钥漏进输出了：{d}");
    }

    /// 中心是按 hello/capacity 帧里的数字排队的。若帧里报节点级 `max_concurrency=4`、
    /// 桩里却按引擎级 `max_concurrency=1` 放行，多进来的三路只会吃 429 再被中心重试一遍。
    /// 所以帧里说的必须等于真正执行的那道闸——这一版执行的就是排在最前那一路。
    #[test]
    fn node_level_scalars_follow_the_engine_in_use() {
        let cfg = resolve_toml(
            "gate",
            &format!(
                "{SECRET}
                 max_concurrency = 4
                 engine_timeout_ms = 90000
                 device = \"GTX 1080 8GB\"
                 [[channels]]
                 id = \"vendor\"
                 base = \"https://api.vendor.example/v1\"
                 max_concurrency = 1
                 timeout_ms = 180000
                 device = \"租的 API\"
                 [[channels]]
                 id = \"local\"
                 base = \"http://127.0.0.1:8080/v1\""
            ),
            &[],
        )
        .expect("解析");
        assert_eq!(cfg.channels[0].engine.id, "vendor");
        assert_eq!(cfg.max_concurrency, 1, "帧里的并发上限得等于真正执行的闸");
        assert_eq!(cfg.engine_timeout_ms, 180000);
        assert_eq!(cfg.device, "租的 API");
    }

    // ================= 渠道（[[channels]]：一段 = 一路引擎 = 一份身份）=================
    // 这一组钉的是「改名升级不换身份」和「两段绝不共用一枚身份」——两条都直接决定
    // 中心那侧看到的是一条档案还是几条档案、账接不接得上。

    fn dir_of(path: &str) -> std::path::PathBuf {
        std::path::Path::new(path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    }

    /// 与 `resolve_toml` 同逻辑，但**不删临时目录**：非主渠道没写 link_secret 时会在
    /// 配置旁边生成一枚身份文件，那些断言要在文件还在的时候做。
    fn resolve_channels_keep_dir(tag: &str, body: &str) -> (Config, std::path::PathBuf) {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!(
            "stubd-channels-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("config.toml");
        std::fs::write(&file, body).expect("写临时配置");
        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::Config::resolve(&cli).expect("解析");
        (cfg, dir)
    }

    /// `[[engines]]` 这个段名**已删除**（它写的就是 `[[channels]]` 现在写的东西）。撞见它不猜、
    /// 也不"兼容收下"：一份文件里两种段名并存时，谁生效没有答案。点名 + 给出改名方法。
    #[test]
    fn the_retired_engines_section_says_rename_it() {
        // 写成表数组
        let err = resolve_toml(
            "retired-array",
            &format!(
                "{SECRET}\n[[engines]]\nbase = \"http://127.0.0.1:8080/v1\"\n[[engines]]\nbase = \"http://127.0.0.1:8081/v1\"\n"
            ),
            &[],
        )
        .expect_err("[[engines]] 已经删掉，必须拒绝启动而不是兼容收下");
        let msg = err.to_string();
        assert!(msg.contains("[[engines]]"), "{msg}");
        assert!(msg.contains("现在的名字是 [[channels]]"), "{msg}");
        // 这两串与 packaging/tests/channels-config.sh 里 grep 的是**同一句措辞**（脚本查
        // 「整段改名」「改名前后 link_secret 不变」）：桩升级时操作员读的就是屏幕上这一行，
        // 单测与装机脚本各查一套措辞，改文案时只会红一边，另一边继续发错的话。
        assert!(msg.contains("整段改名成"), "{msg}");
        assert!(msg.contains("改名前后 link_secret 不变"), "{msg}");
        // 写成一个方括号（单表）同样点名，不能掉进 serde 的「invalid type」里
        let err = resolve_toml(
            "retired-table",
            &format!("{SECRET}\n[engines]\nbase = \"http://127.0.0.1:8080/v1\"\n"),
            &[],
        )
        .expect_err("[engines] 单表也必须点名");
        assert!(
            err.to_string().contains("现在的名字是 [[channels]]"),
            "{err}"
        );
    }

    /// 单表写法（`[channels]`）的那句提示要精确：serde 只会说「invalid type: map, expected a
    /// sequence」，不告诉人该改哪儿。
    #[test]
    fn a_channels_section_written_as_a_table_says_so() {
        let err = resolve_toml(
            "shape",
            &format!("{SECRET}\n[channels]\nbase = \"http://127.0.0.1:8080/v1\"\n"),
            &[],
        )
        .expect_err("单表写法应该报错");
        let msg = err.to_string();
        assert!(msg.contains("表数组 [[channels]]"), "{msg}");
    }

    /// **一台桩一份身份**：`[[channels]]` 多写一段不会多一个身份。
    /// `ChannelSpec` 里根本没有 `link_secret` 字段 —— 编译期就断掉「给渠道发密钥」这条路。
    /// 这一段钉的是改名升级与台账：主渠道沿用顶层 name（中心档案名不变），
    /// 台账按渠道分文件（append 写，两路追同一文件会交错行）。
    #[test]
    fn channels_share_the_stub_identity_and_split_ledgers() {
        let (cfg, dir) = resolve_channels_keep_dir(
            "two",
            &format!(
                "{SECRET}name = \"box-a\"\n[[channels]]\nid = \"local\"\nbase = \"http://127.0.0.1:8080/v1\"\n[[channels]]\nid = \"vendor\"\nbase = \"https://api.vendor.example/v1\"\n"
            ),
        );
        assert_eq!(cfg.channels.len(), 2);
        let (a, b) = (&cfg.channels[0], &cfg.channels[1]);
        assert_eq!(
            (a.id.as_str(), b.id.as_str()),
            ("local", "vendor"),
            "渠道之间平等：声明顺序就是顺序，没有谁是「主渠道」"
        );
        assert_eq!(a.name, "box-a", "主渠道沿用顶层 name（中心档案名不变）");
        assert_eq!(b.name, "box-a#vendor", "非主段名字可猜出是同机另一路");
        assert!(cfg.labeled(), "[[channels]] 写的配置带渠道标签");
        // 台账：主渠道沿用原文件，非主段各自一份
        let base = cfg.ledger_path.clone();
        assert_eq!(cfg.ledger_path_for(a), base, "主渠道台账不换文件");
        let other = cfg.ledger_path_for(b);
        assert_ne!(other, base);
        assert!(other.contains("vendor"), "{other}");
        // 一台桩只有一枚身份：不生成 channels/ 目录，也不该多出一枚密钥
        assert!(
            !dir_of(cfg.config_path.as_str()).join("channels").exists(),
            "渠道不带身份，不该生成身份文件"
        );
        assert_ne!(
            channel_ledger_path(&base, "vendor", false),
            base,
            "非主渠道必然分文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 在 `[[channels]]` 里写 `link_secret` = 把一台桩当两台用。中心按 link_secret 认**桩**
    /// （节点档案），渠道只是这条节点下面的一路上游；这一行不会换来第二条档案，只会换来
    /// 一个「以为有两条」的运维。**直接停**：静默忽略是最坏的处理。
    #[test]
    fn link_secret_inside_a_channel_section_is_fatal() {
        for key in ["link_secret", "secret_file"] {
            let err = resolve_toml(
                "identity-in-channel",
                &format!(
                    "{SECRET}name = \"box-a\"\n[[channels]]\nid = \"a\"\nbase = \"http://127.0.0.1:8080/v1\"\n[[channels]]\nid = \"b\"\nbase = \"http://127.0.0.1:8081/v1\"\n{key} = \"0123456789abcdef0123\"\n"
                ),
                &[],
            )
            .expect_err("渠道段里写身份应该拒绝启动");
            let msg = err.to_string();
            assert!(msg.contains("渠道不带身份"), "{key}: {msg}");
            assert!(msg.contains(key), "{key}: {msg}");
            assert!(msg.contains("两个桩进程"), "{key}: {msg}");
        }
    }

    /// 声明顺序 = 撞名裁决顺序，且每一路都是这个桩的一条渠道（身份仍是顶层那枚）。
    #[test]
    fn channel_rows_keep_declaration_order_and_one_identity() {
        let (cfg, dir) = resolve_channels_keep_dir(
            "legacy",
            &format!(
                "{SECRET}name = \"box-a\"\n[[channels]]\nid = \"vendor\"\nbase = \"https://api.vendor.example/v1\"\n[[channels]]\nid = \"local\"\nbase = \"http://127.0.0.1:8080/v1\"\n"
            ),
        );
        assert_eq!(cfg.channels.len(), 2);
        assert_eq!(
            cfg.channels[0].id, "vendor",
            "声明顺序 = 主渠道优先 = 撞名裁决顺序"
        );
        assert_eq!(
            cfg.channels[1].id, "local",
            "第二段就是第二段：渠道之间平等，没有「主渠道」那种隐含层级"
        );
        assert_eq!(
            cfg.channels[1].name, "box-a#local",
            "名字只是日志用，身份仍是同一枚"
        );
        assert!(cfg.labeled(), "[[channels]] 写的配置带渠道标签");
        assert_ne!(
            cfg.ledger_path_for(&cfg.channels[1]),
            cfg.ledger_path.clone(),
            "非主渠道的台账必然另起一份"
        );
        // 老配置升级后**不能**在配置旁边凭空多出一个身份文件：那等于替 provider 建了一台
        // 他从没要求过的节点。
        assert!(
            !dir_of(cfg.config_path.as_str()).join("channels").exists(),
            "旧写法不该生成 channels/ 目录"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **一段没写 id**：自动叫 `default`，并且它就是占用台账基路径、沿用顶层名字的那一路。
    /// 「渠道名字 default」和「台账里的 default」必须是同一个东西 —— 否则运维要对着两个名字
    /// 去找同一个文件。
    #[test]
    fn a_single_channel_without_an_id_becomes_default() {
        let (cfg, dir) = resolve_channels_keep_dir(
            "no-id-one",
            &format!(
                "{SECRET}name = \"box-a\"\n[[channels]]\nbase = \"http://127.0.0.1:8080/v1\"\n"
            ),
        );
        assert_eq!(cfg.channels.len(), 1);
        let ch = &cfg.channels[0];
        assert_eq!(ch.id, "default", "省略 id 的那一段自动叫 default");
        assert_eq!(
            ch.name, "box-a",
            "default 这一路沿用顶层名字（中心档案名不变）"
        );
        assert_eq!(
            cfg.ledger_path_for(ch),
            cfg.ledger_path,
            "default 的台账就是 ledger_path 原值，不另起文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **两段都没写 id**：直接停。中心按 `node + 渠道 id` 给每一路记账，两条没名字的渠道会
    /// 撞成同一条档案，两笔钱记成一笔。猜一个名字 = 把别人的账记到这条上。
    #[test]
    fn two_channels_without_ids_stop_the_stub() {
        let err = resolve_toml(
            "no-id-two",
            &format!(
                "{SECRET}name = \"box-a\"\n[[channels]]\nbase = \"http://127.0.0.1:8080/v1\"\n[[channels]]\nbase = \"http://127.0.0.1:8081/v1\"\n"
            ),
            &[],
        )
        .expect_err("两段都没写 id 应该拒绝启动");
        let msg = err.to_string();
        assert!(msg.contains("没写 id"), "{msg}");
        assert!(msg.contains("2 段"), "{msg}");
        assert!(msg.contains("default"), "{msg}");
    }

    /// `default` **写在后面**也一样：占用台账基路径的是名字叫 `default` 的那一路，不是第一段。
    /// 「谁排第一」决定不了钱的落点，名字才决定 —— 渠道之间没有主次。
    #[test]
    fn the_default_path_owns_the_ledger_base_whatever_its_position() {
        let (cfg, dir) = resolve_channels_keep_dir(
            "default-last",
            &format!(
                "{SECRET}name = \"box-a\"\n[[channels]]\nid = \"local\"\nbase = \"http://127.0.0.1:8080/v1\"\n[[channels]]\nid = \"default\"\nbase = \"http://127.0.0.1:8081/v1\"\n"
            ),
        );
        assert_eq!(cfg.channels.len(), 2);
        let (first, second) = (&cfg.channels[0], &cfg.channels[1]);
        assert_eq!(
            cfg.ledger_path_for(second),
            cfg.ledger_path,
            "default 那一路的台账不换文件"
        );
        assert_ne!(
            cfg.ledger_path_for(first),
            cfg.ledger_path,
            "另一路各自一份，两路不能 append 到同一个文件"
        );
        assert_eq!(second.name, "box-a", "沿用顶层名字的也是 default 那一路");
        assert_eq!(first.name, "box-a#local", "另一路的名字看得出是同机另一条");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 身份字段写在 `[[channels]]` 里会被 serde 静默丢掉 —— 「以为单独建档，其实没有」。
    /// `[[channels]]` 段里写身份同样致命。中心按 link_secret 认桩，
    /// 写在这里换不来「这一路单独建档」，只会多出一个以为有两路的运维。
    #[test]
    fn identity_keys_in_sections_are_fatal() {
        let text = format!(
            "{SECRET}[[channels]]\nbase = \"http://127.0.0.1:8080/v1\"\nlink_secret = \"0123456789abcdef0123\"\n"
        );
        let hit = identity_keys_in_sections(&text, true)
            .into_iter()
            .find(|k| k.starts_with("channels[0].link_secret"))
            .expect("该点名 channels 段里的身份字段");
        assert!(hit.contains("link_secret"), "{hit}");
        let err = resolve_toml("identity-in-section", &text, &[])
            .expect_err("渠道段里写身份应该拒绝启动");
        let msg = err.to_string();
        assert!(msg.contains("渠道不带身份"), "{msg}");
        assert!(msg.contains("两个桩进程"), "{msg}");
    }

    /// 节点级 link_secret 是合法写法，不能被上面那条误伤。
    #[test]
    fn node_level_identity_is_not_flagged() {
        let text = format!("{SECRET}[[channels]]\nbase = \"http://127.0.0.1:8080/v1\"\n");
        assert!(identity_keys_in_sections(&text, true).is_empty());
    }
    /// 「一个能用的引擎都没有」是致命错误；但 --print-engines 是诊断开关，
    /// 配置写坏时恰恰要靠它看清坏在哪，所以那种模式下放行。
    #[test]
    fn no_usable_engine_is_fatal_unless_diagnosing() {
        let body = format!("{SECRET}");
        let err = resolve_toml("none", &body, &[]).expect_err("没有引擎就该拒绝启动");
        let msg = err.to_string();
        assert!(msg.contains("一个能用的渠道都没有"), "{msg}");
        assert!(msg.contains("engine_base"), "{msg}");
        let cfg = resolve_toml("none-diag", &body, &["--print-engines"])
            .expect("--print-engines 必须能在坏配置上跑");
        assert!(cfg.channels.is_empty());
    }

    /// 一路写坏不该拖死整台桩：坏的那一路点名丢弃，其余照跑（多路里塞了个手抖的 URL 很常见）。
    #[test]
    fn one_bad_engine_does_not_kill_the_others() {
        let cfg = resolve_toml(
            "bad",
            &format!(
                "{SECRET}
                 [[channels]]
                 id = \"typo\"
                 base = \"not-a-url\"
                 [[channels]]
                 id = \"ftp\"
                 base = \"ftp://127.0.0.1:21\"
                 [[channels]]
                 id = \"good\"
                 base = \"http://127.0.0.1:8080/v1\""
            ),
            &[],
        )
        .expect("至少留一路可用的");
        let ids: Vec<&str> = cfg.channels.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["good"], "两路非法的都应被丢掉，且各自点过名");
    }

    /// id 要进日志、进报错，还可能拼进对外模型名前缀，所以只认 [a-z0-9_-]；
    /// 写歪了就换字符，重复了就加序号 —— 都不该让整机起不来。
    #[test]
    fn engine_ids_are_sanitized_and_deduped() {
        let cfg = resolve_toml(
            "ids",
            &format!(
                "{SECRET}
                 [[channels]]
                 id = \"My Local GPU!\"
                 base = \"http://127.0.0.1:8080/v1\"
                 [[channels]]
                 id = \"My Local GPU!\"
                 base = \"http://127.0.0.1:8081/v1\"
                 [[channels]]
                 base = \"http://127.0.0.1:8082/v1\""
            ),
            &[],
        )
        .expect("解析");
        let ids: Vec<&str> = cfg.channels.iter().map(|c| c.id.as_str()).collect();
        // 没写 id 的那一段叫 default，不叫 e3：id 是中心给这一路记账的键，按位置起名会让
        // 用户挪动一段顺序就把一整本台账挪到另一个键上。多段缺 id 是直接报错（见上面的规则），
        // 所以这里只有一段能落到 default。
        assert_eq!(
            ids,
            vec!["my-local-gpu", "my-local-gpu-2", "default"],
            "{ids:?}"
        );
    }

    /// 只留着 `engine = "auto"`、一个 base 都没有：不合成幽灵渠道。
    /// 0.1.31 的装机配置就是这个形状（节点级 engine 是示例带出来的，引擎实际在 [[channels]] 里）。
    /// 以前这一步会先造一路 id=default、base="" 的渠道，再被 URL 校验丢掉，白刷两句警告；
    /// 现在它压根不出现，配置里写了几路就是几路。
    #[test]
    fn a_lone_kind_key_without_base_does_not_become_a_phantom_channel() {
        let cfg = resolve_toml(
            "kind_only",
            &format!(
                "{SECRET}
                 engine = \"auto\"
                 [[channels]]
                 id = \"local\"
                 base = \"http://127.0.0.1:8080/v1\""
            ),
            &[],
        )
        .expect("解析");
        let ids: Vec<&str> = cfg.channels.iter().map(|c| c.engine.id.as_str()).collect();
        assert_eq!(ids, vec!["local"], "{ids:?}");
        assert!(
            !cfg.channels[0].engine.from_legacy_keys,
            "这一路是老键合成的？"
        );
    }

    /// 别名表：节点级一份 + 每路一份，同一对外前缀以引擎级为准。
    /// 引擎级别名两种写法都得收。只认字符串时，写成 TOML 表会得到
    /// `invalid type: map, expected a string`，而那恰恰是最自然的写法。
    #[test]
    fn engine_alias_accepts_both_the_string_and_the_table_form() {
        let via_table = resolve_toml(
            "alias_table",
            &format!(
                "{SECRET}
                 [[channels]]
                 base = \"http://127.0.0.1:8080/v1\"
                 model_alias = {{ \"gpt-4o-mini\" = \"vendor-4o-mini\", \"llama3:8b\" = \"l3\" }}"
            ),
            &[],
        )
        .expect("表形状的别名应能解析");
        assert_eq!(
            via_table.channels[0].engine.model_alias,
            vec![
                ("gpt-4o-mini".to_string(), "vendor-4o-mini".to_string()),
                ("llama3:8b".to_string(), "l3".to_string())
            ]
        );
        let via_string = resolve_toml(
            "alias_str",
            &format!(
                "{SECRET}
                 [[channels]]
                 base = \"http://127.0.0.1:8080/v1\"
                 model_alias = \"gpt-4o-mini=vendor-4o-mini, llama3:8b=l3\""
            ),
            &[],
        )
        .expect("字符串形状的别名应能解析");
        assert_eq!(
            via_string.channels[0].engine.model_alias,
            via_table.channels[0].engine.model_alias
        );

        // 引擎级别名压过节点级同名条目（两种形状一样）
        let both = resolve_toml(
            "alias_both",
            &format!(
                "{SECRET}
                 model_alias = \"gpt-4o-mini=cheap-node-level\"
                 [[channels]]
                 base = \"http://127.0.0.1:8080/v1\"
                 model_alias = {{ \"gpt-4o-mini\" = \"vendor-4o-mini\" }}"
            ),
            &[],
        )
        .expect("两层别名应能合并");
        assert_eq!(
            both.model_alias,
            vec![("gpt-4o-mini".to_string(), "vendor-4o-mini".to_string())]
        );
    }

    #[test]
    fn alias_tables_merge_with_engine_level_winning() {
        let node = parse_alias_list("a=local-a,b=node-b");
        let mut e1 = EngineSpec::default();
        e1.model_alias = parse_alias_list("a=vendor-a,c=vendor-c");
        let merged = merge_aliases(&node, &[e1]);
        assert_eq!(
            merged,
            vec![
                ("a".to_string(), "vendor-a".to_string()),
                ("b".to_string(), "node-b".to_string()),
                ("c".to_string(), "vendor-c".to_string()),
            ],
            "引擎级覆盖同名前缀，其余保留"
        );
    }

    /// `[[channels]]` 是认识的键，不能被拼写检查念成拼错（否则每次启动都白警告一句）。
    /// `[engines]`（一个方括号）是最常见的手误：TOML 语法本身没毛病，serde 只丢来一句
    /// 「invalid type: map, expected a sequence」，看不出该改成什么。桩得自己补写法。
    #[test]
    fn channels_table_is_a_known_key() {
        assert!(super::unknown_keys("[[channels]]\nbase = \"http://x\"\n", true).is_empty());
        // 子表里的键也查：api_key 多打一个字母，过去是静默失效（密钥没带上、上游 401）
        assert_eq!(
            super::unknown_keys(
                "[[channels]]\nbase = \"http://x\"\napi_keyn = \"k\"\n[[channels]]\nbase = \"http://y\"\nprefx = \"p/\"\n",
                true
            ),
            vec!["channels[0].api_keyn".to_string(), "channels[1].prefx".to_string()]
        );
        // 旧段名不再被认识：它不会静默生效（真跑起来会撞上那条改名点名的报错），
        // 拼写检查这边也一并把它列成不认识的键。
        assert_eq!(
            super::unknown_keys("[[engines]]\nbase = \"http://x\"\n", true),
            vec!["engines".to_string()]
        );
        assert_eq!(
            super::unknown_keys("[enginez]\nbase = \"http://x\"\n", true),
            vec!["enginez".to_string()]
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
        // 带一路引擎：0.1.10 起「一个能用的引擎都没有」是致命错误，这个测试测的是中心地址兜底，
        // 别让引擎那关先拦下来。
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");

        let cli = super::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg =
            super::Config::resolve(&cli).expect("只给 link_secret + 引擎地址也该能解析出配置");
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
        assert!(
            !msg.contains("link_secret"),
            "别把权限问题说成令牌问题：{msg}"
        );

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
        std::fs::write(
            &file,
            [0x61u8, 0x3d, 0x22, 0xb6, 0xe0, 0xbf, 0xa8, 0x22, 0x0a],
        )
        .expect("写 GBK 配置");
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
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\napi_key = \"sk-from-file\"\nengine_base = \"http://127.0.0.1:11434\"\n",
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
        assert!(
            super::normalize_api_key("Bearer ").is_err(),
            "只剩 Bearer 也算传错了"
        );
        assert!(super::normalize_api_key("").unwrap().is_none(), "空 = 不配");
    }

    #[test]
    fn blank_env_values_do_not_count_as_set() {
        let (_, _, src, fb) = base_dirs_from(
            "windows",
            &lookup(&[("APPDATA", "  "), ("USERPROFILE", " ")]),
        );
        assert_eq!(src, "cwd");
        assert!(fb);
    }

    /// 本机直连入口（需求 1/9）：默认必须钉在 `127.0.0.1:19191`，
    /// 但测试/多实例要能换端口 —— 两条都得测，缺一条就会把「默认」和「可覆盖」
    /// 其中一个悄悄改掉。
    #[test]
    fn local_entry_defaults_to_19191_and_is_overridable() {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("stubd-local-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");
        let p = file.to_str().unwrap().to_string();

        let cfg = super::Config::resolve(&super::Cli::parse_from(["stubd", "--config", &p]))
            .expect("默认配置应能解析");
        assert_eq!(cfg.local_listen, super::DEFAULT_LOCAL_LISTEN);
        assert_eq!(
            cfg.local_listen, "127.0.0.1:19191",
            "对外端口口径就是 19191"
        );
        assert!(cfg.local_enabled, "默认开本机入口：桩的主用途是自用");
        assert_eq!(cfg.sat_max_connections, super::DEFAULT_SAT_MAX_CONNECTIONS);
        assert!(cfg.ca_file.is_none(), "默认不追加任何私有根");
        // 证书默认落状态目录，而不是仓库里某个固定文件（打包/多实例都靠这个）
        assert!(
            cfg.local_cert.ends_with("local-tls/leaf.crt"),
            "{}",
            cfg.local_cert
        );
        assert!(
            cfg.local_key.ends_with("local-tls/leaf.key"),
            "{}",
            cfg.local_key
        );

        // 覆盖：冒烟测试用临时端口，默认值本身不动
        let cfg2 = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--local-listen",
            "127.0.0.1:19401",
        ]))
        .expect("--local-listen 应能覆盖默认端口");
        assert_eq!(cfg2.local_listen, "127.0.0.1:19401");

        // 文件里的值也要生效（装成服务时没人敲命令行）
        let file2 = dir.join("config2.toml");
        std::fs::write(
            &file2,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\nengine_base = \"http://127.0.0.1:11434\"\nlocal_listen = \"127.0.0.1:19502\"\nsat_max_connections = 2\nca_file = \"/etc/ssl/certs/ca-certificates.crt\"\n",
        )
        .expect("写第二份配置");
        let p2 = file2.to_str().unwrap().to_string();
        let cfg3 = super::Config::resolve(&super::Cli::parse_from(["stubd", "--config", &p2]))
            .expect("文件里的 local_listen/sat_max_connections 应能解析");
        assert_eq!(cfg3.local_listen, "127.0.0.1:19502");
        assert_eq!(cfg3.sat_max_connections, 2);
        assert_eq!(
            cfg3.ca_file,
            Some(std::path::PathBuf::from(
                "/etc/ssl/certs/ca-certificates.crt"
            ))
        );
        // CLI 压过文件（同一台机器上临时改一次不必动配置）
        let cfg4 = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p2,
            "--local-listen",
            "127.0.0.1:19603",
            "--sat-max-connections",
            "1",
        ]))
        .expect("CLI 应能压过文件");
        assert_eq!(cfg4.local_listen, "127.0.0.1:19603");
        assert_eq!(cfg4.sat_max_connections, 1, "1 = 退回「只连一台」的旧行为");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 本机入口的三类配置错误必须**响**，不能被默认值悄悄吞掉：
    /// 拼错的 listen、绑全网段却没令牌、越界的隧道数。
    #[test]
    fn local_entry_rejects_dangerous_or_broken_settings() {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("stubd-local-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");
        let p = file.to_str().unwrap().to_string();

        // 1) 不是 host:port：以前这种会被默默当默认值，绑到没人预期的端口上
        let e = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--local-listen",
            "19191",
        ]))
        .err()
        .expect("`19191` 不是 host:port，必须报错");
        assert!(e.to_string().contains("host:port"), "错误要说清缺什么：{e}");

        // 2) 绑到非回环却没令牌：同网段谁都能花这台机器的引擎，不能「先开着再说」。
        //    token_env 指到一个必然不存在的变量名，避免被本机环境变量碰巧喂到。
        let e2 = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--local-listen",
            "0.0.0.0:19191",
            "--local-token-env",
            "STUB_LOCAL_TOKEN_DEFINITELY_UNSET_IN_TEST",
        ]))
        .err()
        .expect("绑 0.0.0.0 且无令牌必须拒绝启动");
        assert!(e2.to_string().contains("令牌"), "错误要指向缺令牌：{e2}");

        // 3) 显式关掉本机入口：绑全网段就不是问题（纯供给节点）
        let cfg = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--no-local",
            "--local-listen",
            "0.0.0.0:19191",
        ]))
        .expect("--no-local 时不该再要求令牌");
        assert!(!cfg.local_enabled);

        // 4) 隧道数越界：钳到 1..=8，而不是让配置里手抖的 99 真的去连 99 台
        let cfg2 = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--sat-max-connections",
            "99",
        ]))
        .expect("越界的 --sat-max-connections 应被钳住而不是报错");
        assert_eq!(cfg2.sat_max_connections, super::MAX_SAT_CONNECTIONS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ca_file`（需求 8）：追加信任根这件事容不得拼错路径 —— 相对路径与不存在的
    /// 文件都必须当场报错，不能启动后「连不上卫星」再让人猜。
    #[test]
    fn ca_file_must_be_absolute_and_exist() {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("stubd-ca-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"0123456789abcdef0123\"\naccount = \"t\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");
        let p = file.to_str().unwrap().to_string();

        let e = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--ca-file",
            "ca.pem",
        ]))
        .err()
        .expect("相对路径必须报错");
        assert!(
            e.to_string().contains("绝对路径"),
            "错误要说清要绝对路径：{e}"
        );

        let missing = dir.join("nope.pem");
        let e2 = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--ca-file",
            missing.to_str().unwrap(),
        ]))
        .err()
        .expect("不存在的 ca_file 必须报错");
        assert!(
            e2.to_string().contains("不存在"),
            "错误要说清文件不存在：{e2}"
        );

        let real = dir.join("ca.pem");
        std::fs::write(
            &real,
            "-----BEGIN CERTIFICATE-----\nxxxx\n-----END CERTIFICATE-----\n",
        )
        .expect("写假 CA");
        let cfg = super::Config::resolve(&super::Cli::parse_from([
            "stubd",
            "--config",
            &p,
            "--ca-file",
            real.to_str().unwrap(),
        ]))
        .expect("存在的绝对路径应能解析");
        assert_eq!(cfg.ca_file, Some(real.clone()));

        // 配了的键不该被当成拼错（否则每次加功能都要顺手补 KNOWN_KEYS）
        let text = format!("link_secret = \"0123456789abcdef0123\"\nlocal_listen = \"127.0.0.1:19191\"\nlocal_cert = \"/x/y\"\nlocal_key = \"/x/z\"\nlocal_token_env = \"T\"\nlocal_warn_days = 30\nsat_max_connections = 3\nca_file = \"{}\"\n", real.display());
        assert!(
            super::unknown_keys(&text, true).is_empty(),
            "本机入口/CA 这些键必须都在 KNOWN_KEYS 里：{:?}",
            super::unknown_keys(&text, true)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- 消费中继（桩 → 卫星 /v1/*）的配置面 ----
    // 这里只钉三条：默认不开、明文 key 只能从环境变量来、开关认错值要报错。
    // 「能不能真用」（目录开没开、sat_id 解不解析）由 relay::from_config 判，测试在 relay.rs。

    #[test]
    fn relay_defaults_to_off_and_a_key_in_the_file_is_not_read() {
        let cfg = resolve_toml(
            "relay-default",
            &format!(
                "{SECRET}\nengine_base = \"http://127.0.0.1:11434\"\nrelay_token = \"sk-in-the-file\""
            ),
            &[],
        )
        .expect("中继默认值不该让解析失败");
        assert_eq!(
            cfg.relay, "off",
            "升级不该平白多出一条拿 key 外发的出站路径"
        );
        assert_eq!(cfg.relay_token_env, super::DEFAULT_RELAY_TOKEN_ENV);
        assert_eq!(
            cfg.relay_token_env, "SATNET_API_KEY",
            "默认变量名要一眼看出那是中心的 apikey"
        );
        // 文件里写 relay_token 不认（会被点名为未识别的键），明文 key 不进配置。
        assert!(cfg.relay_token.is_empty(), "明文凭据只能从环境变量读");
        assert!(
            cfg.relay_fallback_engine,
            "默认：卫星排不出算力时退回本机引擎"
        );
        assert_eq!(cfg.relay_timeout_ms, 300_000);
    }

    #[test]
    fn relay_mode_takes_cli_then_env_then_file() {
        let var = "STUB_TEST_RELAY_API_KEY";
        std::env::set_var(var, "sk-center-9f3a1c4e");
        let body = format!(
            "{SECRET}\nengine_base = \"http://127.0.0.1:11434\"\nrelay = \"auto\"\nrelay_token_env = \"{var}\""
        );

        let cfg = resolve_toml("relay-mode", &body, &[]).expect("解析");
        assert_eq!(cfg.relay, "auto");
        assert_eq!(cfg.relay_token, "sk-center-9f3a1c4e");

        let cfg2 =
            resolve_toml("relay-mode-cli", &body, &["--relay", "sat-cn-main"]).expect("解析");
        assert_eq!(cfg2.relay, "sat-cn-main", "命令行 > 文件");

        // 变量没设上 = 没有凭据：relay::from_config 会把它报成启动错误，而不是静默只走本机。
        std::env::remove_var(var);
        let cfg3 = resolve_toml("relay-mode-nokey", &body, &[]).expect("解析");
        assert!(cfg3.relay_token.is_empty());

        std::env::set_var("STUB_RELAY", "auto");
        let cfg4 = resolve_toml(
            "relay-mode-env",
            &format!("{SECRET}\nengine_base = \"http://127.0.0.1:11434\""),
            &[],
        )
        .expect("解析");
        assert_eq!(
            cfg4.relay, "auto",
            "STUB_RELAY 也要能用（排障时不改配置就能试）"
        );
        std::env::remove_var("STUB_RELAY");
    }

    #[test]
    fn relay_fallback_switch_is_explicit_or_an_error() {
        let base =
            format!("{SECRET}\nengine_base = \"http://127.0.0.1:11434\"\nrelay = \"auto\"\n");
        let off = resolve_toml(
            "relay-fb-off",
            &format!("{base}relay_fallback = \"off\""),
            &[],
        )
        .expect("解析");
        assert!(
            !off.relay_fallback_engine,
            "off = 卫星不行就直接报错，别用本机引擎糊过去"
        );

        let auto = resolve_toml(
            "relay-fb-auto",
            &format!("{base}relay_fallback = \"auto\""),
            &[],
        )
        .expect("解析");
        assert!(auto.relay_fallback_engine);

        // 认错的词要当场失败：这个开关决定「授权失败会不会被本机跑通掩盖」。
        let e = resolve_toml(
            "relay-fb-bad",
            &format!("{base}relay_fallback = \"never\""),
            &[],
        )
        .expect_err("不认识的值必须报错");
        let msg = e.to_string();
        assert!(
            msg.contains("relay_fallback") && msg.contains("auto"),
            "{msg}"
        );
    }

    #[test]
    fn relay_timeout_has_a_floor_and_a_ceiling() {
        let base = format!("{SECRET}\nengine_base = \"http://127.0.0.1:11434\"\n");
        let d = resolve_toml("relay-to-default", &base, &[]).expect("解析");
        assert_eq!(d.relay_timeout_ms, 300_000);

        let low = resolve_toml(
            "relay-to-low",
            &format!("{base}relay = \"auto\"\nrelay_timeout_ms = 200"),
            &[],
        )
        .expect("解析");
        assert_eq!(
            low.relay_timeout_ms, 1_000,
            "低于 1s 的一单只会把卫星侧的正常冷启动掐死"
        );

        let high = resolve_toml(
            "relay-to-high",
            &format!("{base}relay = \"auto\"\nrelay_timeout_ms = 99999999"),
            &[],
        )
        .expect("解析");
        assert_eq!(
            high.relay_timeout_ms, 3_600_000,
            "没有上限 = 挂起的上游能把桩吊着不放"
        );
    }

    // ================= 中心签名目录的默认状态 =================
    // 钉的是需求「桩安装好就要就位，无需人工加配置」：目录不再要求先抄一串公钥。
    //
    // 这一版 config 在解析阶段就要求至少一路可用引擎，只写 SECRET 的用例会先被「没有引擎」
    // 挡下 —— 目录用例统一在这份最小 body 上再叠键，测的是目录默认状态，不是引擎校验。
    fn dir_body(extra: &str) -> String {
        format!("{SECRET}\nengine_base = \"http://127.0.0.1:11434\"\n{extra}")
    }

    #[test]
    fn the_directory_is_consumed_without_being_configured() {
        let cfg = resolve_toml("dir-default", &dir_body(""), &[]).expect("解析");
        assert!(
            cfg.dir_enabled,
            "默认必须启用目录：只连 center_url 的桩在中心关掉直通后就没有任何通路"
        );
        assert!(
            cfg.dir_cache.ends_with("satdir.json"),
            "缓存要有默认落点，拿到的是 {}",
            cfg.dir_cache
        );
        assert!(
            std::path::Path::new(&cfg.dir_cache).is_absolute(),
            "默认落点必须是绝对路径：相对路径 = 换个目录跑就读到另一份名单"
        );
        assert!(
            cfg.dir_trust_keys.is_empty(),
            "默认不要求任何带外公钥（公钥由中心在已认证隧道上自报）"
        );
    }

    #[test]
    fn an_explicit_empty_dir_cache_is_the_only_off_switch() {
        let cfg = resolve_toml("dir-off", &dir_body("dir_cache = \"\"\n"), &[]).expect("解析");
        assert!(!cfg.dir_enabled, "写了 dir_cache = \"\" 才是明确关闭");
        // 空串不能被默认值顶回去：那会让「气隙部署」在升级后悄悄变成「连陌生名单」。
        assert!(cfg.dir_cache.trim().is_empty(), "关闭意图必须保留原值");
    }

    #[test]
    fn a_missing_key_list_is_legal_but_a_broken_one_is_not() {
        // 没配公钥 = 合法起跑状态（等中心在已认证隧道上自报）；配了但写坏 = 当场退出。
        let ok = resolve_toml("dir-nokeys", &dir_body(""), &[]).expect("没配公钥也要能起");
        assert!(ok.dir_enabled);
        let e = resolve_toml(
            "dir-badkeys",
            &dir_body("dir_trust_keys = \"kid=!!!!\"\n"),
            &[],
        )
        .expect_err("写坏的公钥必须报错");
        let msg = e.to_string();
        assert!(msg.contains("dir_trust_keys"), "要点名是哪个键：{msg}");
        let e2 = resolve_toml(
            "dir-relcache",
            &dir_body("dir_cache = \"satdir.json\"\n"),
            &[],
        )
        .expect_err("相对路径必须报错");
        assert!(
            e2.to_string().contains("绝对路径"),
            "要给出可执行的修法：{e2}"
        );
    }

    /// 换发身份只动顶层那一行：`[[engine]]` 里的同名键是某条引擎自己的配置项。
    #[test]
    fn replace_link_secret_swaps_only_the_top_level_line() {
        let src = "link_secret = \"old-secret-0000\"\nengine_base = \"http://127.0.0.1:11434\"\n\n[[engine]]\nlink_secret = \"engine-own-field-keep-me\"\nid = \"ollama\"\n";
        let out = replace_link_secret_text("cfg.toml", src, "new-secret-1111")
            .expect("顶层那一行该被换掉");
        assert!(out.contains("link_secret = \"new-secret-1111\""), "{out}");
        assert!(!out.contains("old-secret-0000"), "旧身份没清掉：{out}");
        assert!(
            out.contains("link_secret = \"engine-own-field-keep-me\""),
            "段内的同名键被动了：{out}"
        );
        // 其它行一字不改：换身份不该顺手重排别人的配置。
        assert!(
            out.contains("engine_base = \"http://127.0.0.1:11434\""),
            "{out}"
        );
        assert!(out.contains("id = \"ollama\""), "{out}");
        // 行界必须还在：少一个换行，下一行就粘到这一行尾巴上，文件从这里起不再是 TOML。
        assert!(
            out.contains("link_secret = \"new-secret-1111\"\n"),
            "换完不是一行一条：{out}"
        );
        let parsed: toml::Value = toml::from_str(&out).expect("换完还得是合法 TOML");
        assert_eq!(
            parsed.get("link_secret").and_then(|v| v.as_str()),
            Some("new-secret-1111"),
            "{out}"
        );
    }

    /// 顶层没有 / 出现两次都不动：前者说明身份不在这里，后者说明哪条生效判定不了。
    #[test]
    fn replace_link_secret_refuses_when_absent_or_duplicated() {
        assert!(
            replace_link_secret_text("cfg.toml", "engine_base = \"http://x\"\n", "new-1").is_none(),
            "顶层没有 link_secret 时不能凭空写一把"
        );
        let dup = "link_secret = \"a\"\nlink_secret = \"b\"\n";
        assert!(
            replace_link_secret_text("cfg.toml", dup, "new-1").is_none(),
            "重复时不能挑一条改：{dup}"
        );
        assert!(
            replace_link_secret_text("cfg.toml", "link_secret = \"a\"\n", "").is_none(),
            "空的新身份不写"
        );
        // JSON 配置同样只认顶层字段。
        let j = replace_link_secret_text("cfg.json", r#"{"link_secret":"old"}"#, "new-2")
            .expect("JSON 顶层字段该被换掉");
        assert!(j.contains("\"new-2\""), "{j}");
        assert!(replace_link_secret_text("cfg.json", r#"{"account":"u"}"#, "new-2").is_none());
    }
}
