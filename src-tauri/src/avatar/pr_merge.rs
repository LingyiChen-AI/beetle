//! 分身处理「请你审核 / 合并 PR」：按本地审查记录判断能不能合，能合就用主人的令牌调 Gitee 接口合并。
//!
//! - PR 链接由客户端从消息里识别（只认 Gitee）；对方是不是在请你合并由 AI 判断（结果 JSON 的 `pr_request`）。
//! - 准入：审查记录（`pr-reviews/gitee/<owner>/<repo>/<编号>.json`）的 `head_sha` 等于 PR 当前最新提交，
//!   且没有未解决（新发现 / 遗留）的高、中问题。由客户端判断，不交给 AI。
//! - 令牌：PR 所在仓库是已登记项目时用项目配置的令牌变量，否则 `GITEE_TOKEN`（和发 PR 评论一样）。

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::dispatcher::pr_link::{PrPlatform, PrRef, find_pr_links};
use crate::review_card::{FindingStatus, ReviewResult, Severity};

/// PR 当前状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    /// 还是打开状态（没合、没关）
    pub open: bool,
    pub head_sha: String,
}

/// 审查结果对这个 PR 的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// 没有审查记录
    NoReview,
    /// 审的不是最新提交
    Stale,
    /// 还有未解决的高 / 中问题
    Blocked { high: usize, medium: usize },
    /// 准入
    Pass,
}

/// 按审查记录和 PR 当前最新提交判断能不能合。
pub fn gate(review: Option<&ReviewResult>, head_sha: &str) -> Gate {
    let Some(r) = review else { return Gate::NoReview };
    let reviewed = r.head_sha.as_deref().map(str::trim).unwrap_or_default();
    if reviewed.is_empty() || head_sha.trim().is_empty() || !reviewed.eq_ignore_ascii_case(head_sha.trim()) {
        return Gate::Stale;
    }
    let open = |s: Severity| {
        r.findings
            .iter()
            .filter(|f| f.severity == s && matches!(f.status, FindingStatus::New | FindingStatus::Carried))
            .count()
    };
    let (high, medium) = (open(Severity::High), open(Severity::Medium));
    if high + medium > 0 { Gate::Blocked { high, medium } } else { Gate::Pass }
}

/// 界面上显示的 PR 名字：`demo-service !84`。
pub fn label(pr: &PrRef) -> String {
    format!("{} !{}", pr.repo, pr.number)
}

/// 一条消息里最多处理几个 PR（再多的不查，免得一次调太多接口）。
pub const MAX_PRS: usize = 5;

/// 消息里的第一个 Gitee PR 链接。
pub fn first_gitee_pr(text: &str) -> Option<PrRef> {
    gitee_prs(text).into_iter().next()
}

/// 消息里的 Gitee PR 链接（按出现顺序去重，最多 [`MAX_PRS`] 个）。
pub fn gitee_prs(text: &str) -> Vec<PrRef> {
    let mut out: Vec<PrRef> = Vec::new();
    for p in find_pr_links(text).into_iter().filter(|p| p.platform == PrPlatform::Gitee) {
        if out.len() < MAX_PRS && !out.iter().any(|q| q.url() == p.url()) {
            out.push(p);
        }
    }
    out
}

