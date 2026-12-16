//! 分身配置：用户自己的飞书机器人替他处理消息。本文件只放配置类型和默认值。

use serde::{Deserialize, Serialize};

use super::config::Bot;

/// 分身机器人固定的 bot id。
pub const AVATAR_BOT_ID: &str = "avatar";
/// 「发版 / 上线」这一类的 key：锁定，永远不自动回复。
pub const RELEASE_KEY: &str = "release";

/// 工作模式：关闭 / 辅助（只出草稿）/ 自动（按分类自动回复）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AvatarMode {
    Off,
    #[default]
    Assist,
    Auto,
}

/// 消息分类：决定哪些消息可以自动回复。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarCategory {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub name: String,
    /// 给模型看的分类说明。
    #[serde(default)]
    pub desc: String,
    /// 是否自动回复。
    #[serde(default)]
    pub auto: bool,
    /// 锁定：界面上不允许改成自动回复。
    #[serde(default)]
    pub locked: bool,
}

/// 要忽略的人。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarUser {
    #[serde(default)]
    pub union_id: String,
    #[serde(default)]
    pub name: String,
}

/// 要监听的群。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarGroup {
    #[serde(default)]
    pub chat_id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitPlatform {
    Gitee,
    GitHub,
    GitLab,
}

/// 凭据来源：系统钥匙串，或环境变量名。
/// 序列化成 `{"type":"keyring"}` / `{"type":"env","name":"X"}`（内部标签不支持元组变体，经中间表示转换）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CredSourceRepr", into = "CredSourceRepr")]
pub enum CredSource {
    Keyring,
    Env(String),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum CredSourceRepr {
    Keyring,
    Env { name: String },
}

impl From<CredSourceRepr> for CredSource {
    fn from(r: CredSourceRepr) -> Self {
        match r {
            CredSourceRepr::Keyring => CredSource::Keyring,
            CredSourceRepr::Env { name } => CredSource::Env(name),
        }
    }
}

impl From<CredSource> for CredSourceRepr {
    fn from(s: CredSource) -> Self {
        match s {
            CredSource::Keyring => CredSourceRepr::Keyring,
            CredSource::Env(name) => CredSourceRepr::Env { name },
        }
    }
}

/// 一条 Git 平台凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredential {
    pub platform: GitPlatform,
    #[serde(default)]
    pub host: String,
    pub source: CredSource,
}

/// 分身能做的事。默认全部关闭。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarAbilities {
    /// 允许写操作（发消息之外的写：建单、改状态等）。
    #[serde(default)]
    pub write: bool,
    /// 允许提交代码 / 开合并请求。
    #[serde(default)]
    pub code_mr: bool,
    #[serde(default)]
    pub git_credentials: Vec<GitCredential>,
}

/// 一项自动化的档位：关（不介入）/ 要确认（进待确认，主人点了才执行）/ 自动（直接执行）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoLevel {
    Off,
    #[default]
    Confirm,
    Auto,
}

/// 分身的自动化开关。默认都是「要确认」。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarAutomations {
    /// 有人请你审核 / 合并 PR，且审查准入时：合并 PR 并回复。
    #[serde(default)]
    pub merge_pr: AutoLevel,
    /// 有人请你审核 / 合并 PR，但还没审查（或审的不是最新提交）时：回复对方先提审。
    #[serde(default)]
    pub ask_review: AutoLevel,
}

/// 一条交给 AI 判断的「不用回复」规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreRule {
    /// 一句话说明什么样的消息不用回
    #[serde(default)]
    pub text: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// 自动忽略：不需要回复的消息直接记为已忽略，不起草、不发。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarIgnore {
    /// 整条消息就是这些短语（忽略大小写和结尾的标点、语气词）时直接忽略，不跑 AI。
    #[serde(default)]
    pub phrases: Vec<String>,
    /// 交给 AI 判断的规则，符合任一条就忽略。
    #[serde(default)]
    pub rules: Vec<IgnoreRule>,
}

impl Default for AvatarIgnore {
    fn default() -> Self {
        let rule = |text: &str, enabled: bool| IgnoreRule { text: text.to_string(), enabled };
        AvatarIgnore {
            phrases: ["好的", "好", "收到", "谢谢", "感谢", "ok", "嗯", "嗯嗯", "了解", "👍", "[赞]", "[OK]"]
                .map(String::from)
                .to_vec(),
            rules: vec![
                rule("对方只是回「收到 / 好的 / 谢谢」或发了个表情，不需要我再说什么", true),
                rule("对方只是告诉我一个结果或进展，没在问我、也不需要我做什么或表态", true),
                rule("群里的通知、播报、转发类消息，不是在跟我说话", false),
            ],
        }
    }
}

fn default_bot() -> Bot {
    Bot::new_default(AVATAR_BOT_ID, "分身", "")
}

fn yes() -> bool {
    true
}

