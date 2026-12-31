//! 代码审查机器人的结果：Agent 最终回复的结构化 JSON → 飞书消息卡片（蓝色标题头）。
//!
//! 最终回复约定（模板 `code-review.md`「最终结果」一节）：
//! `{"repo":"demo-service","pr":29,"title":"...","conclusion":"...","findings":[{"severity":"high|medium|low","status":"new|carried|resolved","text":"..."}],
//!   "additions":11822,"deletions":109,"files":69,"author":"张三","url":"https://...",
//!   "coverage":{"total":6,"reviewed":5,"skipped":[{"path":"a.sql","reason":"..."}]}}`（coverage 可缺省）
//!
//! 解析是宽松的：允许 ```json 代码块包裹、前后有多余文字；数字写成字符串也认；严重度 / 状态认中文写法。
//! 解析不了（不是 JSON、缺仓库或 PR 编号）返回 Err，调用方退回发纯文本。
//!
//! 卡片格式：
//! - 标题：`代码审查 demo-service #29，3 项发现`；没有未处理的发现时 `代码审查 demo-service #29，未发现问题`
//! - 正文分块（分隔线隔开）：PR 标题 + 灰色概要（仓库、作者、规模）/ 结论 / 发现（编号，严重度红橙灰）/ 上一轮已处理 /
//!   底注（审查覆盖、PR 评论是否同步）/「查看 PR」按钮。见 `render`。
//! - 纯文本兜底（`render_text`）沿用逐行格式：`【代码审查】…` / 标题 / 结论 / 发现 / 规模 / 覆盖 / 链接 / 评论结果。
//!
//! 每轮结果按 PR 存在 `<data>/pr-reviews/<平台>/<owner>/<repo>/<编号>.json`（owner / repo 小写），
//! 下一轮审查由 `pr_review_state.py` 读出来做增量对比。

use crate::dispatcher::pr_link::PrRef;
use crate::platform::paths;
use crate::pr_comment::CommentOutcome;
use crate::redact::redact;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

/// 结论最多显示多少字，超出截断加「…」。
const CONCLUSION_MAX: usize = 400;
/// 单条发现最多显示多少字。
const FINDING_MAX: usize = 300;
/// 卡片里最多列多少条发现（其余提示去运行日志看）。
const FINDINGS_SHOWN: usize = 20;
/// 覆盖行里最多列几个跳过的文件。
const COVERAGE_SKIPPED_SHOWN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    #[serde(alias = "High", alias = "HIGH", alias = "高", alias = "critical", alias = "严重")]
    High,
    #[serde(alias = "Medium", alias = "MEDIUM", alias = "中", alias = "med")]
    Medium,
    #[serde(alias = "Low", alias = "LOW", alias = "低")]
    Low,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::High => "高",
            Severity::Medium => "中",
            Severity::Low => "低",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingStatus {
    /// 本轮新发现
    #[default]
    #[serde(alias = "New", alias = "新发现", alias = "新")]
    New,
    /// 上一轮就有、这一轮还在（未处理）
    #[serde(alias = "Carried", alias = "未处理", alias = "遗留")]
    Carried,
    /// 上一轮有、这一轮已经改掉
    #[serde(alias = "Resolved", alias = "已处理", alias = "fixed")]
    Resolved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    #[serde(default)]
    pub status: FindingStatus,
    /// 一两句话的概括（飞书卡片只显示这个）。
    pub text: String,
    /// 以下是 PR 评论里展开的详情，都可缺省；类型写错当没有。
    /// 小标题：一句话说清问题。
    #[serde(default, deserialize_with = "lenient_string", skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// 涉及的位置（`文件:行号`），可以多个。
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<String>,
    /// 关键代码片段（原样，可多行）。
    #[serde(default, deserialize_with = "lenient_string", skip_serializing_if = "String::is_empty")]
    pub snippet: String,
    /// 展开说明，每条一段：改动前 / 改动后 / 影响 / 场景 / 已验证 / 建议……
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

/// 核对记录：审查时核对了什么、怎么核对的（PR 评论末尾展示）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Checks {
    /// 风险点与结论：每条「检查了什么 → 结论」。
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
    /// 覆盖范围说明：按模块 / 规则组列审了哪些文件。
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<String>,
    /// 实际执行：跑过的样例脚本、命令和结果。
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Vec::is_empty")]
    pub executed: Vec<String>,
}

impl Checks {
    pub fn is_empty(&self) -> bool {
        self.risks.is_empty() && self.scope.is_empty() && self.executed.is_empty()
    }
}

fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Null => String::new(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
        v => v.to_string(),
    })
}

