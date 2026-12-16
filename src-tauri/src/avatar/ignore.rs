//! 自动忽略不需要回复的消息。
//!
//! - 短语：批次里每条消息去掉首尾空白、结尾标点和语气词后，都等于某个短语（忽略大小写），直接忽略，不跑 AI。
//! - 规则：写进提示词交给 AI 判断，AI 在结果里给 `no_reply: true` 就忽略（由 service 判断要不要采纳）。

use crate::store::avatar_config::AvatarIgnore;

/// 结尾可以去掉的标点和语气词。
const TAIL: &[char] = &[
    '。', '！', '!', '～', '~', '.', '，', ',', '、', '？', '?', '哈', '啊', '呀', '哦', '噢', '呢', '啦', '了', ' ', '\u{3000}',
];

fn normalize(s: &str) -> String {
    // 群消息开头的「@姓名 」去掉（可能 @ 了好几个人）
    let mut t = s.trim();
    while let Some(rest) = t.strip_prefix('@') {
        t = rest.split_once(char::is_whitespace).map(|(_, r)| r.trim_start()).unwrap_or("");
    }
    t.trim_end_matches(TAIL).trim().to_lowercase()
}

/// 批次里的消息全是忽略短语时，返回第一条命中的短语；否则 None。空批次不算命中。
pub fn phrase_hit<'a>(cfg: &'a AvatarIgnore, msgs: &[&str]) -> Option<&'a str> {
    if msgs.is_empty() {
        return None;
    }
    let phrases: Vec<(String, &str)> = cfg
        .phrases
        .iter()
        .map(|p| (normalize(p), p.as_str()))
        .filter(|(n, _)| !n.is_empty())
        .collect();
    let mut first = None;
    for m in msgs {
        let n = normalize(m);
        // 整条只有标点 / 语气词（如「哈哈」去掉后为空）也不当成短语命中，交给 AI
        let hit = phrases.iter().find(|(p, _)| !n.is_empty() && *p == n)?;
        first.get_or_insert(hit.1);
    }
    first
}

/// 启用的 AI 判断规则（去掉空的）。
pub fn active_rules(cfg: &AvatarIgnore) -> Vec<&str> {
    cfg.rules.iter().filter(|r| r.enabled).map(|r| r.text.trim()).filter(|t| !t.is_empty()).collect()
}

/// 写给 AI 的「不用回复」规则（追加在 prompt 末尾）；没有启用的规则时为空串。
pub fn prompt_note(cfg: &AvatarIgnore) -> String {
    let rules = active_rules(cfg);
    if rules.is_empty() {
        return String::new();
    }
    let list: String = rules.iter().enumerate().map(|(i, r)| format!("{}. {r}\n", i + 1)).collect();
    format!(
        "## 不需要回复的消息\n\n\
         主人设了下面这些「不用回复」的规则。消息符合其中任一条时，结果 JSON 里加 `\"no_reply\": true`，\
         `ignore_reason` 写一句命中了哪条、为什么，`reply` 留空；拿不准就当成要回复（`no_reply` 为 false）。\n\
         对方在问主人问题、请主人做事或表态时，不算不用回复。\n\n{list}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::avatar_config::IgnoreRule;

    fn cfg(phrases: &[&str]) -> AvatarIgnore {
        AvatarIgnore { phrases: phrases.iter().map(|s| s.to_string()).collect(), rules: vec![] }
    }

    #[test]
    fn phrase_matches_whole_message_ignoring_tail_and_case() {
        let c = cfg(&["好的", "收到", "OK", "👍"]);
        assert_eq!(phrase_hit(&c, &["好的哈"]), Some("好的"));
        assert_eq!(phrase_hit(&c, &["  收到！ "]), Some("收到"));
        assert_eq!(phrase_hit(&c, &["ok~"]), Some("OK"));
        assert_eq!(phrase_hit(&c, &["👍"]), Some("👍"));
        assert_eq!(phrase_hit(&c, &["收到", "好的"]), Some("收到"), "一批都是短语才算");
        assert_eq!(phrase_hit(&c, &["@李明 @王五 收到"]), Some("收到"), "群里开头的 @ 不算");
        assert_eq!(phrase_hit(&c, &["@李明"]), None, "只有 @ 没有内容的不算");
    }

    #[test]
    fn phrase_does_not_match_longer_or_mixed_messages() {
        let c = cfg(&["好的", "收到"]);
        assert_eq!(phrase_hit(&c, &["好的，那你今天能弄完吗"]), None);
        assert_eq!(phrase_hit(&c, &["收到", "顺便问下发版了吗"]), None, "有一条不是短语就不忽略");
        assert_eq!(phrase_hit(&c, &["好的?"]), Some("好的"));
        assert_eq!(phrase_hit(&c, &["哈哈"]), None, "去掉语气词为空的不算");
        assert_eq!(phrase_hit(&c, &[]), None);
        assert_eq!(phrase_hit(&cfg(&["", "  "]), &["  "]), None, "空短语不生效");
    }

    #[test]
    fn prompt_lists_only_enabled_rules() {
        let mut c = cfg(&[]);
        assert_eq!(prompt_note(&c), "");
        c.rules = vec![
            IgnoreRule { text: "只是说收到".into(), enabled: true },
            IgnoreRule { text: "群通知".into(), enabled: false },
            IgnoreRule { text: "  ".into(), enabled: true },
        ];
        let p = prompt_note(&c);
        assert!(p.contains("1. 只是说收到") && p.contains("no_reply"));
        assert!(!p.contains("群通知") && !p.contains("2."));
    }
}
