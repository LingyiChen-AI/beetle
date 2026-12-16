//! 自动发送判定：按固定顺序检查，命中第一条就转人工确认。

use super::result::AiResult;
use crate::store::avatar_config::{AvatarConfig, AvatarMode, RELEASE_KEY};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Send,
    /// 等人工确认，附中文原因。
    Pending(String),
}

pub struct DecideInput<'a> {
    pub cfg: &'a AvatarConfig,
    pub result: Option<&'a AiResult>,
    pub msg_text: &'a str,
    pub msg_age_ms: i64,
    pub recent_auto_in_chat: u32,
}

fn pending(s: impl Into<String>) -> Decision {
    Decision::Pending(s.into())
}

pub fn decide(i: &DecideInput) -> Decision {
    let cfg = i.cfg;
    // 1 模式关闭
    if cfg.mode == AvatarMode::Off {
        return pending("分身已关闭");
    }
    // 2 没有解析结果
    let Some(r) = i.result else {
        return pending("AI 没有给出结构化结果");
    };
    // 拟回复为空
    if r.reply.trim().is_empty() {
        return pending("AI 没有拟回复");
    }
    // 3 发版类型 / 硬关键词
    if r.category == RELEASE_KEY {
        return pending("发版 / 上线，一律等你确认");
    }
    if let Some(k) = cfg
        .hard_keywords
        .iter()
        .filter(|k| !k.is_empty())
        .find(|k| i.msg_text.contains(k.as_str()) || r.reply.contains(k.as_str()))
    {
        return pending(format!("提到「{k}」，一律等你确认"));
    }
    // 4 置信度
    if r.confidence < cfg.min_confidence {
        let n = (r.confidence * 100.0).round() as i32;
        return pending(format!("AI 对类型的把握只有 {n}%"));
    }
    // 5 消息太旧
    if i.msg_age_ms > 30 * 60 * 1000 {
        return pending("消息已过 30 分钟");
    }
    // 6 频率限制
    if i.recent_auto_in_chat >= 2 {
        return pending("这个会话 1 分钟内已自动发了 2 条");
    }
    // 7 类型要确认 / 不在清单里
    match cfg.categories.iter().find(|c| c.key == r.category) {
        None => return pending(format!("「{}」设的是要确认", r.category)),
        Some(c) => {
            if cfg.mode == AvatarMode::Assist && !c.auto {
                return pending(format!("「{}」设的是要确认", c.name));
            }
        }
    }
    Decision::Send
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::Bot;

    fn cfg(mode: AvatarMode) -> AvatarConfig {
        let mut c = AvatarConfig::new(Bot::new_default("avatar", "x", "cli_x"), "s".into());
        c.mode = mode;
        c
    }

    fn res(category: &str, confidence: f32) -> AiResult {
        AiResult {
            category: category.into(),
            confidence,
            conclusion: "c".into(),
            reply: "收到".into(),
            writes: vec![],
            pr_request: false,
            no_reply: false,
            ignore_reason: String::new(),
        }
    }

    fn run(cfg: &AvatarConfig, r: Option<&AiResult>, text: &str, age: i64, recent: u32) -> Decision {
        decide(&DecideInput { cfg, result: r, msg_text: text, msg_age_ms: age, recent_auto_in_chat: recent })
    }

    #[test]
    fn decide_assist_auto_category_sends() {
        let c = cfg(AvatarMode::Assist);
        let r = res("prog", 0.95);
        assert_eq!(run(&c, Some(&r), "做到哪了", 10_000, 0), Decision::Send);
    }

    #[test]
    fn decide_assist_confirm_category() {
        let c = cfg(AvatarMode::Assist);
        let r = res("bug", 0.95);
        assert_eq!(
            run(&c, Some(&r), "报错了", 10_000, 0),
            Decision::Pending("「问 bug / 查问题」设的是要确认".into())
        );
    }

    #[test]
    fn decide_auto_mode_sends_confirm_category() {
        let c = cfg(AvatarMode::Auto);
        let r = res("bug", 0.95);
        assert_eq!(run(&c, Some(&r), "报错了", 10_000, 0), Decision::Send);
    }

    #[test]
    fn decide_hard_keyword_blocks_auto_mode() {
        let c = cfg(AvatarMode::Auto);
        let r = res("prog", 0.95);
        assert_eq!(
            run(&c, Some(&r), "今晚能发版吗", 10_000, 0),
            Decision::Pending("提到「发版」，一律等你确认".into())
        );
    }

    #[test]
    fn decide_release_locked() {
        let c = cfg(AvatarMode::Auto);
        let r = res("release", 0.99);
        assert_eq!(
            run(&c, Some(&r), "好了吗", 10_000, 0),
            Decision::Pending("发版 / 上线，一律等你确认".into())
        );
    }

    #[test]
    fn decide_low_confidence() {
        let c = cfg(AvatarMode::Auto);
        let r = res("prog", 0.6);
        assert_eq!(
            run(&c, Some(&r), "做到哪了", 10_000, 0),
            Decision::Pending("AI 对类型的把握只有 60%".into())
        );
    }

    #[test]
    fn decide_parse_failed() {
        let c = cfg(AvatarMode::Auto);
        assert!(matches!(run(&c, None, "hi", 10_000, 0), Decision::Pending(_)));
    }

    #[test]
    fn old_message_never_auto() {
        let c = cfg(AvatarMode::Auto);
        let r = res("prog", 0.95);
        assert_eq!(
            run(&c, Some(&r), "做到哪了", 2 * 60 * 60 * 1000, 0),
            Decision::Pending("消息已过 30 分钟".into())
        );
    }

    #[test]
    fn rate_limit_two_per_minute() {
        let c = cfg(AvatarMode::Auto);
        let r = res("prog", 0.95);
        assert_eq!(
            run(&c, Some(&r), "做到哪了", 10_000, 2),
            Decision::Pending("这个会话 1 分钟内已自动发了 2 条".into())
        );
    }

    #[test]
    fn decide_off_and_empty_reply() {
        let r = res("prog", 0.95);
        assert_eq!(
            run(&cfg(AvatarMode::Off), Some(&r), "x", 0, 0),
            Decision::Pending("分身已关闭".into())
        );
        let mut e = res("prog", 0.95);
        e.reply = "  ".into();
        assert_eq!(
            run(&cfg(AvatarMode::Auto), Some(&e), "x", 0, 0),
            Decision::Pending("AI 没有拟回复".into())
        );
    }
}