/// 字符串数组；写成单个字符串也认，非字符串元素忽略。
fn lenient_strings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if !s.trim().is_empty() => vec![s],
        Value::Array(a) => a.into_iter().filter_map(|v| v.as_str().map(str::to_string)).filter(|s| !s.trim().is_empty()).collect(),
        _ => Vec::new(),
    })
}

fn lenient_findings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Finding>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(a) => a.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect(),
        _ => Vec::new(),
    })
}

fn lenient_checks<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Checks>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value::<Checks>(v).ok().filter(|c| !c.is_empty()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub repo: String,
    #[serde(deserialize_with = "lenient_u64")]
    pub pr: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub additions: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub deletions: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub files: u64,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub url: String,
    /// 本轮审查时的 PR head 提交（可选；下一轮据此判断代码有没有更新）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// ocr 审查覆盖率（可选）：ocr 给出的可审文件数、实际审过的数、跳过的文件和原因。
    /// 写坏了（类型不对）当没有，不影响整份结果的解析。
    #[serde(default, deserialize_with = "lenient_coverage", skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
    /// 次要发现（低严重度 / 待确认 / 建议项），PR 评论里单列一节；不计入「N 项发现」。
    #[serde(default, deserialize_with = "lenient_findings", skip_serializing_if = "Vec::is_empty")]
    pub minor: Vec<Finding>,
    /// 核对记录（可选）。
    #[serde(default, deserialize_with = "lenient_checks", skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
}

/// 跳过没审的文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    #[serde(default)]
    pub reason: String,
}

/// 审查覆盖率：`total` 为 ocr 给出的可审文件数，`reviewed` 为实际审过的数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    #[serde(default, deserialize_with = "lenient_u64")]
    pub total: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub reviewed: u64,
    #[serde(default, alias = "skipped_files")]
    pub skipped: Vec<SkippedFile>,
}

fn lenient_coverage<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Coverage>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// 数字也可能被写成字符串（`"29"`、`"+11822"`），都认；null 当 0。
fn lenient_u64<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
            .ok_or_else(|| serde::de::Error::custom("不是非负整数")),
        Value::String(s) => {
            let t = s.trim().trim_start_matches(['+', '#']).replace(',', "");
            t.parse().map_err(|_| serde::de::Error::custom(format!("不是数字：{s}")))
        }
        Value::Null => Ok(0),
        _ => Err(serde::de::Error::custom("不是数字")),
    }
}

impl ReviewResult {
    /// 还没处理的发现（新发现 + 上一轮遗留），按严重度从高到低，同级保持原顺序。
    pub fn open_findings(&self) -> Vec<&Finding> {
        let mut v: Vec<&Finding> = self.findings.iter().filter(|f| f.status != FindingStatus::Resolved).collect();
        v.sort_by_key(|f| f.severity);
        v
    }

    pub fn resolved_findings(&self) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.status == FindingStatus::Resolved).collect()
    }

    /// 发到群里之前把所有文字过一遍打码。
    pub fn redacted(&self) -> ReviewResult {
        let mut r = self.clone();
        for s in [&mut r.repo, &mut r.title, &mut r.conclusion, &mut r.author, &mut r.url] {
            *s = redact(s);
        }
        for f in r.findings.iter_mut().chain(r.minor.iter_mut()) {
            for s in [&mut f.text, &mut f.title, &mut f.snippet] {
                *s = redact(s);
            }
            for s in f.locations.iter_mut().chain(f.details.iter_mut()) {
                *s = redact(s);
            }
        }
        if let Some(c) = &mut r.checks {
            for s in c.risks.iter_mut().chain(c.scope.iter_mut()).chain(c.executed.iter_mut()) {
                *s = redact(s);
            }
        }
        if let Some(c) = &mut r.coverage {
            for s in &mut c.skipped {
                s.path = redact(&s.path);
                s.reason = redact(&s.reason);
            }
        }
        r
    }
}

fn try_parse(s: &str) -> Option<ReviewResult> {
    let r: ReviewResult = serde_json::from_str(s.trim()).ok()?;
    (!r.repo.trim().is_empty() && r.pr > 0).then_some(r)
}

