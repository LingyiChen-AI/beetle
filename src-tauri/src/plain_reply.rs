//! 普通气泡回复（飞书 `text` 消息不渲染 Markdown）：把模型写的 Markdown 转回以前的纯文本格式，
//! 标题 `### 结论` → `【结论】`，去掉加粗、行内代码的标记，表格每行转成「- 列1：列2；列3」，
//! 代码块去掉围栏只留内容，链接 `[文字](地址)` → `文字 地址`。选了卡片回复时不走这里。

/// Markdown → 群里普通消息用的纯文本。
pub fn markdown_to_plain(md: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_code = false;
    let mut table_header: Option<Vec<String>> = None;
    for raw in md.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            out.push(line.to_string());
            continue;
        }
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() > 1 {
            let cells: Vec<String> = trimmed[1..trimmed.len() - 1].split('|').map(|c| inline(c.trim())).collect();
            if cells.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))) {
                continue; // 分隔行 |---|---|
            }
            if table_header.is_none() {
                table_header = Some(cells);
                continue;
            }
            let cells: Vec<&String> = cells.iter().filter(|c| !c.is_empty()).collect();
            match cells.split_first() {
                Some((first, rest)) if !rest.is_empty() => {
                    out.push(format!("- {first}：{}", rest.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("；")))
                }
                Some((first, _)) => out.push(format!("- {first}")),
                None => {}
            }
            continue;
        }
        if let Some(h) = table_header.take() {
            // 表格结束：只有表头没有数据行时，把表头当一行文字留下
            if out.last().is_none_or(|l| !l.starts_with("- ")) {
                out.push(h.join(" / "));
            }
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            out.push(format!("【{}】", inline(trimmed[hashes..].trim())));
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___") {
            out.push(String::new());
            continue;
        }
        let indent = &line[..line.len() - trimmed.len()];
        let body = if let Some(rest) = trimmed.strip_prefix("> ") { rest } else { trimmed };
        let body = if let Some(rest) = body.strip_prefix("* ") { format!("- {rest}") } else { body.to_string() };
        out.push(format!("{indent}{}", inline(&body)));
    }
    if let Some(h) = table_header {
        if out.last().is_none_or(|l| !l.starts_with("- ")) {
            out.push(h.join(" / "));
        }
    }
    // 合并多余空行
    let mut res: Vec<String> = Vec::new();
    for l in out {
        if l.trim().is_empty() && res.last().is_some_and(|p: &String| p.trim().is_empty()) {
            continue;
        }
        res.push(l);
    }
    while res.last().is_some_and(|l| l.trim().is_empty()) {
        res.pop();
    }
    res.join("\n")
}

/// 行内标记：链接、加粗 / 斜体、行内代码。
fn inline(s: &str) -> String {
    let s = links(s);
    let s = s.replace("**", "").replace("__", "");
    s.replace('`', "")
}

/// `[文字](地址)` → `文字 地址`（文字就是地址时只留一份）。
fn links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else { break };
        let url_part = &after[close + 2..];
        let Some(end) = url_part.find(')') else { break };
        let (text, url) = (&after[..close], &url_part[..end]);
        out.push_str(&rest[..open]);
        if text == url || text.is_empty() {
            out.push_str(url);
        } else {
            out.push_str(&format!("{text} {url}"));
        }
        rest = &url_part[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_bold_code_and_links() {
        let md = "### 结论\n根因是**翻页漏单**，见 `flows/list.py:120`。\n\n### 记录\n- **文档**：已写入 [链接](https://x.test/d)\n- issue：[https://g.test/1](https://g.test/1)";
        assert_eq!(
            markdown_to_plain(md),
            "【结论】\n根因是翻页漏单，见 flows/list.py:120。\n\n【记录】\n- 文档：已写入 链接 https://x.test/d\n- issue：https://g.test/1"
        );
    }

    #[test]
    fn tables_become_lines() {
        let md = "建议：\n\n| 新分组 | 放什么 | 解决什么问题 |\n|---|---|---|\n| **首页** | 待办 | 统一入口 |\n| **成长** | 课程 |  |\n\n结尾";
        assert_eq!(markdown_to_plain(md), "建议：\n\n- 首页：待办；统一入口\n- 成长：课程\n\n结尾");
    }

    #[test]
    fn code_blocks_keep_content_and_lists_keep_indent() {
        let md = "1. 第一\n   - 子项 **重点**\n\n```sql\nSELECT `a` FROM t\n```\n---\n> 引用";
        assert_eq!(markdown_to_plain(md), "1. 第一\n   - 子项 重点\n\nSELECT `a` FROM t\n\n引用");
    }

    #[test]
    fn plain_text_is_unchanged() {
        let t = "【结论】\n一句话\n\n【依据】\n代码：jev-rpa release/1 @ abc";
        assert_eq!(markdown_to_plain(t), t);
    }
}
