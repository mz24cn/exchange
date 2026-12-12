//! 模型命名：把「引擎上报的名字」变成「中心/卫星与消费者能请求的名字」。
//!
//! 为什么要这一层：单文件引擎（llama.cpp / llama-server，也包括拿本地目录起的 vLLM）
//! 会把它**启动参数里的那条路径**当成模型 id 报上来，例如
//! `/root/models/UI-Venus-2-9B-Q6_K_L.gguf`。中心把这个 id 原样写进
//! `channel.Models`（逗号分隔）与 `model_detail` 索引，于是消费者必须照抄一整条
//! 路径才能请求，面板上也是一排 `/root/...`；provider 想定价、想配 `model_ratio`
//! 也没有一个稳定的名字可用。
//!
//! 规则（刻意保持最小，只处理「根本没法用」的名字）：
//!
//! 1. 两端空白去掉；空名 → 不上报。
//! 2. 含 `,` 或控制字符 → 不上报。中心把模型清单拼成一个逗号分隔的字符串
//!    （`satnet/nodes.go::applyModels`），面板再按逗号拆开（`splitModels`），
//!    这类名字在协议里放不下：留着它，中心看到的是两个假模型，比少一个模型更难查。
//! 3. **只有像文件路径/模型文件的名字才改写**：`/` 开头、`\\` 开头的 UNC、串里出现 `\`、
//!    `C:\` / `C:/` 这类盘符前缀，或者最后一段以模型文件扩展名结尾（`.gguf` 等）。
//!    改写只有两步：取最后一段（`/` 和 `\` 都认），再去掉那一个模型文件扩展名。
//!       `/root/models/UI-Venus-2-9B-Q6_K_L.gguf` → `UI-Venus-2-9B-Q6_K_L`
//!       `D:\models\UI-Venus-2-9B-Q6_K_L.gguf`     → `UI-Venus-2-9B-Q6_K_L`
//!    取不到名字的（`/root/models/`、`/`、`C:\`）不上报，并说清楚是谁的名字取不出来。
//! 4. 其它一律透传：Ollama 的 `qwen2.5:7b-instruct-q4_K_M`、带命名空间的
//!    `library/x:latest`、带端口的 `host:5000/x:latest`、HF 风格 `org/repo-GGUF:Q4_K_M`、
//!    以及已经是规范名的，全部保持原样。**没有**「合法 id 也被截成 basename」的规则 ——
//!    引擎 id 里的 `/` 是命名空间，不是目录。
//! 5. 规范名撞车 → 只上报引擎顺序里的第一个，并点名「谁和谁撞了、留了哪个」。
//!    中心按名字索引模型（`model_detail`、冷启动预算、ability 索引），同一节点上留
//!    两条同名只会让路由与预算二义，不会多卖出一份算力。
//!
//! 取舍（写在这里，别等到线上才发现）：
//! - **不建「规范名 → 原始路径」的映射**。规范名就是请求里回传的名字，桩原样转给引擎。
//!   llama.cpp 系引擎不看（或宽松看）`model` 字段，所以这条路是通的；而**严格校验模型名**
//!   又用路径当 id 的引擎（vLLM 不带 `--served-model-name`、LM Studio 开了严格校验）会
//!   认不出来 —— 这种引擎请在引擎侧给个稳定名（`--served-model-name`），或用
//!   `--model-alias` 显式改名，而不是让桩去记原始路径。
//! - 名字长度不设上限：截断名字会造成「看着像同一个模型」，比长名字更难查
//!   （中心侧列宽/定价 key 是中心的事）。
//! - 大小写、空格、Unicode 一律不动：`/models/文心-7B.gguf` → `文心-7B`。
//! - 只去**一个**已知模型扩展名：`/m/x.tar.gz` → `x.tar.gz`（不是 `x`）。压缩过的
//!   `.gguf.gz` 也保持原样 —— 猜扩展名比留一个略丑的名字更容易出错。

use crate::frames::EngineModel;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// 会被当成「模型文件」的扩展名（小写比较）。只列单文件引擎真的会把整条路径当模型名
/// 上报的那几种。Ollama 的标签（`:q4_K_M`）、HF 仓库名（`xxx-GGUF`）都不带点，不会误伤。
const MODEL_FILE_EXTS: &[&str] = &[
    "gguf",
    "ggml",
    "safetensors",
    "onnx",
    "pt",
    "pth",
    "bin",
    "ckpt",
    "tflite",
];