fn default_min_confidence() -> f32 {
    0.8
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarConfig {
    #[serde(default = "default_bot")]
    pub bot: Bot,
    /// 主技能名（定义「像本人一样回复」的那个 skill）。
    #[serde(default)]
    pub main_skill: String,
    #[serde(default)]
    pub mode: AvatarMode,
    /// 监听私聊。
    #[serde(default = "yes")]
    pub watch_p2p: bool,
    /// 监听群里 @ 我。
    #[serde(default = "yes")]
    pub watch_at_me: bool,
    #[serde(default)]
    pub groups: Vec<AvatarGroup>,
    #[serde(default)]
    pub ignore_users: Vec<AvatarUser>,
    #[serde(default)]
    pub abilities: AvatarAbilities,
    #[serde(default = "default_categories")]
    pub categories: Vec<AvatarCategory>,
    /// 命中这些词一律不自动回复。
    #[serde(default = "default_hard_keywords")]
    pub hard_keywords: Vec<String>,
    /// 自动回复所需的最低置信度。
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f32,
    #[serde(default)]
    pub automations: AvatarAutomations,
    /// 不需要回复的消息自动忽略。
    #[serde(default)]
    pub ignore: AvatarIgnore,
}

fn cat(key: &str, name: &str, desc: &str, auto: bool, locked: bool) -> AvatarCategory {
    AvatarCategory {
        key: key.to_string(),
        name: name.to_string(),
        desc: desc.to_string(),
        auto,
        locked,
    }
}

/// 默认分类：进度 / 链接 / 确认 默认自动，其余人工；发版锁定。
pub fn default_categories() -> Vec<AvatarCategory> {
    vec![
        cat("prog", "问进度", "问某件事做到哪了、什么时候好", true, false),
        cat("link", "要文档 / 链接", "要文档、链接、账号地址、表格", true, false),
        cat("ok", "简单确认 / 打招呼", "只需要「收到 / 好的 / 我看下」的", true, false),
        cat("bug", "问 bug / 查问题", "报 bug、问为啥报错、数据对不上", false, false),
        cat("req", "需求 / 排期", "提需求、问排期、加活", false, false),
        cat(RELEASE_KEY, "发版 / 上线", "发版、上线、回滚", false, true),
    ]
}

/// 默认硬关键词：出现就不自动回复。
pub fn default_hard_keywords() -> Vec<String> {
    ["发版", "上线", "回滚", "删除", "撤回", "审批", "合同", "金额", "付款", "报价"]
        .map(String::from)
        .to_vec()
}

impl AvatarConfig {
    pub fn new(mut bot: Bot, main_skill: String) -> Self {
        // 分身的 bot id 固定
        bot.id = AVATAR_BOT_ID.to_string();
        AvatarConfig {
            bot,
            main_skill,
            mode: AvatarMode::Assist,
            watch_p2p: true,
            watch_at_me: true,
            groups: Vec::new(),
            ignore_users: Vec::new(),
            abilities: AvatarAbilities::default(),
            categories: default_categories(),
            hard_keywords: default_hard_keywords(),
            min_confidence: default_min_confidence(),
            automations: AvatarAutomations::default(),
            ignore: AvatarIgnore::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::AppConfig;

    #[test]
    fn old_config_without_avatar_loads() {
        let cfg: AppConfig = serde_json::from_str(r#"{"bots":[]}"#).unwrap();
        assert!(cfg.avatar.is_none());
    }

    #[test]
    fn defaults_match_spec() {
        let c = AvatarConfig::new(Bot::new_default("avatar", "小李助理", "cli_x"), "my-skill".into());
        assert_eq!(c.mode, AvatarMode::Assist);
        assert_eq!(c.min_confidence, 0.8);
        let auto: Vec<_> = c.categories.iter().filter(|x| x.auto).map(|x| x.key.as_str()).collect();
        assert_eq!(auto, ["prog", "link", "ok"]);
        assert!(c.categories.iter().any(|x| x.key == "release" && x.locked && !x.auto));
        assert!(!c.abilities.write && !c.abilities.code_mr);
        assert!(c.hard_keywords.contains(&"发版".to_string()));
        assert!(c.watch_p2p && c.watch_at_me);
    }

    #[test]
    fn default_lists_exact() {
        let c = AvatarConfig::new(Bot::new_default("other", "x", "cli_x"), "s".into());
        assert_eq!(c.bot.id, AVATAR_BOT_ID);
        assert_eq!(
            c.hard_keywords,
            ["发版", "上线", "回滚", "删除", "撤回", "审批", "合同", "金额", "付款", "报价"]
        );
        let names: Vec<_> = c.categories.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(
            names,
            ["问进度", "要文档 / 链接", "简单确认 / 打招呼", "问 bug / 查问题", "需求 / 排期", "发版 / 上线"]
        );
        assert_eq!(serde_json::to_string(&GitPlatform::GitHub).unwrap(), r#""github""#);
    }

    #[test]
    fn cred_source_serde() {
        let s = serde_json::to_string(&CredSource::Env("GITEE_TOKEN".into())).unwrap();
        assert_eq!(s, r#"{"type":"env","name":"GITEE_TOKEN"}"#);
        let k = serde_json::to_string(&CredSource::Keyring).unwrap();
        assert_eq!(k, r#"{"type":"keyring"}"#);
    }

    #[test]
    fn avatar_config_roundtrip_and_partial() {
        let c = AvatarConfig::new(Bot::new_default("avatar", "x", "cli_x"), "s".into());
        let back: AvatarConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        // 只给 bot 字段，其余走默认
        let mut v = serde_json::to_value(&c).unwrap();
        let bot = v["bot"].clone();
        v = serde_json::json!({ "bot": bot });
        let p: AvatarConfig = serde_json::from_value(v).unwrap();
        assert_eq!(p.mode, AvatarMode::Assist);
        assert_eq!(p.min_confidence, 0.8);
        assert!(p.watch_p2p);
        assert_eq!(p.categories.len(), 6);
        // 老配置没有自动化：两项都是「要确认」
        assert_eq!(p.automations.merge_pr, AutoLevel::Confirm);
        assert_eq!(p.automations.ask_review, AutoLevel::Confirm);
        let a: AvatarAutomations = serde_json::from_str(r#"{"merge_pr":"auto","ask_review":"off"}"#).unwrap();
        assert_eq!((a.merge_pr, a.ask_review), (AutoLevel::Auto, AutoLevel::Off));
    }
}
