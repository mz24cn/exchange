//! 装机登记（enroll）—— 桩**这辈子第一次**联系中心时走的那条 HTTP 路。
//!
//! 为什么需要一条独立于隧道的路：隧道入口对没有档案的 link_secret 是**拒绝**的
//! （satnet.direct_tunnel_enabled=false 时连 WebSocket Upgrade 都不做，直接 503），
//! 而取卫星名单 `/satnet/directory` 的前提是中心已经认了这个 link_secret（那条路径要先鉴权）。
//! 于是「新桩必须先有档案才能拿名单、必须先拿名单才能拨通中心」是个闭环死锁 —— 现场表现就是
//! 新桩一边刷「卫星名单一条都拿不到」、一边对中心吃 503，永远起不来。登记这条路就是把这个环
//! 从外面剪断：它不碰隧道、不占配额、不计量，只把「这把 link_secret 属于哪个账号」这一件事落到档案里。
//!
//! 所有权由用户的 **web API key**（setup-key）断言，不是另一枚专用凭据：装机的人手里本来就有
//! 那枚 key（他在 web 上就是用这把 key 消费的），不需要中心再发一次什么。中心拿它查到 user_id，
//! 直接写进 provider_nodes.owner_user_id —— 于是 web 上的账号、结算 payout 的账号、roster 里的
//! owner 是同一个账号，不用维护第二套映射。中心**不保存**这把 key（只读它认不认）。
//!
//! 一次性凭据，**不落盘**：setup_key 只从 `--setup-key` / `SATNET_SETUP_KEY` 进来（安装器装机
//! 那一次拿它换档案），**不写进配置文件**。理由很硬：它就是用户在 web 上花钱的那把 API key，
//! 落盘等于把它交给这台机器上所有读得到配置的人；而「写进去、等登记成功再删」有两个洞 ——
//! 登记没成（key 打错、中心不可达、档案被拒）它就一直躺在盘上，系统级安装下配置属于 root
//! 时桩更是根本删不掉。桩仍读得懂老配置里遗留的那行（0.1.35 及以前的安装器写过）：照旧登记，
//! 登记成功后用 `config::strip_setup_key_from_config` 烧掉；启动时发现本机早已建档、配置里却
//! 还留着凭据，也当场烧掉（`drop_leftover_setup_key`）。
//! 一次登记换一把长期身份：后续的权利义务全在 link_secret 上，那枚能花钱的 key 不该躺在机器上。
//! 一台机器换一次：多台机器就是同一个 setup-key 换多把各自生成的 link_secret。

use crate::config::Config;
use crate::engine::Disclosure;
use crate::frames::EngineModel;

/// 中心那条登记路由。放在这里而不是散在调用点里：排查时要知道桩到底打到了哪个 URL。
pub const ENROLL_PATH: &str = "/satnet/enroll";

/// 中心判定「这台机器那枚 link_secret 已作废」（节点在 web 上被删掉、或挪去别的账号）时
/// 回的那一条，跟 HTTP 409 一起来。本地的登记标记认不出这件事 —— 只有中心知道。
/// 把它单独起个名字，是因为它是登记这条路上**唯一桩能自己修**的拒绝：换一把身份。
pub const RETIRED: &str = "link_secret_retired";

/// 登记的结果分类。中心用 `status` 而不是「成功/失败」两态，是因为「复用了别人已登记的
/// link_secret」与「新建」在成功里含义不同——前者往往意味着有人复制粘贴错了机器身份。
#[derive(Debug)]
pub struct EnrollReply {
    pub status: String,
    pub node_id: String,
    pub owner: String,
    pub reason: String,
}

/// 登记一次。返回 Ok 表示中心已经把这台机器的 link_secret 落成档案（新建或复用）。
///
/// 失败时把中心的判定字段逐条摊开打出来：登记只发生一次，运维不会去翻日志格式，
/// 「中心到底为什么不肯认这台机器」必须当场可读。
pub async fn enroll(cfg: &mut Config) -> anyhow::Result<()> {
    // 先看标记再看凭据：装机成功后 setup_key 已被抹掉，此时 `--enroll` 若直接抱怨
    // 「登记需要 setup-key」，运维会以为登记坏了、去 web 上再造一枚 key 重烧一遍。
    // 带着 setup_key 重跑是另一回事：那种时刻通常是在 web 上把节点删了/挪走了，又照安装页
    // 装一次。此时本机那枚 link_secret 已被中心作废，相信本地标记等于拿一把废钥匙一直敲门
    // —— 日志里一串串 401、界面上永远「离线、一个模型都没有」，而唯一走通的出路是让人手工
    // 删掉配置文件。带凭据就向中心复查一次（判定为作废则就地换发新身份，见 enroll_reply）。
    if already_enrolled_in(&marker_dir(cfg), &cfg.link_secret) && cfg.setup_key.trim().is_empty() {
        eprintln!(
            "[stubd] 本机已登记过（标记 {}），--enroll 不再打中心。\n  \
             换一台机器 = 换 link_secret；确认要重登记就删掉那个标记文件。",
            marker_dir(cfg).join(MARKER_FILE).display()
        );
        return Ok(());
    }
    let r = enroll_reply(cfg).await?;
    // 手工 `--enroll` 也要落标记：否则这台机器每次开机都会再登一遍（中心只会回「已存在」，
    // 但「已经登过」这件事在桩这边应该看得见、查得到）。
    mark_enrolled(cfg, &r.node_id);
    Ok(())
}

