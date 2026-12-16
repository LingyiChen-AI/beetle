//! 解析 AI 最终输出里的结构化结果。

use serde::Deserialize;

/// AI 给出的结构化结果。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiResult {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub reply: String,
    #[serde(default)]
    pub writes: Vec<String>,
    /// 对方是不是在请主人审核 / 合并 PR（消息里的 PR 链接由客户端识别）。
    #[serde(default)]
    pub pr_request: bool,
    /// 符合主人设的「不用回复」规则（客户端据此自动忽略）。
    #[serde(default)]
    pub no_reply: bool,
    /// 命中了哪条规则、为什么。
    #[serde(default)]
    pub ignore_reason: String,
}

/// 最后一个 ```json 代码块（标记大小写不敏感）。外层 None = 没有代码块；
/// 内层 None = 有代码块但没有结尾。
fn last_json_block(text: &str) -> Option<Option<&str>> {
    // ASCII 小写化不改变字节偏移
    let lower = text.to_ascii_lowercase();
    let start = lower.rfind("```json")? + "```json".len();
    let rest = &text[start..];
    Some(rest.find("```").map(|end| rest[..end].trim()))
}

/// 从 `start`（必须是 `{`）开始找配平的结尾，返回结尾字节下标（识别字符串和转义）。
fn balanced_end(text: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, ch) in text[start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' if depth > 0 => in_str = true,
            '{' => depth += 1,
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 找出所有顶层配平的 `{...}` 片段；孤立的 `{` 配不上时从下一个 `{` 重新扫描。
fn balanced_objects(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(off) = text[pos..].find('{') {
        let start = pos + off;
        match balanced_end(text, start) {
            Some(end) => {
                out.push(&text[start..=end]);
                pos = end + 1;
            }
            None => pos = start + 1,
        }
    }
    out
}

fn parse_json(s: &str) -> Option<AiResult> {
    let mut r: AiResult = serde_json::from_str(s).ok()?;
    r.confidence = if r.confidence.is_nan() { 0.0 } else { r.confidence.clamp(0.0, 1.0) };
    Some(r)
}

/// 解析最终文本：有 json 代码块就只认最后一个（解析失败即 None，不退回更早的对象）；
/// 没有代码块才取最后一个能解析的配平 `{...}`。
pub fn parse_ai_result(final_text: &str) -> Option<AiResult> {
    if let Some(block) = last_json_block(final_text) {
        return block.and_then(parse_json);
    }
    balanced_objects(final_text).into_iter().rev().find_map(parse_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_last_json_block() {
        let t = "先说一下\n```json\n{\"category\":\"bug\",\"confidence\":0.5,\"conclusion\":\"a\",\"reply\":\"x\"}\n```\n改了\n```json\n{\"category\":\"prog\",\"confidence\":0.9,\"conclusion\":\"b\",\"reply\":\"y\",\"writes\":[\"w1\"]}\n```\n";
        let r = parse_ai_result(t).unwrap();
        assert_eq!(r.category, "prog");
        assert_eq!(r.reply, "y");
        assert_eq!(r.writes, vec!["w1".to_string()]);
    }

    #[test]
    fn parse_missing_block() {
        assert!(parse_ai_result("没有任何结构化内容").is_none());
    }

    #[test]
    fn parse_clamps_confidence() {
        let t = "```json\n{\"category\":\"prog\",\"confidence\":1.7,\"conclusion\":\"\",\"reply\":\"r\"}\n```";
        assert_eq!(parse_ai_result(t).unwrap().confidence, 1.0);
    }

    #[test]
    fn parse_bad_last_block_is_none() {
        let t = "```json\n{\"category\":\"prog\",\"confidence\":0.9,\"reply\":\"a\"}\n```\n```json\n{坏的\n```";
        assert!(parse_ai_result(t).is_none());
    }

    #[test]
    fn parse_uppercase_marker() {
        let t = "```JSON\n{\"category\":\"ok\",\"confidence\":0.9,\"reply\":\"r\"}\n```";
        assert_eq!(parse_ai_result(t).unwrap().category, "ok");
    }

    #[test]
    fn parse_stray_open_brace() {
        let t = "先 { 随手写一个 {\"category\":\"ok\",\"confidence\":0.9,\"reply\":\"r\"}";
        assert_eq!(parse_ai_result(t).unwrap().category, "ok");
    }

    #[test]
    fn parse_bare_object_fallback() {
        let t = "结果如下 {\"category\":\"ok\",\"confidence\":0.9,\"conclusion\":\"c\",\"reply\":\"收到}\"} 完";
        let r = parse_ai_result(t).unwrap();
        assert_eq!(r.category, "ok");
        assert_eq!(r.reply, "收到}");
        assert!(r.writes.is_empty());
    }
}