/// 读本地审查记录；没有或读坏了为 None。
pub fn load_review(pr: &PrRef) -> Option<ReviewResult> {
    let text = std::fs::read_to_string(crate::review_card::state_path(pr)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 一次 PR 查询的结果：拿到状态时带审查结论；拿不到时只有原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCheck {
    pub pr: PrRef,
    /// 用的令牌（只在内存里，不落库、不进日志）
    pub token: Option<String>,
    pub info: Result<PrInfo, String>,
    pub gate: Gate,
}

impl PrCheck {
    /// 给 AI 和主人看的一句审查情况。
    pub fn summary(&self) -> String {
        let name = label(&self.pr);
        match &self.info {
            Err(e) => format!("{name}：查不到 PR 状态（{e}），不能合并"),
            Ok(i) if !i.open => format!("{name}：PR 已经不是打开状态（已合并或已关闭）"),
            Ok(_) => match &self.gate {
                Gate::NoReview => format!("{name}：还没有代码审查结果"),
                Gate::Stale => format!("{name}：审查的不是最新提交，推过新代码后还没重新审查"),
                Gate::Blocked { high, medium } => format!("{name}：审查还有 {high} 个高问题、{medium} 个中问题没解决"),
                Gate::Pass => format!("{name}：最新提交已审查，没有高 / 中问题，可以合并"),
            },
        }
    }

    /// 是否可以合并（PR 打开、审查准入、有令牌）。
    pub fn mergeable(&self) -> bool {
        self.token.is_some() && matches!(&self.info, Ok(i) if i.open) && self.gate == Gate::Pass
    }

    /// 是否属于「没审查 / 审的不是最新提交」。
    pub fn needs_review(&self) -> bool {
        matches!(&self.info, Ok(i) if i.open) && matches!(self.gate, Gate::NoReview | Gate::Stale)
    }

    pub fn head_sha(&self) -> String {
        self.info.as_ref().map(|i| i.head_sha.clone()).unwrap_or_default()
    }
}

/// 一个 PR 被请求合并时 `reply` 该怎么写。
fn reply_rule(c: &PrCheck) -> &'static str {
    if c.mergeable() {
        "告诉对方已经合了（合并由客户端去做，你不要自己调接口合并）"
    } else if c.needs_review() {
        "让对方先走一下代码审查（到审查群贴 PR 链接），审完再找主人；你不要自己审查"
    } else if matches!(c.gate, Gate::Blocked { .. }) && matches!(&c.info, Ok(i) if i.open) {
        "告诉对方审查还有问题没解决，改完再合"
    } else {
        "现在不能由分身合并，不要说已经合了"
    }
}

/// 写给 AI 的 PR 情况和回复要求（追加在 prompt 末尾）。`checks` 为空时返回空串。
pub fn prompt_note(checks: &[PrCheck]) -> String {
    if checks.is_empty() {
        return String::new();
    }
    let list: String = checks
        .iter()
        .map(|c| format!("- {}\n  审查情况：{}\n  `reply` 里对它：{}。\n", c.pr.url(), c.summary(), reply_rule(c)))
        .collect();
    let many = if checks.len() > 1 {
        "消息里有多个 PR，`reply` 要逐个说到（用 `!编号` 指代），不要只回其中一个。\n"
    } else {
        ""
    };
    let token = if checks.iter().any(|c| c.token.is_none() && c.gate == Gate::Pass) {
        "（主人没有配置 Gitee 令牌，客户端合并不了，`conclusion` 里提醒主人配置 GITEE_TOKEN。）\n"
    } else {
        ""
    };
    format!(
        "## PR 合并请求（客户端查到的情况，以这里为准）\n\n\
         如果对方是在请主人审核通过 / 合并 PR，按下面每个 PR 的情况写 `reply`：\n{list}\n{many}{token}\
         对方是在请主人审核 / 合并 PR 时，结果 JSON 里加 `\"pr_request\": true`，否则为 false。\n",
    )
}

/// Gitee PR 接口（查状态、合并）。测试里换成假的。
pub trait PrApi: Send + Sync {
    fn info(&self, pr: PrRef, token: String) -> BoxFuture<'static, Result<PrInfo, String>>;
    fn merge(&self, pr: PrRef, token: String) -> BoxFuture<'static, Result<(), String>>;
    /// 读令牌环境变量。
    fn token(&self, env: &str) -> Option<String>;
}

pub struct GiteeApi;

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("beetle-avatar")
        .build()
        .map_err(|_| "无法初始化 HTTPS 客户端".to_string())
}

fn status_err(status: u16, text: &str) -> String {
    let msg = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(String::from))
        .unwrap_or_default();
    let base = match status {
        401 => "令牌无效或已过期（接口返回 401）".to_string(),
        403 => "令牌没有这个仓库的权限（接口返回 403）".to_string(),
        404 => "找不到这个 PR，或令牌看不到这个仓库（接口返回 404）".to_string(),
        405 => "PR 现在不能合并（接口返回 405，已用你的令牌补标审查通过、测试通过并重试了几次，可能有冲突或你不是审查人 / 测试人）".to_string(),
        _ => format!("接口返回 {status}"),
    };
    if msg.is_empty() { base } else { format!("{base}：{msg}") }
}