/// 真正干活的那一个：返回中心的回复，`ensure_enrolled` 要用里面的 node_id 写登记标记。
async fn enroll_reply(cfg: &mut Config) -> anyhow::Result<EnrollReply> {
    // 拷一份出来：下面可能要就地换发 link_secret（要可变借用 cfg），让一个 trim() 的借用
    // 跨过它，编译器不同意，而这里的语义本来也是「这次登记用哪枚凭据」定死在入口处。
    let setup_key = cfg.setup_key.trim().to_string();
    if setup_key.is_empty() {
        anyhow::bail!(
            "登记需要 setup-key（--setup-key <sk-…> 或 SATNET_SETUP_KEY=<sk-…>；\n  \
             老配置里遗留的那行 setup_key 也照认，登记成功后会烧掉）：\n  \
             它就是你在 web 上用的那枚 API key，中心靠它确定这台机器属于哪个账号。\n  \
             它一次用完就没了、不落到配置里（那枚 key 能花钱）；要重登记就再给一次：\n  \
             SATNET_SETUP_KEY=<sk-…> stubd --config <这份配置> --enroll"
        );
    }
    if cfg.link_secret.trim().is_empty() {
        anyhow::bail!(
            "本机没有 link_secret（配置里没写，也没在 state_dir 下生成）—— 登记没有东西可登记。\n  \
             正常启动时会自动生成一把；用 --enroll 单独登记请先确认 config 里能读到 link_secret。"
        );
    }
    let base = crate::config::enroll_http_base(&cfg.center_url);
    eprintln!(
        "[stubd] 登记到中心：POST {base}{ENROLL_PATH}（setup-key 来源 {}）",
        cfg.setup_key_source
    );
    // 清单列一次就够：作废后换身份重发的是同一台机器、同一个引擎。
    let claimed = claim_models(cfg).await;
    if !claimed.is_empty() {
        let names: Vec<&str> = claimed.iter().map(|m| m.platform_model.as_str()).collect();
        eprintln!(
            "[stubd] 登记带上本机模型清单：{} 个（{}）。\n  \
             这份是自报：它让渠道当场有内容，不让这台机器变成「在线可拨」。",
            claimed.len(),
            names.join(", ")
        );
    }
    let mut reply = send_enroll(&base, &enroll_body(cfg, &setup_key, &claimed)).await?;
    if reply.status == RETIRED {
        // 中心认得这台机器、只是那枚 link_secret 已作废 —— 这是登记这条路上唯一一种
        // **桩自己能修**的拒绝：换一把身份，用同一枚 setup-key 再建一次档案。
        replace_retired_identity(cfg).await?;
        reply = send_enroll(&base, &enroll_body(cfg, &setup_key, &claimed)).await?;
        if reply.status != "created" {
            anyhow::bail!(
                "换发新身份后仍然登记不上：status={} reason={} \n  \
                 新身份已经写进 {}；这一步失败通常是 setup-key 不对，或中心不允许建档。",
                blank_to_none(&reply.status),
                blank_to_none(&reply.reason),
                cfg.config_path
            );
        }
    }
    match reply.status.as_str() {
        "created" | "reused" | "exists" => {}
        other => {
            anyhow::bail!(
                "中心拒绝登记：status={other} reason={} node_id={}",
                blank_to_none(&reply.reason),
                blank_to_none(&reply.node_id)
            );
        }
    }
    eprintln!(
        "[stubd] 登记成功：{} node_id={} owner={}",
        match reply.status.as_str() {
            "created" => "新建档案",
            "reused" => "复用了既有档案（本机 link_secret 之前已登记过）",
            _ => "档案已存在",
        },
        reply.node_id,
        blank_to_none(&reply.owner)
    );
    // 用后即焚。删不掉不算失败：中心已经建好档，之后每一帧只验 link_secret；
    // 但必须说清「这台机器上还剩一份能花钱的 key」，那是运维该知道的尾巴。
    if cfg.setup_key_source == "config file" {
        if crate::config::strip_setup_key_from_config(&cfg.config_path) {
            eprintln!(
                "[stubd] setup-key 已从 {} 删除（用后即焚）：往后这台机器的身份只有 link_secret",
                cfg.config_path
            );
        } else {
            eprintln!(
                "[stubd] ⚠ setup-key 没能从 {} 删掉，请手动删除那一行：那枚 key 能花钱，不该留在机器上",
                cfg.config_path
            );
        }
    } else {
        eprintln!(
            "[stubd] setup-key 来自 {source}，不落配置文件 —— 进程退出就没了（本来就是设计如此）",
            source = cfg.setup_key_source
        );
    }
    Ok(reply)
}

/// 自动登记：装了 setup-key 就顺手把档案落到中心，省掉「先 --enroll 再启动」这一步。
///
/// 失败时返回错误让启动失败，而不是打一行警告继续跑：登记没成而继续跑，现象会是
/// 「桩一直在线、日志一直显示拨不通/名单里没有本机」，那种状态最难排查。
/// 中心此时已经给了明确判定，照着判定修就行。
pub async fn ensure_enrolled(cfg: &mut Config) -> anyhow::Result<()> {
    // 只有「本机登记过」且「这次没带凭据」才相信本地标记；带 setup_key 重跑一定向中心复查
    // 一次。那种时刻多半是节点在 web 上被删/挪走，本机那枚 link_secret 已作废 —— 相信标记
    // 就是拿一把废钥匙一直敲门（现场看到的是「桩进程在跑、界面永远离线没有模型」）。
    // 代价：系统级安装的配置删不掉 setup_key 时，每次启动会多一次登记请求；中心对同一把
    // link_secret 是幂等的（回 exists），这个代价换掉「永远修不好的离线」是值得的。
    if already_enrolled_in(&marker_dir(cfg), &cfg.link_secret) && cfg.setup_key.trim().is_empty() {
        return Ok(());
    }
    let r = enroll_reply(cfg).await?;
    mark_enrolled(cfg, &r.node_id);
    Ok(())
}

/// 老配置里遗留的 setup_key：档案早就落成了，这把能花钱的 key 就再无用处 —— 当场烧掉。
///
/// 为什么要在启动路径上补这一刀：0.1.35 及以前的安装器会把 setup-key 写进配置文件，指望桩
/// 登记成功后自己删。那条路有两个洞：登记没成（key 打错、中心不可达、档案被拒）它就一直在盘上；
/// 系统级安装里配置属于 root，桩根本删不掉。现在安装器不写了，但**已经装上的机器上还有**，
/// 所以启动时只要看见「本机已登记 + 配置里还留着凭据」就删一次，并在日志里说清删了什么。
pub fn drop_leftover_setup_key(cfg: &mut Config) {
    if cfg.setup_key.trim().is_empty() || cfg.setup_key_source != "config file" {
        return;
    }
    if crate::config::strip_setup_key_from_config(&cfg.config_path) {
        cfg.setup_key.clear();
        cfg.setup_key_source = "unset";
        eprintln!(
            "[stubd] 已删掉 {} 里遗留的 setup_key：这台的身份只有 link_secret，\n  \
             那枚 API key 能花钱，本来就不该躺在别人机器上（0.1.36 起安装器也不写了）。\n  \
             以后要在中心重建档：SATNET_SETUP_KEY=<sk-…> stubd --config {} --enroll。",
            cfg.config_path, cfg.config_path
        );
    } else {
        eprintln!(
            "[stubd] ⚠ {} 里还有一行 setup_key，但桩删不掉（多半是系统级安装、配置属于 root）：\n  \
             那枚 key 能花钱，请手工删掉那一行；桩每次启动都会再提醒一次。",
            cfg.config_path
        );
    }
}