/// 这个名字能不能装进中心的模型清单（逗号分隔字符串）。
pub fn carriable(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c != ',' && !c.is_control())
}

/// `C:\`、`c:/` —— 只认「单字母 + 冒号 + 分隔符」，避免把 `host:5000/x` 这类
/// 带端口的 registry 名当成盘符。
fn windows_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// 像不像一条本地文件路径。注意 `\\` 开头的 UNC（`\\nas\models\x.gguf`）也算。
fn path_like(s: &str) -> bool {
    s.starts_with('/') || s.starts_with('\\') || s.contains('\\') || windows_drive(s)
}

/// 最后一段。`/` 与 `\` 都算分隔符：Windows 上引擎报上来的就是命令行走传进来的写法
/// （`-m D:\models\x.gguf`），不会替你换成 `/`。
fn basename(s: &str) -> &str {
    match s.rfind(['/', '\\']) {
        Some(i) => &s[i + 1..],
        None => s,
    }
}

/// 去掉那一个模型文件扩展名；第二个返回值 = 确实去掉了。
fn strip_model_ext(name: &str) -> (&str, bool) {
    match name.rfind('.') {
        // i == 0 也判：整段只剩一个扩展名（`/models/.gguf`）不是模型名，剥完应当得到
        // 空名，由调用方跳过；不是模型扩展名的点开头（`.hidden`）走 else，原样留着。
        Some(i) => {
            let ext = name[i + 1..].to_ascii_lowercase();
            if MODEL_FILE_EXTS.contains(&ext.as_str()) {
                (&name[..i], true)
            } else {
                (name, false)
            }
        }
        None => (name, false),
    }
}

/// 为什么这个名字没法用（`platform_name` 失败的原因）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// 引擎报了空名（或只有空白）。
    Empty,
    /// 含逗号/控制字符，中心的逗号分隔清单装不下。
    Uncarriable,
    /// 路径取不出 basename（`/root/models/`、`/`、`C:\`），或去掉扩展名后什么都不剩。
    NoName,
}

impl Skip {
    pub fn why(&self) -> &'static str {
        match self {
            Skip::Empty => "引擎上报的是空名，中心与面板都没法按空名路由/定价",
            Skip::Uncarriable => "模型名含逗号或控制字符，中心的模型清单按逗号分隔，无法承载",
            Skip::NoName => "这是个路径，但取不出可请求的名字（末尾是分隔符，或去掉扩展名后为空）",
        }
    }
}

/// 规范名：引擎上报的名字 → 中心/面板/消费者用的名字。合法的引擎 id 原样返回。
pub fn canonical_name(raw: &str) -> Option<String> {
    platform_name(raw).ok()
}

pub fn platform_name(raw: &str) -> Result<String, Skip> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(Skip::Empty);
    }
    if !carriable(s) {
        return Err(Skip::Uncarriable);
    }
    let base = basename(s);
    let (stem, stripped) = strip_model_ext(base);
    // 既不像路径、也不像模型文件：ollama 的 `ns/name:tag`、带端口的 registry、
    // HF 的 `org/repo`、已经是规范名的 —— 一个字符都不动。
    if !path_like(s) && !stripped {
        return Ok(s.to_string());
    }
    let out = stem.trim();
    if out.is_empty() || out == "." || out == ".." {
        return Err(Skip::NoName);
    }
    Ok(out.to_string())
}

/// 中心回传给桩的名字可能是规范名、引擎原生名，或历史遗留的 `ollama/`、`openai/`
/// 前缀名。查冷启动预算表时把这几种写法都试一遍，别因为名字写法不同就退化成
/// 「没有冷启动预算」而把冷启动的请求掐死。
pub fn lookup_keys(model: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cand in lookup_candidates(model) {
        let v = cand.trim();
        if !v.is_empty() && !out.iter().any(|x| x == v) {
            out.push(v.to_string());
        }
    }
    out
}