/// 宽松解析最终回复：原文 → ```json 代码块里的内容 → 第一个 `{` 到最后一个 `}`。
pub fn parse(text: &str) -> Result<ReviewResult, String> {
    let text = text.trim().trim_start_matches('\u{feff}');
    if let Some(r) = try_parse(text) {
        return Ok(r);
    }
    if let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        // 跳过语言标记那一行（```json）
        let body = after.split_once('\n').map(|(_, b)| b).unwrap_or(after);
        if let Some(end) = body.find("```")
            && let Some(r) = try_parse(&body[..end])
        {
            return Ok(r);
        }
    }
    if let (Some(a), Some(b)) = (text.find('{'), text.rfind('}'))
        && a < b
        && let Some(r) = try_parse(&text[a..=b])
    {
        return Ok(r);
    }
    Err("最终回复里没有找到约定格式的审查结果 JSON（需要 repo、pr 字段）".into())
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// 一行里的文字：换行压成空格，免得一条发现在卡片里断成好几行。
fn one_line(s: &str, max: usize) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// 卡片标题。
pub fn card_title(r: &ReviewResult) -> String {
    let n = r.open_findings().len();
    if n == 0 {
        format!("代码审查 {} #{}，未发现问题", r.repo, r.pr)
    } else {
        format!("代码审查 {} #{}，{n} 项发现", r.repo, r.pr)
    }
}

/// 带轮次的标题：`代码审查 demo-service #29 第 2 轮，3 项发现`。
/// 第一轮却带着上一轮的结论（之前的轮次没归进话题）时不写轮次，免得自相矛盾。
fn round_title(r: &ReviewResult, round: u32) -> String {
    let title = card_title(r);
    if round < 2 && is_incremental(r) {
        return title;
    }
    match title.split_once('，') {
        Some((head, tail)) => format!("{head} 第 {round} 轮，{tail}"),
        None => title,
    }
}

/// 话题里的审查卡片：标题带轮次；`at` 是要提醒的人的 open_id（复审时发起人不一定在看这个话题）。
pub fn render_round(r: &ReviewResult, comment: &CommentOutcome, round: u32, at: Option<&str>) -> Value {
    let mut card = render(r, comment);
    card["header"]["title"]["content"] = round_title(r, round).into();
    if let (Some(id), Some(els)) = (at, card["elements"].as_array_mut()) {
        els.insert(0, md(format!("<at id={id}></at> 第 {round} 轮审完了")));
    }
    card
}

/// 复审是在话题外发起的：在那条消息下说一句结论和去哪看。
pub fn topic_pointer(r: &ReviewResult, round: u32) -> String {
    let result = match r.open_findings().len() {
        0 => "未发现问题".to_string(),
        n => format!("还有 {n} 项发现"),
    };
    format!("{} #{} 第 {round} 轮审完了：{result}，详情在这个 PR 的话题里。", r.repo, r.pr)
}

/// 这是不是一轮增量复审（结果里有上一轮的遗留或已处理项）。
fn is_incremental(r: &ReviewResult) -> bool {
    r.findings.iter().any(|f| f.status != FindingStatus::New)
}

fn status_note(f: &Finding, incremental: bool) -> &'static str {
    match f.status {
        FindingStatus::Carried => "（上一轮遗留，未处理）",
        FindingStatus::Resolved => "（上一轮发现，已处理）",
        FindingStatus::New if incremental => "（新发现）",
        FindingStatus::New => "",
    }
}

/// 卡片里一条发现的文字：有小标题时「标题：概括」，否则只有概括。
pub fn finding_summary(f: &Finding) -> String {
    let title = f.title.trim().trim_end_matches(['。', '：', ':']);
    let text = f.text.trim();
    if title.is_empty() || text.starts_with(title) {
        text.to_string()
    } else if text.is_empty() {
        title.to_string()
    } else {
        format!("{title}：{text}")
    }
}

fn finding_line(f: &Finding, incremental: bool) -> String {
    format!("- **[{}]** {}{}", f.severity.label(), status_note(f, incremental), one_line(&finding_summary(f), FINDING_MAX))
}

fn scale_line(r: &ReviewResult) -> String {
    let mut s = format!("规模：+{}/-{}，{} 个文件", r.additions, r.deletions, r.files);
    if !r.author.trim().is_empty() {
        s.push_str(&format!("，作者 {}", r.author.trim()));
    }
    s
}

/// 审查覆盖行：`审查覆盖：5/6 个文件，跳过 1 个（a.sql:无法取 diff）`；跳过的最多列 3 个，多的写「等」。
fn coverage_line(c: &Coverage) -> String {
    let mut s = format!("审查覆盖：{}/{} 个文件", c.reviewed, c.total);
    if !c.skipped.is_empty() {
        let shown: Vec<String> = c
            .skipped
            .iter()
            .take(COVERAGE_SKIPPED_SHOWN)
            .map(|f| {
                let path = one_line(&f.path, 120);
                let reason = one_line(&f.reason, 60);
                if reason.is_empty() { path } else { format!("{path}:{reason}") }
            })
            .collect();
        let more = if c.skipped.len() > COVERAGE_SKIPPED_SHOWN { " 等" } else { "" };
        s.push_str(&format!("，跳过 {} 个（{}{more}）", c.skipped.len(), shown.join("；")));
    }
    s
}