/// 隧道握手被挡，是不是「本机这枚 link_secret 中心不认」这一类？
///
/// 为什么要分这一类：卫星在花名册模式下拒人的话术是固定的（现场见过
/// `401 Unauthorized — 服务端说：link_secret is not in the center-signed roster`），
/// 而它意味着**桩这边能自己修**——带着 setup-key 向中心复查一次，中心判作废就换身份重登。
/// 不认这一类，现场就变成「桩进程在跑、日志一串 401、界面永远离线一个模型都没有」，
/// 唯一出路是人工删配置文件。
///
/// 注意别把卫星自己的过渡态算进来：`no verified node roster yet` 是它还没拿到名册，
/// 跟本机身份无关，误判会把人引去换身份，反而把好端端的节点拆成两份档案。
pub fn looks_like_identity_rejection(why: &str) -> bool {
    let l = why.to_ascii_lowercase();
    let denied = l.contains("401")
        || l.contains("403")
        || l.contains("unauthorized")
        || l.contains("forbidden");
    if !denied {
        return false;
    }
    if l.contains("no verified node roster yet") || l.contains("roster not loaded") {
        return false;
    }
    l.contains("roster")
        || l.contains("link_secret")
        || l.contains("unknown node")
        || l.contains("not known")
}

/// 被挡之后该做什么，写在一条能照着执行的话里。
///
/// 没有 setup-key 时只能指路：`setup_key` 登记完即从配置里抹掉（用后即焚），所以事后
/// 光重跑安装器并不能自愈——必须再给一次凭据。这句话就是要省掉「删配置文件试一下」这一轮。
pub fn identity_rejected_hint(has_setup_key: bool) -> String {
    if has_setup_key {
        "本机这枚 link_secret 中心侧当前不认（多半是这个节点档案在 web 上被删除过）。\n  \
         配置里有 setup-key，桩会向中心复查一次：同一枚 link_secret 接回**原来那个档案**，\n  \
         渠道按本机现在的 [[channels]] 重建。\n  \
         接回后要等卫星下一次取名册（最长约 5 分钟）才准入，这条隧道会自己连上。"
            .to_string()
    } else {
        "本机这枚 link_secret 中心侧当前不认（多半是这个节点档案在 web 上被删除过）。\n  \
         凭据登记完即从配置里删掉，本机现在没有凭据可自愈——重跑一次安装器并再给凭据：\n  \
         sudo ./install.sh --setup-key '<你在 web 上的 API key>'（同一枚 link_secret 接回原来那个档案，\n  \
         渠道按本机现在的 [[channels]] 重建，逐模型的供给选择重新点一次）。"
            .to_string()
    }
}

/// 中心已作废本机 link_secret：就地换发一把新身份，写回配置文件，再把内存里那份也换掉。
///
/// 顺序是刻意的：**先写文件、再登记**。反过来（登记上了但文件写不回去）会让本机内存里是
/// 新身份、盘上是旧身份 —— 下次启动又是一个「已作废」，而且这一回的日志和中心档案对不上号，
/// 比原来更难查。写不回去就当场停下，并说清人要做什么。
///
/// 换身份等于换一台节点：中心会建一份新档案，旧档案和它的历史结算都不动，逐模型的供应选择
/// 要在新档案上重新点一次 —— 这是必须让人看见的代价，不能偷偷替他决定。
async fn replace_retired_identity(cfg: &mut Config) -> anyhow::Result<()> {
    let fresh = new_link_secret();
    if !crate::config::replace_link_secret_in_config(&cfg.config_path, &fresh) {
        anyhow::bail!(
            "中心已把本机那枚 link_secret 作废（节点被删除或挪走），但新身份没能写回 {}。\n  \
             可能是这份配置里根本没有顶层 link_secret（身份不是从它来的）、那一行出现了不止一次、\n  \
             或者权限不允许写（系统级安装时配置属于 root）。请人工处理：删掉那枚已作废的 link_secret\n  \
             （或整份配置），再用 --setup-key 重跑一次安装器。",
            cfg.config_path
        );
    }
    eprintln!(
        "[stubd] 本机那枚 link_secret 已被中心作废（节点被删除或挪走），本地登记标记不能当真：\n  \
         已就地换发一把新身份并写回 {}。中心会把它当成一台**新节点**建档；\n  \
         旧档案与它的历史结算不动，逐模型的供应选择要在新档案上重新点一次。",
        cfg.config_path
    );
    cfg.link_secret = fresh;
    Ok(())
}

/// 一把新的 link_secret（32 位十六进制，和安装器生成的同格式）。
///
/// 只用在「中心已作废旧身份」这一条路上：格式跟安装器一致，是为了让人无论从哪条路换身份，
/// 中心那侧看到的都是同一种东西（长度上限、可打印 ASCII 这些校验也都过）。
fn new_link_secret() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

const MARKER_FILE: &str = "enroll.ok";

/// 登记标记放在**这台桩自己报的那个状态目录**里，不另起一套推导，也不放配置文件旁边：
/// 系统级安装下配置是 root:stubd 0640，服务用户写不回去；状态目录是安装器建好的，
/// 属主就是跑服务的那个人。
///
/// 为什么要接 `cfg` 而不是就地调 `base_dirs()`：`--print-paths` 报给运维的就是
/// `cfg.state_dir`，两处各算各的迟早漂移（`enroll.ok` 到底在哪，是排查「为什么每次开机
/// 都重登一遍」时第一个被问到的路径）。跟着 cfg 走还顺手留出 `STUB_STATE_DIR` 这条路：
/// 安装器以 root 手工跑那一次 `--enroll` 时，把这个变量钉成 systemd 单元里同一个目录，
/// 装机那次落下的标记服务才读得见 —— 否则标记掉进 /root/.local/share，下次启动多打一次中心。
fn marker_dir(cfg: &Config) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(cfg.state_dir.trim());
    if dir.as_os_str().is_empty() {
        let (_, state, _, _) = crate::config::base_dirs();
        return state;
    }
    dir
}

pub fn marker_path(cfg: &Config) -> std::path::PathBuf {
    marker_dir(cfg).join(MARKER_FILE)
}