/// 合并返回 405 后，每轮补标之间等待的秒数（共 1 + 3 轮）。
const MERGE_RETRY_WAITS: [u64; 3] = [2, 4, 6];

/// 合并一个 PR。第一次合并返回 405，多半是仓库要求「审查通过 / 测试通过」才能合：主人点了合并就是同意，
/// 用他的令牌补标这两项再合。补标、重合最多重复 `waits.len() + 1` 轮，轮与轮之间按 `waits` 等待，
/// 已经标上的项不再重复标。
///
/// 为什么要等：同一条消息里有好几个 PR 合进同一个分支时，前一个刚合上，Gitee 要花几秒重新计算后一个能不能合，
/// 这期间标「审查通过」会被拒（2026-12-17 jev-rpa !96、!97：!97 的审查标记失败、合并 405，过 15 秒再点就成了）。
/// 最终还失败时，报错里带上补标失败的原因（令牌主人不是审查人 / 测试人时会看到）。
pub(crate) async fn merge_with_retry<M, MF, S, SF>(mut merge: M, mut mark: S, waits: &[Duration]) -> Result<(), String>
where
    M: FnMut() -> MF,
    MF: std::future::Future<Output = Result<(u16, String), String>>,
    S: FnMut(&'static str) -> SF,
    SF: std::future::Future<Output = Result<(), String>>,
{
    let (status, text) = merge().await?;
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status != 405 {
        return Err(status_err(status, &text));
    }
    let steps = [("review", "审查通过"), ("test", "测试通过")];
    let mut marked = [false; 2];
    let mut last = (status, text);
    let mut mark_errs: Vec<String> = Vec::new();
    for round in 0..=waits.len() {
        mark_errs.clear();
        for (i, (step, name)) in steps.iter().enumerate() {
            if marked[i] {
                continue;
            }
            match mark(step).await {
                Ok(()) => marked[i] = true,
                Err(e) => mark_errs.push(format!("标{name}失败（{e}）")),
            }
        }
        let (status, text) = merge().await?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        if status != 405 {
            return Err(status_err(status, &text));
        }
        last = (status, text);
        if let Some(w) = waits.get(round) {
            tokio::time::sleep(*w).await;
        }
    }
    let base = status_err(last.0, &last.1);
    if mark_errs.is_empty() { Err(base) } else { Err(format!("{base}；{}", mark_errs.join("，"))) }
}

/// 查询参数编码（令牌一般只有字母数字，保险起见其余字符都转义）。
fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn api_url(pr: &PrRef) -> String {
    format!("https://gitee.com/api/v5/repos/{}/{}/pulls/{}", pr.owner, pr.repo, pr.number)
}

impl PrApi for GiteeApi {
    fn info(&self, pr: PrRef, token: String) -> BoxFuture<'static, Result<PrInfo, String>> {
        Box::pin(async move {
            let resp = http()?
                .get(format!("{}?access_token={}", api_url(&pr), pct(&token)))
                .send()
                .await
                .map_err(|e| format!("网络错误：{e}").replace(&token, "***"))?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            if !(200..300).contains(&status) {
                return Err(status_err(status, &text));
            }
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| "接口返回的不是 JSON".to_string())?;
            Ok(PrInfo {
                open: v["state"].as_str() == Some("open"),
                head_sha: v.pointer("/head/sha").and_then(|s| s.as_str()).unwrap_or_default().to_string(),
            })
        })
    }

    fn merge(&self, pr: PrRef, token: String) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async move {
            let client = http()?;
            let put_merge = || async {
                let resp = client
                    .put(format!("{}/merge", api_url(&pr)))
                    .json(&serde_json::json!({ "access_token": token, "merge_method": "merge" }))
                    .send()
                    .await
                    .map_err(|e| format!("网络错误：{e}").replace(&token, "***"))?;
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                Ok::<_, String>((status, text))
            };
            let mark = |step: &'static str| {
                let url = format!("{}/{step}", api_url(&pr));
                let (client, token) = (&client, &token);
                async move {
                let resp = client
                    .post(url)
                    .json(&serde_json::json!({ "access_token": token, "force": false }))
                    .send()
                    .await
                    .map_err(|e| format!("网络错误：{e}").replace(token.as_str(), "***"))?;
                let status = resp.status().as_u16();
                if (200..300).contains(&status) {
                    Ok(())
                } else {
                    Err(status_err(status, &resp.text().await.unwrap_or_default()))
                }
                }
            };
            let waits = MERGE_RETRY_WAITS.map(Duration::from_secs);
            merge_with_retry(put_merge, mark, &waits).await
        })
    }

    fn token(&self, env: &str) -> Option<String> {
        crate::issue::read_token(env)
    }
}