/// 一个回传名字可能对应的几种写法。剥 `ollama/`、`openai/` 只对 Ollama 那种
/// `ns/name` 命名空间成立：`localhost:5000/x`、`hf.co/org/repo` 里的冒号/斜杠
/// 不是前缀，硬剥会得到一个假名字。
fn lookup_candidates(model: &str) -> Vec<String> {
    let mut out = vec![model.to_string()];
    if let Some(c) = canonical_name(model) {
        out.push(c);
    }
    for prefix in ["ollama/", "openai/"] {
        if let Some(rest) = model.strip_prefix(prefix) {
            out.push(rest.to_string());
            if !rest.contains('/') && !rest.contains(':') {
                if let Some(c) = canonical_name(rest) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// 这一条清单上对外可见的名字：中心优先看 `platform_model`，没有就退回 `name`
/// （与中心 `satnet/nodes.go::platformModelName` 一致）。
pub fn visible_name(m: &EngineModel) -> &str {
    if m.platform_model.is_empty() {
        m.name.as_str()
    } else {
        m.platform_model.as_str()
    }
}

/// `*` 通配匹配（`qwen2.5*`、`*embed*`）。`*` 之外的片段按顺序出现即可。
pub fn pattern_matches(pat: &str, s: &str) -> bool {
    if pat == "*" || pat == s {
        return true;
    }
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return false;
    }
    let mut rest = s;
    for (i, p) in parts.iter().copied().enumerate() {
        if p.is_empty() {
            continue;
        }
        match rest.find(p) {
            Some(idx) if (i > 0) || idx == 0 => rest = &rest[idx + p.len()..],
            _ => return false,
        }
    }
    true
}

/// 规范名 + provider 改名 + allow/deny，**不去重**（上报帧用的那份）。
///
/// 上报为什么要留着撞名的条目：中心按名字记供应选择，而「本人停过哪个模型」是按
/// `name`/`platform_model` 这一对名字迁移的（`satnet/nodes.go::applyModels` →
/// `model.CarrySupplySelection`）。桩要是先把撞名的条目丢掉，中心就看不见「这两条本地
/// 路径其实是两个模型、规范化后共用一个对外名字」这件事，于是「停过的选择」只能按剩下
/// 那一条搬 —— 被丢掉那条上的「停供」等于被 basename 撞名绕过。
/// 撞名照样只有一份对外名字（中心 `applyModels` 按名字索引，同名只留一条），桩这边把它
/// 记进 notes 让 provider 看得见，中心那边按「任一原名明确停过就按停供落」保守处理。
pub fn normalize_names(models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
    let mut kept: Vec<EngineModel> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for m in models {
        let raw = m.name.trim().to_string();
        match platform_name(&raw) {
            Err(skip) => notes.push(format!("丢弃模型 `{raw}`：{}", skip.why())),
            Ok(platform) => {
                let mut m = m;
                m.name = raw.clone();
                if platform != raw {
                    notes.push(format!(
                        "模型名 `{raw}` 上报为 `{platform}`（取最后一段、去模型文件后缀）"
                    ));
                }
                m.platform_model = platform;
                kept.push(m);
            }
        }
    }
    (kept, notes)
}

/// 发现层的唯一出入口：规范名写进 `platform_model`，引擎原生名留在 `name`
/// （只作诊断与 allow/deny/alias 的匹配键，不参与请求转发）；顺带丢弃上报名的条目，
/// 并把规范名撞名的挤掉（隧道目录用的就是这份，一个对外名字只出现一次）。
pub fn normalize(models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
    let (kept, mut notes) = normalize_names(models);
    let (kept, dup_notes) = dedupe(kept);
    notes.extend(dup_notes);
    (kept, notes)
}

/// 按对外可见名字去重：保留第一个，后面的丢弃并点名撞了谁。
/// 别名（`--model-alias`）之后也可能撞名，所以规范化与改名两处都会用到。
pub fn dedupe(models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
    let mut out: Vec<EngineModel> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for m in models {
        let name = visible_name(&m).to_string();
        if let Some(prev) = out.iter().find(|p| visible_name(p) == name) {
            // 引擎按路径报名很常见（同一份权重拷了两个目录），列前 4 个就说清了
            let head: Vec<&str> = out.iter().take(4).map(visible_name).collect();
            notes.push(format!(
                "丢弃模型 `{}`：与 `{}` 的对外名字都是 `{name}`（中心按名字索引模型，同名字留一条；现有 {}）",
                m.name,
                prev.name,
                head.join(" / ")
            ));
            continue;
        }
        out.push(m);
    }
    (out, notes)
}

/// 只丢「一模一样」的重复（引擎原名和对外名都相同），撞名的留着。
///
/// 同一份权重在引擎里被列两遍（`/models` 返回两条完全一样的 id）是引擎的毛病，留着它
/// 只会让中心 `model_detail` 二义；但「不同路径 → 同一个对外名字」是有信息量的证据，
/// 必须上报（见 normalize_names）。
fn drop_exact_duplicates(models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
    let mut out: Vec<EngineModel> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    for m in models {
        if out
            .iter()
            .any(|p| p.name == m.name && visible_name(p) == visible_name(&m))
        {
            dropped += 1;
            continue;
        }
        out.push(m);
    }
    if dropped > 0 {
        notes.push(format!(
            "引擎列出了 {dropped} 条完全一样的模型（引擎名与对外名都相同），只上报一条"
        ));
    }
    (out, notes)
}

/// 撞名的说明：同一个对外名字背后有几条引擎名字。目录里只显示一条，上报帧却都留着 ——
/// 两边的差别要在日志里说清楚，否则 provider 只看得到「少了一条」。
fn collision_notes(models: &[EngineModel]) -> Vec<String> {
    let mut notes: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for m in models {
        let name = visible_name(m).to_string();
        if seen.contains(&name) {
            continue;
        }
        seen.push(name.clone());
        let group: Vec<&EngineModel> = models.iter().filter(|x| visible_name(x) == name).collect();
        if group.len() < 2 {
            continue;
        }
        let engine_names: Vec<&str> = group.iter().map(|x| x.name.as_str()).collect();
        notes.push(format!(
            "上报 `{}`：引擎里 {} 条模型规范化成同一个对外名字（{}）。目录里只显示一条，\
             但每条都上报给中心 —— 本人对其中任何一条点过「停供」，中心都会按停供处理，\
             不会因为改名/换目录被放回路由；要只留一条，请用 --model-deny 或 --model-alias 明确取舍",
            name,
            group.len(),
            engine_names.join(" / ")
        ));
    }
    notes
}

/// provider 侧的目录策略（`--model-allow` / `--model-deny` / `--model-alias`）。
///
/// 所有上报入口都走这里，保证「中心看到的 = 面板看到的 = 消费者能请求的」：
/// hello_ack 后的首次上报、`advertise_interval_secs` 周期的复述、以及隧道里的
/// `GET /v1/models`、`GET /api/tags`。
#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub alias: Vec<(String, String)>,
}

impl Policy {
    pub fn new(allow: Vec<String>, deny: Vec<String>, alias: Vec<(String, String)>) -> Self {
        Policy { allow, deny, alias }
    }

    /// allow/deny 同时按引擎原名与对外名匹配：provider 只会写他看得到的那个名字，
    /// 而改了名之后「看得到的名字」也变了（`--model-deny /root/models/x.gguf` 与
    /// `--model-deny x` 都得生效）。
    fn hits(&self, pats: &[String], m: &EngineModel) -> bool {
        pats.iter()
            .any(|p| pattern_matches(p, &m.name) || pattern_matches(p, visible_name(m)))
    }

    /// 规范化 → provider 改名 → allow/deny → 再去重（改名可能撞车）。
    pub fn publish(&self, models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
        let (mut kept, mut notes) = normalize(models);
        for m in kept.iter_mut() {
            for (from, to) in &self.alias {
                if from != &m.name && from != visible_name(m) {
                    continue;
                }
                if !carriable(to) {
                    notes.push(format!(
                        "别名 `{from}={to}` 未生效：平台名含逗号或控制字符，中心的模型清单装不下"
                    ));
                    continue;
                }
                if to != visible_name(m) {
                    notes.push(format!("按 model_alias 上报：`{}` → `{to}`", m.name));
                }
                m.platform_model = to.clone();
                break;
            }
        }
        let before = kept.len();
        kept.retain(|m| {
            let allowed = self.allow.is_empty() || self.hits(&self.allow, m);
            allowed && !self.hits(&self.deny, m)
        });
        if kept.len() != before {
            notes.push(format!(
                "model_allow/model_deny 过滤：引擎列出 {before} 个，上报 {} 个",
                kept.len()
            ));
        }
        let (kept, dup) = dedupe(kept);
        notes.extend(dup);
        (kept, notes)
    }

    /// 上报帧（`models`）用的那份：同 `publish`，但**不按对外名字挤重**。
    ///
    /// 差别只影响撞名的条目：目录里一个对外名字只出现一次（两条同名的算力也卖不出两份），
    /// 上报帧却把每条引擎原名都留着，中心才看得见「这几条共用一个对外名字」，
    /// 才能把其中任何一条上的「停供」保守地带到新名字上，而不是让改名/换目录把它放开。
    pub fn publish_report(&self, models: Vec<EngineModel>) -> (Vec<EngineModel>, Vec<String>) {
        let (mut kept, mut notes) = normalize_names(models);
        for m in kept.iter_mut() {
            for (from, to) in &self.alias {
                if from != &m.name && from != visible_name(m) {
                    continue;
                }
                if !carriable(to) {
                    notes.push(format!(
                        "别名 `{from}={to}` 未生效：平台名含逗号或控制字符，中心的模型清单装不下"
                    ));
                    continue;
                }
                if to != visible_name(m) {
                    notes.push(format!("按 model_alias 上报：`{}` → `{to}`", m.name));
                }
                m.platform_model = to.clone();
                break;
            }
        }
        let before = kept.len();
        kept.retain(|m| {
            let allowed = self.allow.is_empty() || self.hits(&self.allow, m);
            allowed && !self.hits(&self.deny, m)
        });
        if kept.len() != before {
            notes.push(format!(
                "model_allow/model_deny 过滤：引擎列出 {before} 个，上报 {} 个",
                kept.len()
            ));
        }
        let (kept, dup) = drop_exact_duplicates(kept);
        notes.extend(dup);
        notes.extend(collision_notes(&kept));
        (kept, notes)
    }
}

/// 同一条说明只打一次。列模型每 `advertise_interval`（默认 15s）就跑一次，
/// 不去重的话同一条改名/丢弃提示会把日志刷满；集合有界，引擎名字一直换也不会一直涨。
pub fn warn_once(note: &str) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    const MAX_NOTES: usize = 128;
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut s) = seen.lock() {
        if s.contains(note) {
            return;
        }
        if s.len() >= MAX_NOTES {
            s.clear();
        }
        s.insert(note.to_string());
    }
    eprintln!("[stubd] 模型命名：{note}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::EngineModel;

    fn c(raw: &str) -> Option<String> {
        canonical_name(raw)
    }

    /// 用户实跑的那一条：单 GGUF 文件的绝对路径 → 干净可请求的名字。
    #[test]
    fn unix_gguf_path_becomes_the_bare_model_name() {
        assert_eq!(
            c("/root/models/UI-Venus-2-9B-Q6_K_L.gguf").as_deref(),
            Some("UI-Venus-2-9B-Q6_K_L")
        );
        // 相对路径、隐藏目录、huggingface 缓存目录：只看最后一段
        assert_eq!(c("models/x.gguf").as_deref(), Some("x"));
        assert_eq!(
            c(
                "/root/.cache/huggingface/hub/models--x--UI-Venus/snapshots/abc/UI-Venus-Q4_K_M.gguf"
            )
            .as_deref(),
            Some("UI-Venus-Q4_K_M")
        );
        // 不带后缀的目录名（llama.cpp 也认目录）：只取 basename
        assert_eq!(
            c("/root/models/UI-Venus-2-9B-Q6_K_L").as_deref(),
            Some("UI-Venus-2-9B-Q6_K_L")
        );
    }

    /// Windows 上引擎报的是命令行走传进来的写法，不会替你把 `\` 换成 `/`。
    #[test]
    fn windows_paths_use_the_same_rule() {
        assert_eq!(
            c("D:\\models\\UI-Venus-2-9B-Q6_K_L.gguf").as_deref(),
            Some("UI-Venus-2-9B-Q6_K_L")
        );
        assert_eq!(c("C:/Users/u/models/x.gguf").as_deref(), Some("x"));
        assert_eq!(
            c("\\\\nas\\models\\DeepSeek-R1-Q4_K_M.gguf").as_deref(),
            Some("DeepSeek-R1-Q4_K_M")
        );
        // 混合分隔符（PowerShell 里两种都会出现）
        assert_eq!(c("D:\\models/sub/x.gguf").as_deref(), Some("x"));
        // 只给了文件名（在 cwd 里起的 llama-server）
        assert_eq!(c("UI-Venus-2-9B-Q6_K_L.gguf").as_deref(), Some("UI-Venus-2-9B-Q6_K_L"));
        // 不带后缀的裸目录名不是路径，不动
        assert_eq!(c("UI-Venus-2-9B"), Some("UI-Venus-2-9B".to_string()));
    }

    /// 相对路径也是路径：`models/foo.gguf` 是个文件，不是命名空间。
    /// 判据是「末段带模型文件后缀」，因此 `library/llama3:latest`、
    /// `hf.co/org/repo-GGUF:Q4_K_M`、`org/Mistral-7B-Instruct-v0.2-GGUF` 不会被误伤。
    #[test]
    fn relative_file_paths_are_normalized_too() {
        assert_eq!(c("models/foo.gguf").as_deref(), Some("foo"));
        assert_eq!(c("./models/foo.safetensors").as_deref(), Some("foo"));
        assert_eq!(c("models/sub/dir/x.bin").as_deref(), Some("x"));
        // 命名空间里没有模型文件后缀，一个字符都不动
        for raw in [
            "library/llama3:latest",
            "hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M",
            "org/Mistral-7B-Instruct-v0.2-GGUF",
            "registry.cn-hangzhou.aliyuncs.com/library/x:latest",
        ] {
            assert_eq!(c(raw).as_deref(), Some(raw), "{} 是命名空间，不该被去掉", raw);
        }
    }


    /// 合法引擎 id 一个字符都不动：这里的 `/` 是命名空间，不是目录。
    #[test]
    fn legal_engine_ids_pass_through_untouched() {
        for raw in [
            "qwen2.5-coder:1.5b-base",
            "qwen2.5:7b-instruct-q4_K_M",
            "library/llama3:latest",
            "registry.cn-hangzhou.aliyuncs.com/library/x:latest",
            "localhost:5000/mymodel:latest",
            "hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M",
            "ollama.com/library/gemma3:4b-it-q4_K_M",
            "meta-llama/llama-3.1-8b-instruct",
            "TheBloke/Mistral-7B-Instruct-v0.2-GGUF",
            "UI-Venus-2-9B-Q6_K_L", // 已经是规范名
            "text-embedding-nomic-embed-text-v1.5",
            "嵌套/子/模型:标签-v2.Q5",
            "llava-v1.6-mistral-7b-q4_K_M",
        ] {
            assert_eq!(c(raw).as_deref(), Some(raw), "`{raw}` 不该被改名");
        }
    }

    /// 空名、只剩分隔符、含逗号/控制字符：都不上报，且能说清是谁的问题。
    #[test]
    fn nameless_models_are_skipped_with_a_reason() {
        for raw in ["", "   "] {
            assert_eq!(platform_name(raw), Err(Skip::Empty), "`{raw}`");
        }
        for raw in ["/root/models/", "/", "\\", "C:\\", "C:/", "/root/models/.gguf"] {
            assert_eq!(platform_name(raw), Err(Skip::NoName), "`{raw}`");
        }
        // 中心把模型清单按逗号拼接，逗号名字必须先挡住
        assert_eq!(platform_name("a,b"), Err(Skip::Uncarriable));
        assert_eq!(platform_name("x\ty"), Err(Skip::Uncarriable));
        assert_eq!(platform_name("x\ny"), Err(Skip::Uncarriable));
        assert_eq!(platform_name("/root/mo dels/a,b.gguf"), Err(Skip::Uncarriable));
    }

    /// 重名去重：留引擎顺序里的第一个，并说清撞了谁。
    #[test]
    fn duplicate_visible_names_keep_the_first_and_say_who_lost() {
        let ms = vec![
            EngineModel {
                name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "UI-Venus-2-9B-Q6_K_L".into(),
                ..Default::default()
            },
            EngineModel {
                name: "/other/UI-Venus-2-9B-Q6_K_L.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "qwen2.5:1.5b".into(),
                ..Default::default()
            },
        ];
        let (kept, notes) = normalize(ms);
        let names: Vec<&str> = kept.iter().map(visible_name).collect();
        assert_eq!(names, vec!["UI-Venus-2-9B-Q6_K_L", "qwen2.5:1.5b"]);
        assert_eq!(kept[0].name, "/root/models/UI-Venus-2-9B-Q6_K_L.gguf");
        assert!(
            notes.iter().any(|n| n.contains("与") && n.contains("UI-Venus-2-9B-Q6_K_L")),
            "去重说明里没点名撞了谁：{notes:?}"
        );
        // 引擎按路径报名很常见（同一份权重拷了两个目录）：说明要截断，别刷屏
        assert!(notes.iter().all(|n| n.chars().count() < 220), "去重说明过长：{notes:?}");
    }

    /// 上报帧与目录的分工：目录里一个对外名字一条（同名的两条算力也卖不出两份），
    /// 上报帧却留着每条引擎原名 —— 中心按名字迁移供应选择，撞名证据一旦被挤掉，
    /// 「本人停过其中某条」就只能按剩下的那条搬，停供等于被 basename 撞名绕过。
    #[test]
    fn report_frame_keeps_collisions_and_drops_only_true_duplicates() {
        let ms = vec![
            EngineModel {
                name: "/root/models/a.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "/srv/models/a.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "/srv/models/a.gguf".into(), // 引擎把同一条列了两遍
                ..Default::default()
            },
        ];
        let policy = Policy::default();

        let (report, notes) = policy.publish_report(ms.clone());
        let reported: Vec<&str> = report.iter().map(visible_name).collect();
        assert_eq!(reported, vec!["a", "a"], "撞名的两条都得上报：{report:?}");
        let raws: Vec<&str> = report.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            raws,
            vec!["/root/models/a.gguf", "/srv/models/a.gguf"],
            "完全一样的那条只留一条"
        );
        assert!(
            notes.iter().any(|n| n.contains("同一个对外名字") && n.contains("/srv/models/a.gguf")),
            "撞名要在日志里点名：{notes:?}"
        );

        // 同一份清单进隧道目录时仍然只有一条：目录是「能请求的名字」，不是证据。
        let (listing, _) = policy.publish(ms);
        assert_eq!(listing.len(), 1);
        assert_eq!(visible_name(&listing[0]), "a");
    }

    /// allow/deny 与别名在上报那份里同样生效（少了这一步就会出现「目录里没有、中心却登记的有」）。
    #[test]
    fn report_frame_honours_alias_and_deny_too() {
        let ms = vec![
            EngineModel {
                name: "/m/x.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "/m/secret.gguf".into(),
                ..Default::default()
            },
        ];
        let policy = Policy::new(vec![], vec!["secret*".into()], vec![("x".into(), "public-x".into())]);
        let (report, _) = policy.publish_report(ms);
        assert_eq!(report.len(), 1);
        assert_eq!(visible_name(&report[0]), "public-x");
        assert_eq!(report[0].name, "/m/x.gguf", "引擎原名留在 name，只作匹配与诊断");
    }

    /// 引擎原生名留在 `name`（诊断、allow/deny/alias 的匹配键），
    /// 对外可见名写在 `platform_model` —— 中心优先读后者。
    #[test]
    fn engine_name_stays_available_next_to_the_platform_name() {
        let (kept, _) = normalize(vec![EngineModel {
            name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
            ..Default::default()
        }]);
        assert_eq!(kept[0].name, "/root/models/UI-Venus-2-9B-Q6_K_L.gguf");
        assert_eq!(kept[0].platform_model, "UI-Venus-2-9B-Q6_K_L");
        assert_eq!(visible_name(&kept[0]), "UI-Venus-2-9B-Q6_K_L");

        // 普通 id：两个字段一样，线上报文与 0.1.8 完全一致
        let (kept, _) = normalize(vec![EngineModel {
            name: "qwen2.5:1.5b".into(),
            ..Default::default()
        }]);
        assert_eq!(kept[0].name, kept[0].platform_model);
    }

    /// 中心回传的写法可能是规范名、引擎原生名，或历史遗留前缀名，
    /// 冷启动预算必须还能查到 —— 查不到就等于把冷启动的请求掐死。
    #[test]
    fn cold_budget_lookup_covers_the_names_that_can_come_back() {
        let keys = lookup_keys("/root/models/UI-Venus-2-9B-Q6_K_L.gguf");
        assert!(keys.contains(&"UI-Venus-2-9B-Q6_K_L".to_string()), "{keys:?}");
        assert!(keys.contains(&"/root/models/UI-Venus-2-9B-Q6_K_L.gguf".to_string()));

        let keys = lookup_keys("ollama/qwen2.5:1.5b");
        assert!(keys.contains(&"qwen2.5:1.5b".to_string()), "{keys:?}");

        // 带端口 / 命名空间的合法 id 不是 `ollama/` 前缀，剥了会造出一个假名字
        let keys = lookup_keys("localhost:5000/mymodel:latest");
        assert_eq!(keys, vec!["localhost:5000/mymodel:latest".to_string()], "{keys:?}");
        let keys = lookup_keys("hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M");
        assert_eq!(keys, vec!["hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M".to_string()], "{keys:?}");

        // 去重：同一名字不重复查
        let keys = lookup_keys("qwen2.5:1.5b");
        assert_eq!(keys, vec!["qwen2.5:1.5b".to_string()]);
    }

    /// Unicode、空格、大小写都不动：只去路径前缀与文件后缀。
    #[test]
    fn names_are_not_case_folded_or_transliterated() {
        assert_eq!(c("/models/文心-7B.gguf").as_deref(), Some("文心-7B"));
        assert_eq!(c("D:\\模型\\X.gguf").as_deref(), Some("X"));
        assert_eq!(c("MiXeD-Case-Q6_K_L.gguf").as_deref(), Some("MiXeD-Case-Q6_K_L"));
        assert_eq!(c("  qwen2.5:1.5b  ").as_deref(), Some("qwen2.5:1.5b"));
        assert_eq!(c("UI Venus 2 9B.gguf").as_deref(), Some("UI Venus 2 9B"));
    }

    #[test]
    fn only_model_file_extensions_are_stripped_once() {
        assert_eq!(c("/m/x.gguf.gz").as_deref(), Some("x.gguf.gz")); // 不知道 gz 就别猜
        assert_eq!(c("/m/x.GGUF").as_deref(), Some("x"));
        assert_eq!(c("/m/x.safetensors").as_deref(), Some("x"));
        assert_eq!(c("/m/a.b.gguf").as_deref(), Some("a.b"));
        assert_eq!(c("/m/x.tar.gz").as_deref(), Some("x.tar.gz")); // 不是模型扩展名就整段留着
        assert_eq!(c("/m/x.bin").as_deref(), Some("x"));
        assert_eq!(c("qwen2.5:7b").as_deref(), Some("qwen2.5:7b")); // 点后面是版本号，不是后缀
        assert_eq!(c("/m/.hidden").as_deref(), Some(".hidden")); // 点开头的非模型名照抄
    }

    /// provider 改名（`--model-alias`）优先于规范化，且改名后撞名照样去重。
    #[test]
    fn alias_wins_over_normalization_and_is_named_in_the_notes() {
        let p = Policy::new(
            vec![],
            vec![],
            vec![(
                "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".to_string(),
                "ui-venus-local".to_string(),
            )],
        );
        let (kept, notes) = p.publish(vec![EngineModel {
            name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
            ..Default::default()
        }]);
        assert_eq!(visible_name(&kept[0]), "ui-venus-local");
        assert_eq!(kept[0].name, "/root/models/UI-Venus-2-9B-Q6_K_L.gguf");
        assert!(notes.iter().any(|n| n.contains("model_alias")), "{notes:?}");

        // 别名也允许写规范名（provider 看得见的是规范名）
        let p = Policy::new(
            vec![],
            vec![],
            vec![("UI-Venus-2-9B-Q6_K_L".to_string(), "ui-venus".to_string())],
        );
        let (kept, _) = p.publish(vec![EngineModel {
            name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
            ..Default::default()
        }]);
        assert_eq!(visible_name(&kept[0]), "ui-venus");

        // 装不进逗号清单的别名不生效，并且要说明原因
        let p = Policy::new(vec![], vec![], vec![("a".to_string(), "a,b".to_string())]);
        let (kept, notes) = p.publish(vec![EngineModel {
            name: "a".into(),
            ..Default::default()
        }]);
        assert_eq!(visible_name(&kept[0]), "a");
        assert!(notes.iter().any(|n| n.contains("别名")), "{notes:?}");
    }

    /// allow/deny 必须两种写法都管用：引擎原名与对外规范名。
    #[test]
    fn allow_and_deny_match_both_the_engine_name_and_the_reported_name() {
        let ms = || {
            vec![
                EngineModel {
                    name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
                    ..Default::default()
                },
                EngineModel {
                    name: "/root/models/private-7B.gguf".into(),
                    ..Default::default()
                },
            ]
        };
        let p = Policy::new(vec![], vec!["/root/models/private-7B.gguf".into()], vec![]);
        let (kept, _) = p.publish(ms());
        assert_eq!(kept.len(), 1, "按引擎原名 deny 没生效");
        assert_eq!(visible_name(&kept[0]), "UI-Venus-2-9B-Q6_K_L");

        let p = Policy::new(vec![], vec!["private*".into()], vec![]);
        let (kept, _) = p.publish(ms());
        assert_eq!(kept.len(), 1, "按规范名 deny 没生效");

        let p = Policy::new(vec!["UI-Venus*".into()], vec![], vec![]);
        let (kept, notes) = p.publish(ms());
        assert_eq!(kept.len(), 1, "按规范名 allow 没生效");
        assert!(notes.iter().any(|n| n.contains("过滤")), "{notes:?}");
    }

    #[test]
    fn pattern_matching_still_covers_the_old_wildcards() {
        assert!(pattern_matches("qwen2.5*", "qwen2.5:7b-instruct-q4_K_M"));
        assert!(pattern_matches("*embed*", "nomic-embed-text:latest"));
        assert!(!pattern_matches("qwen*", "llama3:latest"));
        assert!(pattern_matches("*", "anything"));
    }
}