/// 卡片正文（飞书 markdown）。`link` 为 true 时 PR 链接写成可点的 markdown 链接（纯文本版写原样链接）。
fn body_lines(r: &ReviewResult, link: bool) -> Vec<String> {
    let mut lines = vec![format!("【代码审查】{} #{}", r.repo, r.pr)];
    if !r.title.trim().is_empty() {
        lines.push(one_line(&r.title, 120));
    }
    if !r.conclusion.trim().is_empty() {
        lines.push(format!("**结论**：{}", one_line(&r.conclusion, CONCLUSION_MAX)));
    }
    let open = r.open_findings();
    let incremental = is_incremental(r);
    if open.is_empty() {
        lines.push("**未发现问题**".to_string());
    } else {
        lines.push(format!("**发现 {} 项**", open.len()));
        for f in open.iter().take(FINDINGS_SHOWN) {
            lines.push(finding_line(f, incremental));
        }
        if open.len() > FINDINGS_SHOWN {
            lines.push(format!("- …另有 {} 项，机器人主人可在客户端「运行日志」里查看", open.len() - FINDINGS_SHOWN));
        }
    }
    let resolved = r.resolved_findings();
    if !resolved.is_empty() {
        lines.push(format!("**上一轮已处理 {} 项**", resolved.len()));
        for f in resolved.iter().take(FINDINGS_SHOWN) {
            lines.push(finding_line(f, incremental));
        }
    }
    if let Some(m) = minor_note(r) {
        lines.push(m);
    }
    lines.push(scale_line(r));
    if let Some(c) = &r.coverage {
        lines.push(coverage_line(c));
    }
    let url = r.url.trim();
    if !url.is_empty() {
        lines.push(if link { format!("[{url}]({url})") } else { url.to_string() });
    }
    lines
}

/// 严重度标签的颜色（飞书卡片 markdown 的 `<font color>`）。
fn severity_color(s: Severity) -> &'static str {
    match s {
        Severity::High => "red",
        Severity::Medium => "orange",
        Severity::Low => "grey",
    }
}

/// 卡片里的一条发现：`1. [中] （上一轮遗留，未处理）问题描述`，严重度带颜色。
fn card_finding(i: usize, f: &Finding, incremental: bool) -> String {
    format!(
        "{i}. <font color='{}'>**[{}]**</font> {}{}",
        severity_color(f.severity),
        f.severity.label(),
        status_note(f, incremental),
        one_line(&finding_summary(f), FINDING_MAX)
    )
}

/// 次要发现的提示（卡片只提数量，详情在 PR 评论）。
fn minor_note(r: &ReviewResult) -> Option<String> {
    (!r.minor.is_empty()).then(|| format!("另有 {} 项次要建议，见 PR 评论", r.minor.len()))
}

/// 灰色概要行：`jev-rpa #34 · 作者 张三 · +2247 / -173 · 50 个文件`。
fn summary_line(r: &ReviewResult) -> String {
    let mut parts = vec![format!("{} #{}", r.repo, r.pr)];
    if !r.author.trim().is_empty() {
        parts.push(format!("作者 {}", one_line(&r.author, 40)));
    }
    parts.push(format!("+{} / -{}", r.additions, r.deletions));
    parts.push(format!("{} 个文件", r.files));
    parts.join(" · ")
}

/// PR 评论的结果说明（卡片底部、纯文本最后一行）；没评论（没有 PR）时为 None。
fn comment_note(c: &CommentOutcome) -> Option<String> {
    match c {
        CommentOutcome::Posted(_) => Some("已同步到 PR 评论".into()),
        CommentOutcome::Failed(e) => Some(format!("PR 评论未同步：{}", one_line(e, 80))),
        CommentOutcome::Skipped => None,
    }
}

fn md(content: String) -> Value {
    json!({ "tag": "markdown", "content": content })
}