fn secret_digest(link_secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(link_secret.trim().as_bytes());
    let mut s = String::with_capacity(64);
    for b in h.iter() {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn mark_enrolled(cfg: &Config, node_id: &str) {
    mark_in(&marker_dir(cfg), &cfg.link_secret, node_id)
}

fn mark_in(dir: &std::path::Path, link_secret: &str, node_id: &str) {
    let _ = std::fs::create_dir_all(dir);
    // 写失败不报错：标记只是「别再打中心」的缓存，不是身份本体。最坏情况是下次启动
    // 多登记一次，而中心对同一把 link_secret 是幂等的。
    let _ = std::fs::write(
        dir.join(MARKER_FILE),
        format!("v1 {} {}\n", secret_digest(link_secret), node_id),
    );
}

/// 这把 link_secret 是否已经在中心落过档。
///
/// 为什么必须有这个标记：系统级安装的配置文件桩写不回去，「用后即焚」必然失败，
/// setup_key 会长期留在配置里；没有标记的话每次启动都重新登记一遍 —— 进程崩溃重启、
/// 或中心侧 429/5xx 时，「登记失败 → 拒绝启动」会把一台本来健康的节点锁死。
/// 标记按 link_secret 摘要绑定：换了 secret（等于换一台节点）标记自动失效，
/// 不会把新身份误当成「已登记」。
pub fn already_enrolled(cfg: &Config) -> bool {
    already_enrolled_in(&marker_dir(cfg), &cfg.link_secret)
}

fn already_enrolled_in(dir: &std::path::Path, link_secret: &str) -> bool {
    match std::fs::read_to_string(dir.join(MARKER_FILE)) {
        Ok(text) => text
            .trim_start()
            .starts_with(&format!("v1 {}", secret_digest(link_secret))),
        Err(_) => false,
    }
}

/// 发一次登记请求并解析中心回复。抽成独立函数只为了能被测：中心那条路由的字段名
/// （setup_key / link_secret / status / owner / reason）写错了，编译器和 Go 那边都不会发现。
///
/// 登记请求带的不只是两枚凭据：中心那条路由本来就收 name/engine/device/vram…
/// （与隧道 hello 同一批字段）。以前只发凭据，档案建出来是空壳——管理端要等这台机器
/// 第一次拨通隧道才看得到它跑什么引擎、什么设备；登记当场就知道的东西没理由等。
/// `models` 是装机这一刻本机引擎列得出的清单（自报）。带上它的理由很直白：
/// 桩装好后管理端是「这台机器一个模型都没有」，要等桩拨通隧道、或卫星顺带上报才补齐
/// （现场实测 3 分半起，中间还夹着名册轮次）。清单此刻就在本机，登记这一次是它离中心最近的一次。
///
/// 但它是**自报**：中心把它落成 claim 视图，让渠道当场有内容；这台机器是否「在线可拨」
/// 仍然只由卫星的第一手观测决定。谎报清单骗不到流量，只会让自己的档案难看。
/// 列不到就不带这个字段（不是带空数组）：空数组在中心那里是明确的「引擎里没有模型」，
/// 会清空已登记的清单；列失败只是「这次说不了」。
pub fn enroll_body(cfg: &Config, setup_key: &str, models: &[EngineModel]) -> serde_json::Value {
    let mut body = serde_json::json!({
        "setup_key": setup_key,
        "link_secret": cfg.link_secret.trim(),
    });
    // 只报**声明过**的字段：没写的留空，中心不会因此少建档案，但也不会替机器编事实。
    if !cfg.name.trim().is_empty() {
        body["name"] = serde_json::json!(cfg.name.trim());
    }
    if let Some(e) = cfg.channels.first().map(|c| &c.engine) {
        if !e.kind.trim().is_empty() && e.kind != "auto" {
            body["engine"] = serde_json::json!(e.kind.trim());
        }
        if !e.base.trim().is_empty() {
            body["engine_base_url"] = serde_json::json!(e.base.trim());
        }
        if !e.device.trim().is_empty() {
            body["device"] = serde_json::json!(e.device.trim());
        }
        if e.vram_mb > 0 {
            body["vram_mb"] = serde_json::json!(e.vram_mb);
        }
        if e.max_concurrency > 0 {
            body["max_concurrency"] = serde_json::json!(e.max_concurrency);
        }
    }
    body["stub_version"] = serde_json::json!(crate::version::release_tag());
    // 与运行期的 `models` 帧同一份形状（同一个 EngineModel、同一套规范化/改名/过滤口径）：
    // 两条路径落的是中心同一张表，带两份不同形状等于自己造出「登记的名字与能请求的名字对不上」。
    if !models.is_empty() {
        body["models"] = serde_json::json!(models);
    }
    body
}

/// 登记前尽力列一次本机引擎的模型（命名口径与运行期上报同一份）。
///
/// **尽力而为，不参与登记成败**：引擎还没起来、401、超时，都不该让装机失败。那种时候
/// 不带清单 = 「这次说不了」，中心维持已登记的档案，桩拨通隧道后照常上报。把登记卡在
/// 一个还没启动的引擎上，换来的是「装不上」，比「暂时看不见」更糟。
pub async fn claim_models(cfg: &Config) -> Vec<EngineModel> {
    // 每一路渠道各自探一次，条目带上自己的渠道标签（`[[channels]]` 写法才带）。
    // 中心把这份清单落到**同一条节点档案**下，靠 channel 分到各自渠道。
    let mut out: Vec<EngineModel> = Vec::new();
    let mut failed = 0usize;
    for ch in &cfg.channels {
        let disclosure = Disclosure {
            cold_start_ms: ch.engine.cold_start_ms,
            sla_ttft_ms: ch.engine.sla_ttft_ms,
        };
        let probe = async {
            let engine = crate::engine_from_spec(&ch.engine, disclosure).await;
            let kind = engine.name();
            engine.models().await.map(|raw| (kind, raw))
        };
        match tokio::time::timeout(std::time::Duration::from_secs(8), probe).await {
            Ok(Ok((kind, raw))) => {
                let mut ms = crate::naming(cfg, &ch.engine).publish_report(raw).0;
                for m in ms.iter_mut() {
                    // 引擎类别按条带：中心据此把这一路建成对的渠道类型
                    m.engine = kind.to_string();
                    if cfg.labeled() {
                        m.channel = ch.id.clone();
                    }
                }
                out.extend(ms);
            }
            Ok(Err(e)) => {
                failed += 1;
                eprintln!(
                    "[stubd] 登记时列不到渠道 {} 的模型（{e}）：这一路这次不带清单，中心维持已登记的档案；\n  \
                     桩拨通隧道后会照常上报，不需要重装。",
                    ch.id
                );
            }
            Err(_) => {
                failed += 1;
                eprintln!(
                    "[stubd] 登记时列渠道 {} 的模型超时（8s）：这一路这次不带清单，中心维持已登记的档案；\n  \
                     桩拨通隧道后会照常上报，不需要重装。",
                    ch.id
                );
            }
        }
    }
    if failed > 0 && out.is_empty() && failed == cfg.channels.len() {
        eprintln!(
            "[stubd] 登记时一路引擎都列不到：这次登记不带清单，中心维持已登记的档案；\n  \
             桩拨通隧道后会照常上报，不需要重装。"
        );
    }
    out
}

pub async fn send_enroll(
    center_base: &str,
    body: &serde_json::Value,
) -> anyhow::Result<EnrollReply> {
    // 凭据放在请求体里，不走 Authorization 头：中心那条路由读的就是 body.setup_key，
    // 顺手把用户 key 拼进 Authorization 头反而会把「中心到底看了哪一份」搞成两处。
    let body = body.clone();
    let mut resp =
        match crate::httpclient::post_json(center_base, ENROLL_PATH, &body.to_string(), "").await {
            Ok(r) => r,
            Err(e) => {
                // 连不上与「中心拒绝」是两类故障：前者要看 DNS/端口/证书，后者要看 reason 字段。
                // 混在一起报，运维会去查防火墙，而真正的问题是 setup-key 打错了。
                anyhow::bail!(
                    "登记请求发不出去：POST {center_base}{ENROLL_PATH} —— {e}\n  \
                 这条路径必须是中心的 **http(s)** 地址（不是隧道地址）；\
                 直连隧道关着不影响它，它不在隧道上。"
                )
            }
        };
    let text = resp.body.read_all_text().await.unwrap_or_default();
    let status = resp.status;
    if !(200..300).contains(&status) {
        let (code, message) = center_verdict(&text);
        // 「本机 link_secret 已作废」是登记这条路上唯一桩能自己修的拒绝（换一把身份再来），
        // 所以不在这里报错，而是当一次正常回复交回调用方判。
        if code == RETIRED {
            return Ok(EnrollReply {
                status: code,
                node_id: String::new(),
                owner: String::new(),
                reason: message,
            });
        }
        anyhow::bail!(
            "登记被拒：HTTP {}{}{}{}",
            status,
            field(" code", code),
            field(
                " reason",
                if message.is_empty() {
                    parse_field(&text, "reason")
                } else {
                    message
                }
            ),
            field(" hint", parse_field(&text, "hint"))
        );
    }
    Ok(parse_reply(&text))
}

/// 中心那条登记路由的错误体是 `{"error":{"message":…,"code":…}}`；更早的口径（以及测试里的
/// 假中心）用顶层 `status`/`reason`。两种都读：只认后者的话，真中心的判定到了桩这边只剩
/// 一行「HTTP 409」，而丢掉的恰好是「为什么不肯认这台机器」。
fn center_verdict(text: &str) -> (String, String) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return (String::new(), String::new());
    };
    let err = v.get("error");
    let code = err
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_str())
        .or_else(|| v.get("status").and_then(|s| s.as_str()))
        .unwrap_or("")
        .to_string();
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .or_else(|| v.get("reason").and_then(|r| r.as_str()))
        .unwrap_or("")
        .to_string();
    (code, message)
}