pub fn production() -> Arc<dyn PrApi> {
    Arc::new(GiteeApi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_card::Finding;

    fn finding(severity: Severity, status: FindingStatus) -> Finding {
        Finding {
            severity,
            status,
            text: "x".into(),
            title: String::new(),
            locations: vec![],
            snippet: String::new(),
            details: vec![],
        }
    }

    fn review(sha: Option<&str>, findings: Vec<Finding>) -> ReviewResult {
        let mut r: ReviewResult = serde_json::from_value(serde_json::json!({"repo": "demo-service", "pr": 84})).unwrap();
        r.head_sha = sha.map(String::from);
        r.findings = findings;
        r
    }

    #[test]
    fn gate_needs_latest_commit_and_no_open_high_medium() {
        assert_eq!(gate(None, "abc"), Gate::NoReview);
        assert_eq!(gate(Some(&review(None, vec![])), "abc"), Gate::Stale);
        assert_eq!(gate(Some(&review(Some("old"), vec![])), "abc"), Gate::Stale);
        assert_eq!(gate(Some(&review(Some("ABC"), vec![])), "abc"), Gate::Pass);
        let r = review(
            Some("abc"),
            vec![
                finding(Severity::High, FindingStatus::Resolved),
                finding(Severity::Medium, FindingStatus::Resolved),
                finding(Severity::Low, FindingStatus::New),
            ],
        );
        assert_eq!(gate(Some(&r), "abc"), Gate::Pass, "已解决的和低问题不拦");
        let r = review(
            Some("abc"),
            vec![finding(Severity::High, FindingStatus::New), finding(Severity::Medium, FindingStatus::Carried)],
        );
        assert_eq!(gate(Some(&r), "abc"), Gate::Blocked { high: 1, medium: 1 });
    }

    #[test]
    fn first_gitee_pr_ignores_github() {
        let t = "看下 https://github.com/a/b/pull/1 和 [x](https://gitee.com/example/demo-service/pulls/84) 审核通过一下";
        let pr = first_gitee_pr(t).unwrap();
        assert_eq!((pr.repo.as_str(), pr.number), ("demo-service", 84));
        assert_eq!(label(&pr), "demo-service !84");
        assert!(first_gitee_pr("https://github.com/a/b/pull/1").is_none());
    }

    #[test]
    fn gitee_prs_keeps_order_dedups_and_caps() {
        let t = "[a](https://gitee.com/o/r/pulls/87)\n[b](https://gitee.com/o/r/pulls/88) 又贴一遍 https://gitee.com/o/r/pulls/87";
        let nums: Vec<u64> = gitee_prs(t).iter().map(|p| p.number).collect();
        assert_eq!(nums, vec![87, 88]);
        let many: String = (1..=8).map(|n| format!("https://gitee.com/o/r/pulls/{n} ")).collect();
        assert_eq!(gitee_prs(&many).len(), MAX_PRS);
    }

    #[test]
    fn prompt_note_matches_state() {
        let pr = first_gitee_pr("https://gitee.com/o/r/pulls/3").unwrap();
        let mk = |gate: Gate, open: bool, token: bool| PrCheck {
            pr: pr.clone(),
            token: token.then(|| "t".to_string()),
            info: Ok(PrInfo { open, head_sha: "abc".into() }),
            gate,
        };
        let pass = mk(Gate::Pass, true, true);
        assert!(pass.mergeable());
        let one = prompt_note(std::slice::from_ref(&pass));
        assert!(one.contains("已经合了") && one.contains("pr_request"));
        assert!(!one.contains("逐个说到"), "只有一个 PR 不提逐个");
        let nr = mk(Gate::NoReview, true, true);
        assert!(nr.needs_review() && !nr.mergeable());
        assert!(prompt_note(std::slice::from_ref(&nr)).contains("先走一下代码审查"));
        assert!(prompt_note(&[mk(Gate::Blocked { high: 1, medium: 0 }, true, true)]).contains("改完再合"));
        let closed = mk(Gate::Pass, false, true);
        assert!(!closed.mergeable());
        assert!(closed.summary().contains("不是打开状态"));
        let notoken = mk(Gate::Pass, true, false);
        assert!(!notoken.mergeable());
        assert!(prompt_note(&[notoken]).contains("GITEE_TOKEN"));
        assert_eq!(prompt_note(&[]), "");
        // 多个 PR：每个都列出各自的处理，并要求逐个回复
        let both = prompt_note(&[mk(Gate::Stale, true, true), pass]);
        assert!(both.contains("逐个说到"));
        assert!(both.contains("审查的不是最新提交") && both.contains("可以合并"));
    }

    /// 按脚本回放合并 / 补标的返回值，记下调用顺序。
    fn script(merges: Vec<u16>, marks: Vec<(&'static str, bool)>) -> (std::rc::Rc<std::cell::RefCell<Vec<String>>>, impl FnMut() -> std::future::Ready<Result<(u16, String), String>>, impl FnMut(&'static str) -> std::future::Ready<Result<(), String>>) {
        use std::cell::RefCell;
        use std::rc::Rc;
        let log = Rc::new(RefCell::new(Vec::new()));
        let merges = Rc::new(RefCell::new(std::collections::VecDeque::from(merges)));
        let marks = Rc::new(RefCell::new(std::collections::VecDeque::from(marks)));
        let (l1, l2) = (log.clone(), log.clone());
        let merge = move || {
            l1.borrow_mut().push("merge".to_string());
            let s = merges.borrow_mut().pop_front().unwrap_or(405);
            std::future::ready(Ok((s, r#"{"message":"不能合并"}"#.to_string())))
        };
        let mark = move |step: &'static str| {
            l2.borrow_mut().push(step.to_string());
            let ok = marks.borrow_mut().pop_front().map(|(s, ok)| { assert_eq!(s, step); ok }).unwrap_or(true);
            std::future::ready(if ok { Ok(()) } else { Err("接口返回 400：正在检查".to_string()) })
        };
        (log, merge, mark)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap()
    }

    #[test]
    fn merge_ok_first_time_marks_nothing() {
        let (log, merge, mark) = script(vec![200], vec![]);
        assert!(rt().block_on(merge_with_retry(merge, mark, &[Duration::ZERO; 3])).is_ok());
        assert_eq!(*log.borrow(), ["merge"]);
    }

    #[test]
    fn review_rejected_while_branch_recomputes_then_retries() {
        // 2026-12-17 !97：前一个 PR 刚合进同一分支，第一轮标审查被拒、合并 405；下一轮只补标审查就合上了
        let (log, merge, mark) = script(vec![405, 405, 200], vec![("review", false), ("test", true), ("review", true)]);
        assert!(rt().block_on(merge_with_retry(merge, mark, &[Duration::ZERO; 3])).is_ok());
        assert_eq!(*log.borrow(), ["merge", "review", "test", "merge", "review", "merge"]);
    }

    #[test]
    fn gives_up_after_all_rounds_with_mark_reason() {
        let (log, merge, mark) = script(vec![405; 10], vec![("review", false), ("test", true), ("review", false), ("review", false), ("review", false)]);
        let e = rt().block_on(merge_with_retry(merge, mark, &[Duration::ZERO; 3])).unwrap_err();
        assert!(e.contains("405") && e.contains("标审查通过失败（接口返回 400：正在检查）"), "{e}");
        assert_eq!(log.borrow().iter().filter(|s| *s == "merge").count(), 5, "首次 + 4 轮");
        assert_eq!(log.borrow().iter().filter(|s| *s == "test").count(), 1, "标上的不再重复标");
    }

    #[test]
    fn non_405_fails_immediately() {
        let (log, merge, mark) = script(vec![403], vec![]);
        let e = rt().block_on(merge_with_retry(merge, mark, &[Duration::ZERO; 3])).unwrap_err();
        assert!(e.contains("403"), "{e}");
        assert_eq!(*log.borrow(), ["merge"]);
    }
}