/// 渲染成飞书消息卡片（`msg_type: interactive` 的 content）。传进来之前应已 `redacted()`。
///
/// 布局：标题头 → PR 标题 + 灰色概要（仓库、作者、规模）→ 分隔线 → 结论 → 分隔线 → 发现（编号、严重度带颜色）
/// → 上一轮已处理 → 分隔线 → 底注（审查覆盖、PR 评论是否同步）→「查看 PR」按钮。
pub fn render(r: &ReviewResult, comment: &CommentOutcome) -> Value {
    let hr = json!({ "tag": "hr" });
    let mut els = Vec::new();
    let mut head = Vec::new();
    if !r.title.trim().is_empty() {
        head.push(format!("**{}**", one_line(&r.title, 120)));
    }
    head.push(format!("<font color='grey'>{}</font>", summary_line(r)));
    els.push(md(head.join("\n")));
    if !r.conclusion.trim().is_empty() {
        els.push(hr.clone());
        els.push(md(format!("**结论**\n{}", one_line(&r.conclusion, CONCLUSION_MAX))));
    }
    els.push(hr.clone());
    let open = r.open_findings();
    let incremental = is_incremental(r);
    if open.is_empty() {
        els.push(md("**未发现问题**".into()));
    } else {
        let mut lines = vec![format!("**发现 {} 项**", open.len())];
        lines.extend(open.iter().take(FINDINGS_SHOWN).enumerate().map(|(i, f)| card_finding(i + 1, f, incremental)));
        if open.len() > FINDINGS_SHOWN {
            lines.push(format!("…另有 {} 项，见 PR 评论或客户端「运行日志」", open.len() - FINDINGS_SHOWN));
        }
        els.push(md(lines.join("\n")));
    }
    let resolved = r.resolved_findings();
    if !resolved.is_empty() {
        let mut lines = vec![format!("**上一轮已处理 {} 项**", resolved.len())];
        lines.extend(
            resolved
                .iter()
                .take(FINDINGS_SHOWN)
                .map(|f| format!("<font color='grey'>[{}] {}</font>", f.severity.label(), one_line(&f.text, FINDING_MAX))),
        );
        els.push(md(lines.join("\n")));
    }
    let notes: Vec<String> =
        minor_note(r).into_iter().chain(r.coverage.as_ref().map(coverage_line)).chain(comment_note(comment)).collect();
    if !notes.is_empty() {
        els.push(hr);
        els.push(json!({ "tag": "note", "elements": [{ "tag": "plain_text", "content": notes.join(" · ") }] }));
    }
    let url = r.url.trim();
    if url.starts_with("https://") {
        let site = if url.contains("github.com") { "GitHub" } else { "Gitee" };
        let mut actions = vec![json!({
            "tag": "button", "type": "primary",
            "text": { "tag": "plain_text", "content": format!("在 {site} 查看 PR") },
            "url": url,
        })];
        if let CommentOutcome::Posted(c) = comment
            && c.starts_with("https://")
            && c != url
        {
            actions.push(json!({ "tag": "button", "type": "default", "text": { "tag": "plain_text", "content": "查看 PR 评论" }, "url": c }));
        }
        els.push(json!({ "tag": "action", "actions": actions }));
    }
    json!({
        "config": { "wide_screen_mode": true },
        "header": {
            "template": "blue",
            "title": { "tag": "plain_text", "content": card_title(r) },
        },
        "elements": els,
    })
}

/// 卡片发不出去时退回的纯文本（同样的内容，去掉加粗）。
pub fn render_text(r: &ReviewResult, comment: &CommentOutcome) -> String {
    let mut lines = vec![card_title(r)];
    lines.extend(body_lines(r, false).into_iter().map(|l| l.replace("**", "")));
    lines.extend(comment_note(comment));
    lines.join("\n")
}

/// 这个 PR 的审查结果存放位置。
pub fn state_path(pr: &PrRef) -> PathBuf {
    paths::data_dir()
        .join("pr-reviews")
        .join(pr.platform.as_str())
        .join(pr.owner.to_ascii_lowercase())
        .join(pr.repo.to_ascii_lowercase())
        .join(format!("{}.json", pr.number))
}

/// 存审查结果的根目录（写进运行时配置给 `pr_review_state.py` 读）。
pub fn state_root() -> PathBuf {
    paths::data_dir().join("pr-reviews")
}