fn blank_to_none(s: &str) -> String {
    if s.trim().is_empty() {
        "（中心未给出）".to_string()
    } else {
        s.to_string()
    }
}

fn field(label: &str, v: String) -> String {
    if v == "-" {
        String::new()
    } else {
        format!("{label}={v}")
    }
}

/// 中心回复：`{"ok":true,"status":"created","node_id":"node-…","owner":"mike","user_id":29}`
/// 或 `{"ok":false,"status":"setup_key_rejected","reason":"…"}`。
/// 字段缺失不报错 —— 中心换了字段名是「看不出新字段叫什么」，不是「登记没成」；
/// status 拿不到时按空串处理，调用方那里会以「未知 status」失败，不会静默当成成功。
pub fn parse_reply(text: &str) -> EnrollReply {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return EnrollReply {
            status: String::new(),
            node_id: String::new(),
            owner: String::new(),
            reason: format!("（回复不是 JSON：{}）", truncate(text)),
        };
    };
    let get = |k: &str| -> String {
        match v.get(k) {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            Some(serde_json::Value::Bool(b)) => b.to_string(),
            _ => String::new(),
        }
    };
    let mut reason = get("reason");
    if reason.is_empty() {
        // 中心带 hint 的场景（例如 link_secret 被换过一次、档案在删除冷却里）：
        // 只报 status 等于没报，因为 status 是内部码。
        reason = get("hint");
    }
    EnrollReply {
        status: get("status"),
        node_id: get("node_id"),
        owner: get("owner"),
        reason,
    }
}

/// 从可能的 JSON 回复里抠一个字段，抠不到就返回 "-"（HTTP 错误那条路上可能连 body 都没有）。
fn parse_field(text: &str, key: &str) -> String {
    let Some(v) = text
        .trim()
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(text))
    else {
        return if text.trim().is_empty() {
            "-".to_string()
        } else {
            truncate(text)
        };
    };
    match v.ok().and_then(|v| v.get(key).cloned()) {
        Some(serde_json::Value::String(s)) => s,
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Bool(b)) => b.to_string(),
        _ => "-".to_string(),
    }
}

fn truncate(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= 200 {
        return t.to_string();
    }
    let cut: String = t.chars().take(200).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登记标记必须按 link_secret 绑定，并且只在成功后写。
    /// 场景：系统级安装的配置文件桩写不回去，「用后即焚」必然失败，setup_key 会留在配置里。
    /// 没有标记 → 每次启动都重新登记；中心按 IP 限流时「登记失败 → 拒绝启动」会把一台
    /// 本来在服务的节点锁死。而换了 link_secret（= 换一台节点）标记必须失效。
    #[test]
    fn enroll_marker_is_bound_to_the_link_secret() {
        let dir = std::env::temp_dir().join(format!("stubd-enroll-{}", std::process::id()));
        let secret = "24326f6ef501f297057a5026442720e7";
        assert!(!already_enrolled_in(&dir, secret), "没登记过不该说登记过");
        mark_in(&dir, secret, "node-d068");
        assert!(already_enrolled_in(&dir, secret), "登记过就该认");
        assert!(
            !already_enrolled_in(&dir, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "换了 link_secret 就是另一台机器，标记必须失效"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 登记请求带机器事实：中心那条路由本来就收 name/engine/device/vram…（与隧道 hello
    /// 同一批字段）。只发凭据的话档案是空壳，管理端得等这台机器第一次拨通隧道才看得见
    /// 它跑什么。反过来，引擎的 api_key **绝不能**出现在登记请求里。
    #[test]
    fn enroll_body_carries_machine_facts_but_no_engine_key() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-enroll-body-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            r#"link_secret = "24326f6ef501f297057a5026442720e7"
name = "thinkbook-16p"

[[channels]]
kind = "openai"
base = "http://127.0.0.1:8080/v1"
api_key = "sk-SECRET-NEVER-LEAVES-HOME"
device = "rtx4060"
vram_mb = 8192
max_concurrency = 2
"#,
        )
        .expect("写临时配置");

        let cli =
            super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        let body = enroll_body(&cfg, "sk-web-KEY", &[]);

        assert_eq!(body["setup_key"], "sk-web-KEY");
        assert_eq!(body["link_secret"], "24326f6ef501f297057a5026442720e7");
        assert_eq!(body["name"], "thinkbook-16p");
        assert_eq!(body["engine"], "openai");
        assert_eq!(body["engine_base_url"], "http://127.0.0.1:8080/v1");
        assert_eq!(body["device"], "rtx4060");
        assert_eq!(body["vram_mb"], 8192);
        assert_eq!(body["max_concurrency"], 2);
        assert!(
            body["stub_version"].is_string(),
            "登记就该带上桩版本：{body}"
        );
        let raw = body.to_string();
        assert!(
            !raw.contains("sk-SECRET-NEVER-LEAVES-HOME"),
            "引擎 key 不该出现在登记请求里：{raw}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 没声明的字段留空而不是编一个：中心只会少看到几列，不会看到假事实。
    /// 注册帧的 `models[]` 与运行期的 `models` 帧同一份形制：每条带自己的渠道标签，
    /// 中心把这份清单落到**同一条节点档案**下按标签分渠道。帧级 engine/engine_base 仍是
    /// 主渠道那一路（中心据此定渠道类型）。
    #[test]
    fn enroll_body_reports_channels_of_one_stub() {
        use crate::frames::EngineModel;
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("stubd-enroll-chan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            r#"
link_secret = "24326f6ef501f297057a5026442720e7"
name = "box-a"
[[channels]]
id = "local"
kind = "openai"
base = "http://127.0.0.1:8080/v1"
[[channels]]
id = "vendor"
kind = "openai"
base = "https://api.vendor.example/v1"
"#,
        )
        .expect("写临时配置");
        let cli =
            super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        assert!(cfg.labeled(), "[[channels]] 写法带渠道标签");
        let models = vec![
            EngineModel {
                name: "alpha".into(),
                platform_model: "alpha".into(),
                channel: "local".into(),
                ..Default::default()
            },
            EngineModel {
                name: "beta".into(),
                platform_model: "beta".into(),
                channel: "vendor".into(),
                ..Default::default()
            },
        ];
        let body = enroll_body(&cfg, "sk-web-KEY", &models);
        // 一条桩一份身份：注册帧里**没有**渠道级的 link_secret，只有一条节点档案
        assert_eq!(body["link_secret"], "24326f6ef501f297057a5026442720e7");
        assert_eq!(
            body["engine_base_url"], "http://127.0.0.1:8080/v1",
            "帧级 = 主渠道"
        );
        assert_eq!(body["models"][0]["channel"], "local");
        assert_eq!(body["models"][1]["channel"], "vendor");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enroll_body_omits_undeclared_facts() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-enroll-bare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");

        let cli =
            super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        let body = enroll_body(&cfg, "sk-web-KEY", &[]);
        assert!(body.get("name").is_none(), "没配 name 就别报：{body}");
        assert_eq!(body["engine_base_url"], "http://127.0.0.1:11434");
        assert!(body.get("device").is_none(), "没配 device 就别报：{body}");
        assert!(
            body.get("vram_mb").is_none(),
            "没声明显存就不该编一个数：{body}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_created_reply() {
        let r = parse_reply(
            r#"{"ok":true,"status":"created","node_id":"node-d068","owner":"mike","user_id":29}"#,
        );
        assert_eq!(r.status, "created");
        assert_eq!(r.node_id, "node-d068");
        assert_eq!(r.owner, "mike");
    }

    #[test]
    fn parses_rejection_status_and_reason() {
        let r = parse_reply(
            r#"{"ok":false,"status":"setup_key_rejected","reason":"setup-key 无效：不存在、已禁用、已过期，或不是 API 格式的令牌"}"#,
        );
        assert_eq!(r.status, "setup_key_rejected");
        assert!(
            r.reason.contains("setup-key 无效"),
            "reason 没带出来：{}",
            r.reason
        );
    }

    #[test]
    fn falls_back_to_hint_when_reason_absent() {
        let r = parse_reply(
            r#"{"ok":false,"status":"link_secret_retired","hint":"请换一把 link_secret"}"#,
        );
        assert_eq!(r.status, "link_secret_retired");
        assert_eq!(r.reason, "请换一把 link_secret");
    }

    #[test]
    fn non_json_reply_still_surfaces_status_as_empty_not_success() {
        // 网关吐了一段 HTML：status 必须是空串，调用方那里会按「未知 status」失败。
        // 「拿不到 status 就当成功」是这类引导流程最典型的静默错法。
        let r = parse_reply("<html>502 Bad Gateway</html>");
        assert_eq!(r.status, "");
        assert!(
            r.reason.contains("不是 JSON"),
            "非 JSON 要留原文：{}",
            r.reason
        );
    }

    #[test]
    fn http_error_field_extraction_handles_missing_body() {
        assert_eq!(
            parse_field(r#"{"reason":"too many"}"#, "reason"),
            "too many"
        );
        assert_eq!(parse_field("", "reason"), "-");
        assert_eq!(parse_field("upstream failed", "reason"), "upstream failed");
        assert_eq!(parse_field(r#"{"user_id":29}"#, "user_id"), "29");
        // field() 把 "-" 折成空：错误行里不该出现 `reason=-` 这种噪音。
        assert_eq!(field(" reason", "-".to_string()), "");
    }

    /// 整机线格式测试：假中心抓下桩真正发出去的请求。字段名写错（setup_key 写成 key、
    /// link_secret 写成 secret）编译不会报、Go 那边只会当成缺参 —— 只能这么验。
    #[tokio::test]
    async fn enroll_posts_both_credentials_in_the_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"ok":true,"status":"created","node_id":"node-test","owner":"mike","user_id":29}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            req
        });
        let base = format!("http://{addr}");
        let body = serde_json::json!({
            "setup_key": "sk-web-KEY",
            "link_secret": "24326f6ef501f297057a5026442720e7",
        });
        let reply = send_enroll(&base, &body).await.expect("enroll 应当成功");
        assert_eq!(reply.status, "created");
        assert_eq!(reply.node_id, "node-test");
        let req = server.await.expect("fake center task");
        assert!(
            req.contains(&format!("POST {ENROLL_PATH}")),
            "请求行不对：{req}"
        );
        assert!(
            req.contains(r#""setup_key":"sk-web-KEY""#),
            "setup_key 没在请求体里：{req}"
        );
        assert!(
            req.contains(r#""link_secret":"24326f6ef501f297057a5026442720e7""#),
            "link_secret 没在请求体里：{req}"
        );
        // 用户的 web key 不进 Authorization 头：中心读的是请求体里那一份，
        // 多一处发送就多一处「到底哪一份生效」的不确定性。
        assert!(
            !req.contains("Authorization:"),
            "登记请求不该带 Authorization 头：{req}"
        );
    }

    /// 真中心的错误体是 `{"error":{"message":…,"code":…}}`。只读顶层 reason 的话，
    /// 现场看到的就是「登记被拒：HTTP 403」而判定被丢掉。
    #[test]
    fn reads_the_center_error_shape_too() {
        let (code, msg) = center_verdict(
            r#"{"error":{"message":"link secret was retired","code":"link_secret_retired"}}"#,
        );
        assert_eq!(code, RETIRED, "作废这件事必须读得出来：{code}");
        assert!(msg.contains("retired"), "判定文字要带回来：{msg}");
        // 老口径（测试里的假中心、以及更早的中心）仍然认。
        let (code2, msg2) =
            center_verdict(r#"{"ok":false,"status":"setup_key_rejected","reason":"无礼"}"#);
        assert_eq!(code2, "setup_key_rejected");
        assert_eq!(msg2, "无礼");
        // 前端 HTML / 反代页面：什么都读不出，但不炸。
        let (code3, _) = center_verdict("<html>502</html>");
        assert_eq!(code3, "");
    }

    /// 「本机 link_secret 已作废」不在这里报错，而是当一次正常回复交回调用方 ——
    /// 调用方据此换发新身份（见 replace_retired_identity）。这条交不出去，桩就只能一直 401。
    #[tokio::test]
    async fn retired_secret_comes_back_as_a_verdict_not_an_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"error":{"message":"this link_secret was retired","code":"link_secret_retired"}}"#;
            let resp = format!(
                "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        let base = format!("http://{addr}");
        let body = serde_json::json!({"setup_key":"sk-web-KEY","link_secret":"dead-secret"});
        let reply = send_enroll(&base, &body)
            .await
            .expect("作废要交回调用方，不是报错");
        assert_eq!(reply.status, RETIRED);
        assert!(
            reply.reason.contains("retired"),
            "带上中心的原话：{}",
            reply.reason
        );
        let _ = server.await;
    }

    #[tokio::test]
    async fn http_401_surfaces_center_reason() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 256];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"ok":false,"status":"setup_key_rejected","reason":"setup-key 无效"}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        let base = format!("http://{addr}");
        let body = serde_json::json!({
            "setup_key": "sk-nope",
            "link_secret": "24326f6ef501f297057a5026442720e7",
        });
        let err = send_enroll(&base, &body).await.expect_err("401 必须报错");
        let msg = err.to_string();
        assert!(msg.contains("401"), "没带上状态码：{msg}");
        assert!(msg.contains("setup-key 无效"), "没带中心的 reason：{msg}");
        let _ = server.await;
    }

    /// 现场原话必须被认出来：卫星在花名册模式下拒的就是这一句。
    /// 认不出来的代价是「桩一直重连、界面永远离线没有任何模型」而没人知道该重跑安装器。
    #[test]
    fn recognizes_the_roster_rejection_seen_in_the_field() {
        let field =
            "与隧道 wss://x.ei.ac.cn:19191/satnet/tunnel 完成 WS 握手失败: 401 Unauthorized \
                     — 服务端说：link_secret is not in the center-signed roster";
        assert!(
            looks_like_identity_rejection(field),
            "现场那句被漏掉：{field}"
        );
        assert!(
            looks_like_identity_rejection("完成 WS 握手失败: 403 Forbidden — unknown node"),
            "中心直连时的同类拒绝也要认"
        );
    }

    /// 卫星自己还没拿到名册不是本机身份的错：误判会把好端端的节点拆成两份档案。
    #[test]
    fn does_not_mistake_the_satellites_own_transients_for_our_identity() {
        assert!(
            !looks_like_identity_rejection("401 Unauthorized — no verified node roster yet"),
            "卫星过渡态被当成了本机身份问题"
        );
        assert!(
            !looks_like_identity_rejection("完成 WS 握手失败: 503 Service Unavailable"),
            "中心关闭/网络抖动不该触发换身份"
        );
        assert!(
            !looks_like_identity_rejection("连接超时"),
            "没有拒绝状态码就不算身份被拒"
        );
    }

    /// 没有凭据时hint必须给出可执行的下一步：setup_key 登记完即焚，光重跑安装器不自愈。
    #[test]
    fn hint_tells_the_operator_what_to_run_when_no_credential_is_left() {
        let no_key = identity_rejected_hint(false);
        assert!(
            no_key.contains("--setup-key"),
            "没告诉他下一步带凭据：{no_key}"
        );
        assert!(
            no_key.contains("install.sh"),
            "没给出可执行的命令：{no_key}"
        );
        let with_key = identity_rejected_hint(true);
        assert!(
            with_key.contains("复查"),
            "有凭据时应说明会复查登记：{with_key}"
        );
        assert!(
            with_key.contains("5 分钟"),
            "新身份要等卫星取名册，这个等待要说清：{with_key}"
        );
    }

    /// 装机那一次的请求形状：模型清单跟着登记出去。
    ///
    /// 现场坑：桩装好了，管理端「一个模型都没有」，要等这台机器拨通隧道、或卫星顺带上报
    /// 才补齐（实测 3 分半起）。清单此刻就在本机引擎里，登记是它离中心最近的一次。
    ///
    /// 同时钉住一条边界：对外用的是**规范名**（platform_model），与运行期 `models` 帧同一
    /// 口径 —— 登记报 `/root/models/x.gguf`、运行期报 `x`，中心就出现两份清单。
    #[test]
    fn enroll_body_carries_the_model_claim_with_wire_names() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-enroll-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");
        let cli =
            super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::super::config::Config::resolve(&cli).expect("解析配置");

        let claimed = vec![
            EngineModel {
                name: "qwen3:4b".to_string(),
                platform_model: "qwen3:4b".to_string(),
                context: 32768,
                ..Default::default()
            },
            EngineModel {
                name: "gpt-4o:latest".to_string(),
                ..Default::default()
            },
        ];
        let body = enroll_body(&cfg, "sk-web-KEY", &claimed);
        let models = body["models"].as_array().expect("models 数组").clone();
        assert_eq!(models.len(), 2, "清单没跟着登记出去：{body}");
        assert_eq!(
            models[0]["platform_model"].as_str().expect("对外名"),
            "qwen3:4b",
            "登记与运行期上报必须是同一套对外名"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 说不了就说不了：不带字段，别用空数组冒充「这台机器没有模型」。
    #[test]
    fn enroll_body_omits_the_models_field_when_there_is_nothing_to_claim() {
        use clap::Parser;

        let dir = std::env::temp_dir().join(format!("stubd-enroll-noclaim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时配置目录");
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写临时配置");
        let cli =
            super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let cfg = super::super::config::Config::resolve(&cli).expect("解析配置");

        let body = enroll_body(&cfg, "sk-web-KEY", &[]);
        assert!(
            body.get("models").is_none(),
            "列不到模型时不该带 models（中心把空清单当成明确的断供）：{body}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 标记落在**这台桩自己报的那个状态目录**里：`--print-paths` 报的是 `cfg.state_dir`，
    /// `enroll.ok` 就必须在那儿。安装器以 root 跑那一次 `--enroll` 时把 `STUB_STATE_DIR` 钉成
    /// systemd 单元里同一个目录，服务（`User=stubd`）才读得见装机那次落下的标记；不然下次
    /// 开机多打一次中心，而现场看起来只是「日志里又多了一条登记」。
    #[test]
    fn the_enroll_marker_lands_in_the_state_dir_this_stub_reports() {
        use clap::Parser;
        let base = std::env::temp_dir().join(format!("stubd-enroll-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cfg_dir = base.join("etc");
        std::fs::create_dir_all(&cfg_dir).expect("建配置目录");
        let file = cfg_dir.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写配置");

        let cli = super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let mut cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        // 装机的安装器与服务对齐状态目录靠的就是这个值；这里直接改它，验证标记跟着它走
        let pinned = base.join("state");
        cfg.state_dir = pinned.to_string_lossy().to_string();

        assert_eq!(marker_path(&cfg), pinned.join(MARKER_FILE), "标记应在 cfg.state_dir 里");
        assert!(!already_enrolled(&cfg), "没登过不该说登过");
        mark_enrolled(&cfg, "node-77");
        assert!(already_enrolled(&cfg), "登过就该认");
        // 同一份配置、换了 link_secret（= 换一台机器）：标记必须失效
        cfg.link_secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        assert!(!already_enrolled(&cfg), "换了 secret 还认旧标记 = 拿废钥匙敲门");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 老配置里遗留的 setup_key（0.1.35 及以前的安装器写进去的）：档案早就落成了，这行就是尾巴。
    /// 烧掉文件里那一行、内存里也清掉 —— 否则「这次启动到底还会不会拿它打中心」说不清。
    #[test]
    fn leftover_setup_key_is_burned_from_the_config_and_from_memory() {
        use clap::Parser;
        let base = std::env::temp_dir().join(format!("stubd-enroll-burn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("建临时目录");
        let file = base.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nsetup_key = \"sk-LEGACY-LEFTOVER-0000000000\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写配置");

        let cli = super::super::config::Cli::parse_from(["stubd", "--config", file.to_str().unwrap()]);
        let mut cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        assert_eq!(cfg.setup_key_source, "config file", "这份配置的凭据来自文件");
        drop_leftover_setup_key(&mut cfg);

        let after = std::fs::read_to_string(&file).expect("读回配置");
        assert!(!after.contains("sk-LEGACY-LEFTOVER"), "配置里那行没删掉：{after}");
        assert!(
            after.contains("24326f6ef501f297057a5026442720e7"),
            "link_secret 不该被动：{after}"
        );
        assert!(cfg.setup_key.trim().is_empty(), "内存里那份也该清掉");
        // 再跑一次不该炸（重启循环里这条会被反复调用）
        drop_leftover_setup_key(&mut cfg);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 命令行 / 环境变量给的凭据**没有落盘**可言：不该被「清理遗留」这条路误当成文件里的东西
    /// 去改写配置（更不该顺手把进程自己那份清没，让这次登记失去凭据）。
    #[test]
    fn a_key_given_on_the_command_line_is_not_touched_as_a_leftover() {
        use clap::Parser;
        let base = std::env::temp_dir().join(format!("stubd-enroll-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("建临时目录");
        let file = base.join("config.toml");
        std::fs::write(
            &file,
            "link_secret = \"24326f6ef501f297057a5026442720e7\"\nengine_base = \"http://127.0.0.1:11434\"\n",
        )
        .expect("写配置");

        let cli = super::super::config::Cli::parse_from([
            "stubd",
            "--config",
            file.to_str().unwrap(),
            "--setup-key",
            "sk-FROM-CLI-0000000000000000000",
        ]);
        let mut cfg = super::super::config::Config::resolve(&cli).expect("解析配置");
        assert_eq!(cfg.setup_key_source, "cli", "凭据来源应是命令行");
        drop_leftover_setup_key(&mut cfg);
        assert_eq!(
            cfg.setup_key, "sk-FROM-CLI-0000000000000000000",
            "命令行给的那次机会不能被清掉"
        );
        let after = std::fs::read_to_string(&file).expect("读回配置");
        assert!(
            !after.contains("setup_key"),
            "命令行给的凭据不该被写进配置：{after}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