/// 保存本轮结果（先写临时文件再改名）。同步函数，异步里放进 `spawn_blocking`。
pub fn save_state(pr: &PrRef, r: &ReviewResult) -> Result<PathBuf, String> {
    let path = state_path(pr);
    let dir = path.parent().expect("state path has parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    let mut v = serde_json::to_value(r).map_err(|e| format!("序列化审查结果失败：{e}"))?;
    v["saved_at"] = json!(chrono::Local::now().to_rfc3339());
    v["pr_url"] = json!(pr.url());
    let text = serde_json::to_string_pretty(&v).map_err(|e| format!("序列化审查结果失败：{e}"))?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存 {} 失败：{e}", path.display())
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::pr_link::find_pr_links;

    fn sample() -> ReviewResult {
        parse(
            r#"{"repo":"demo-service","pr":29,"title":"feat: 售后工单自动领取","conclusion":"整体可合并，但有两处并发问题需要先修。",
            "findings":[
              {"severity":"low","status":"new","text":"日志里打印了完整请求体 a.go:12"},
              {"severity":"medium","status":"carried","text":"判重查询走了从库，写后立读可能读不到 b.go:40"},
              {"severity":"high","status":"new","text":"领取接口没有加锁，两台机器会重复领取\nc.go:88"},
              {"severity":"medium","status":"resolved","text":"超时没有重试 d.go:7"}
            ],
            "additions":11822,"deletions":109,"files":69,"author":"张三","url":"https://gitee.com/example/demo-service/pulls/29"}"#,
        )
        .unwrap()
    }

    #[test]
    fn parse_accepts_fenced_and_surrounded_json() {
        let raw = r#"{"repo":"demo-service","pr":"29","findings":[],"additions":"+3","deletions":1,"files":"2"}"#;
        for text in [
            raw.to_string(),
            format!("```json\n{raw}\n```"),
            format!("审查完成：\n```\n{raw}\n```\n以上。"),
            format!("结果如下 {raw} 完"),
        ] {
            let r = parse(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!((r.repo.as_str(), r.pr, r.additions, r.files), ("demo-service", 29, 3, 2), "{text}");
        }
        // 中文严重度 / 状态、缺省状态
        let r = parse(r#"{"repo":"a","pr":1,"findings":[{"severity":"高","status":"未处理","text":"x"},{"severity":"low","text":"y"}]}"#).unwrap();
        assert_eq!(r.findings[0].severity, Severity::High);
        assert_eq!(r.findings[0].status, FindingStatus::Carried);
        assert_eq!(r.findings[1].status, FindingStatus::New);
    }

    #[test]
    fn parse_detailed_fields_lenient() {
        let r = parse(
            r#"{"repo":"a","pr":1,"findings":[
              {"severity":"high","text":"概括","title":"已退款仍发通知","locations":"a.py:3","snippet":["l1","l2"],"details":["改动前：x",3,"建议：y"]},
              {"severity":"medium","text":"z","locations":{"bad":1},"details":null}],
            "minor":[{"severity":"low","text":"m"},{"severity":"致命","text":"写错的跳过"}],
            "checks":{"risks":["幂等 → 没问题"],"executed":"跑了 30 条样例"}}"#,
        )
        .unwrap();
        let f = &r.findings[0];
        assert_eq!(f.title, "已退款仍发通知");
        assert_eq!(f.locations, vec!["a.py:3"]);
        assert_eq!(f.snippet, "l1\nl2");
        assert_eq!(f.details, vec!["改动前：x", "建议：y"]);
        assert!(r.findings[1].locations.is_empty() && r.findings[1].details.is_empty());
        assert_eq!(r.minor.len(), 1, "写错的次要项单独跳过，不影响整份结果");
        let c = r.checks.as_ref().unwrap();
        assert_eq!((c.risks.len(), c.executed.clone()), (1, vec!["跑了 30 条样例".to_string()]));
        // checks 写坏 / 全空：当没有
        assert!(parse(r#"{"repo":"a","pr":1,"checks":"x"}"#).unwrap().checks.is_none());
        assert!(parse(r#"{"repo":"a","pr":1,"checks":{}}"#).unwrap().checks.is_none());
        // 旧格式序列化后不多出新字段（存的上一轮结果保持原样）
        let old = parse(r#"{"repo":"a","pr":1,"findings":[{"severity":"low","text":"x"}]}"#).unwrap();
        let s = serde_json::to_string(&old).unwrap();
        assert!(s.contains(r#""findings":[{"severity":"low","status":"new","text":"x"}]"#), "{s}");
        assert!(!s.contains("minor") && !s.contains("checks"), "{s}");
    }

    #[test]
    fn card_uses_title_with_summary_and_notes_minor_count() {
        let r = parse(
            r#"{"repo":"a","pr":1,"findings":[
              {"severity":"high","title":"已退款仍发通知。","text":"状态没回写，会重复通知"},
              {"severity":"medium","title":"慢回复","text":"慢回复重新起算太早"}],
            "minor":[{"severity":"low","text":"m"}],"url":"https://gitee.com/a/a/pulls/1"}"#,
        )
        .unwrap();
        let text = blocks(&render(&r, &CommentOutcome::Skipped)).join("\n");
        assert!(text.contains("**[高]**</font> 已退款仍发通知：状态没回写，会重复通知"), "{text}");
        assert!(text.contains("**[中]**</font> 慢回复重新起算太早"), "text 以标题开头时不重复：{text}");
        assert!(text.contains("[注] 另有 1 项次要建议，见 PR 评论"), "{text}");
        assert!(render_text(&r, &CommentOutcome::Skipped).contains("另有 1 项次要建议，见 PR 评论"));
    }

    #[test]
    fn redacted_covers_detail_fields() {
        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let r = parse(&format!(
            r#"{{"repo":"a","pr":1,"findings":[{{"severity":"high","text":"t","title":"{secret}","snippet":"token = \"{secret}\"","locations":["{secret}"],"details":["{secret}"]}}],
            "minor":[{{"severity":"low","text":"{secret}"}}],"checks":{{"risks":["{secret}"],"scope":["{secret}"],"executed":["{secret}"]}}}}"#
        ))
        .unwrap();
        let s = serde_json::to_string(&r.redacted()).unwrap();
        assert!(!s.contains(secret), "{s}");
    }

    #[test]
    fn parse_rejects_invalid_output() {
        for text in [
            "【结论】PR 没问题",
            "",
            r#"{"pr":29}"#,
            r#"{"repo":"a","pr":0}"#,
            r#"{"repo":"a","pr":"abc"}"#,
            r#"{"repo":"a","pr":1,"findings":[{"severity":"致命","text":"x"}]}"#,
            "```json\n{坏掉的 json\n```",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    /// 卡片里各块的文字（markdown 和底注），按顺序；分隔线记成 "---"，按钮记成 "[按钮] 文字 链接"。
    fn blocks(card: &Value) -> Vec<String> {
        card["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| match e["tag"].as_str().unwrap() {
                "markdown" => e["content"].as_str().unwrap().to_string(),
                "hr" => "---".to_string(),
                "note" => format!("[注] {}", e["elements"][0]["content"].as_str().unwrap()),
                "action" => e["actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| format!("[按钮] {} {}", b["text"]["content"].as_str().unwrap(), b["url"].as_str().unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                t => panic!("未知元素 {t}"),
            })
            .collect()
    }

    #[test]
    fn card_layout_sections_colors_and_button() {
        let posted = CommentOutcome::Posted("https://gitee.com/example/demo-service/pulls/29#note_1".into());
        let card = render(&sample(), &posted);
        assert_eq!(card["header"]["template"], "blue");
        assert_eq!(card["header"]["title"]["content"], "代码审查 demo-service #29，3 项发现");
        assert_eq!(
            blocks(&card),
            vec![
                "**feat: 售后工单自动领取**\n<font color='grey'>demo-service #29 · 作者 张三 · +11822 / -109 · 69 个文件</font>".to_string(),
                "---".into(),
                "**结论**\n整体可合并，但有两处并发问题需要先修。".into(),
                "---".into(),
                // 按严重度排序、编号、颜色；增量复审时新发现也标注；换行压成一行
                [
                    "**发现 3 项**",
                    "1. <font color='red'>**[高]**</font> （新发现）领取接口没有加锁，两台机器会重复领取 c.go:88",
                    "2. <font color='orange'>**[中]**</font> （上一轮遗留，未处理）判重查询走了从库，写后立读可能读不到 b.go:40",
                    "3. <font color='grey'>**[低]**</font> （新发现）日志里打印了完整请求体 a.go:12",
                ]
                .join("\n"),
                "**上一轮已处理 1 项**\n<font color='grey'>[中] 超时没有重试 d.go:7</font>".into(),
                "---".into(),
                "[注] 已同步到 PR 评论".into(),
                "[按钮] 在 Gitee 查看 PR https://gitee.com/example/demo-service/pulls/29\n[按钮] 查看 PR 评论 https://gitee.com/example/demo-service/pulls/29#note_1".into(),
            ]
        );
    }

    #[test]
    fn first_round_findings_have_no_status_note_and_long_conclusion_is_truncated() {
        let mut r = sample();
        r.findings.retain(|f| f.status == FindingStatus::New);
        r.conclusion = "很长".repeat(300);
        let b = blocks(&render(&r, &CommentOutcome::Skipped));
        let all = b.join("\n");
        assert!(all.contains("1. <font color='red'>**[高]**</font> 领取接口没有加锁"), "{all}");
        assert!(!all.contains("（新发现）"));
        let conclusion = b.iter().find(|l| l.starts_with("**结论**")).unwrap();
        assert_eq!(conclusion.chars().count(), "**结论**\n".chars().count() + CONCLUSION_MAX + 1);
        assert!(conclusion.ends_with('…'));
        // 没有覆盖率、没评论：不出底注
        assert!(!all.contains("[注]"));
    }

    #[test]
    fn no_open_findings_title_and_text_fallback() {
        let mut r = sample();
        r.findings.retain(|f| f.status == FindingStatus::Resolved);
        r.author.clear();
        let failed = CommentOutcome::Failed("未配置 GITEE_TOKEN（建 issue 用的同一个 token）".into());
        let card = render(&r, &failed);
        assert_eq!(card["header"]["title"]["content"], "代码审查 demo-service #29，未发现问题");
        let all = blocks(&card).join("\n");
        assert!(all.contains("**未发现问题**") && all.contains("**上一轮已处理 1 项**"));
        assert!(all.contains("demo-service #29 · +11822 / -109 · 69 个文件"), "没有作者时不写「作者」：{all}");
        assert!(all.contains("[注] PR 评论未同步：未配置 GITEE_TOKEN"), "{all}");
        assert!(!all.contains("查看 PR 评论"));
        let text = render_text(&r, &failed);
        assert!(text.starts_with("代码审查 demo-service #29，未发现问题\n【代码审查】demo-service #29"));
        assert!(!text.contains("**"));
        assert!(text.contains("\nhttps://gitee.com/example/demo-service/pulls/29\n"));
        assert!(text.ends_with("PR 评论未同步：未配置 GITEE_TOKEN（建 issue 用的同一个 token）"));
        assert!(render_text(&r, &CommentOutcome::Skipped).ends_with("https://gitee.com/example/demo-service/pulls/29"));
    }

    #[test]
    fn redacted_masks_secrets_in_card_text() {
        let mut r = sample();
        r.findings[0].text = "配置里写死了 token=ghp_abcdefghijklmnopqrstuvwxyz0123".into();
        r.conclusion = "password: hunter2hunter2".into();
        let card = render(&r.redacted(), &CommentOutcome::Skipped).to_string();
        assert!(!card.contains("ghp_abcdefghijklmnopqrstuvwxyz0123"));
        assert!(!card.contains("hunter2hunter2"));
    }

    #[test]
    fn save_state_writes_lowercase_path_and_roundtrips() {
        let _home = crate::test_support::test_home();
        let pr = find_pr_links("https://gitee.com/Example/Demo-Service/pulls/29").remove(0);
        let path = save_state(&pr, &sample()).unwrap();
        assert_eq!(path, state_root().join("gitee").join("example").join("demo-service").join("29.json"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["pr_url"], "https://gitee.com/Example/Demo-Service/pulls/29");
        assert!(v["saved_at"].is_string());
        let back: ReviewResult = serde_json::from_value(v).unwrap();
        assert_eq!(back, sample());
    }

    #[test]
    fn card_shows_coverage_line() {
        let r = parse(
            r#"{"repo":"demo-service","pr":29,"findings":[],"additions":5,"deletions":1,"files":6,"author":"张三",
            "url":"https://gitee.com/example/demo-service/pulls/29",
            "coverage":{"total":"6","reviewed":2,"skipped":[
              {"path":"a.sql","reason":"无法取 diff"},{"path":"b.go","reason":"文件过大"},{"path":"c.ts"},{"path":"d.rs","reason":"x"}]}}"#,
        )
        .unwrap();
        let c = r.coverage.as_ref().expect("coverage 要解析出来");
        assert_eq!((c.total, c.reviewed, c.skipped.len()), (6, 2, 4));
        let all = blocks(&render(&r, &CommentOutcome::Posted("https://x".into()))).join("\n");
        assert!(all.contains("[注] 审查覆盖：2/6 个文件，跳过 4 个（a.sql:无法取 diff；b.go:文件过大；c.ts 等） · 已同步到 PR 评论"), "{all}");
        let text = render_text(&r, &CommentOutcome::Skipped);
        let lines: Vec<&str> = text.lines().collect();
        let i = lines.iter().position(|l| l.starts_with("规模：")).unwrap();
        assert!(lines[i + 1].starts_with("审查覆盖：2/6"), "纯文本里覆盖行在规模行之后：{text}");
        // 没有跳过的只写比例
        let mut r2 = r.clone();
        r2.coverage.as_mut().unwrap().skipped.clear();
        r2.coverage.as_mut().unwrap().reviewed = 6;
        assert!(render_text(&r2, &CommentOutcome::Skipped).contains("\n审查覆盖：6/6 个文件\n"));
        // 保存再读回不丢 coverage
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["coverage"]["skipped"][0]["path"], "a.sql");
        assert_eq!(serde_json::from_value::<ReviewResult>(v).unwrap(), r);
    }

    #[test]
    fn card_without_coverage_unchanged() {
        let r = sample();
        assert!(r.coverage.is_none());
        assert!(serde_json::to_value(&r).unwrap().get("coverage").is_none(), "没有覆盖率时不写这个字段");
        let md = blocks(&render(&r, &CommentOutcome::Skipped)).join("\n");
        assert!(!md.contains("审查覆盖"));
        // 覆盖率写坏了不影响整份结果
        let bad = parse(r#"{"repo":"a","pr":1,"findings":[],"coverage":"全部"}"#).unwrap();
        assert!(bad.coverage.is_none());
    }
}
