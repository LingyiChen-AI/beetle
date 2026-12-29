//! 群内固定文案。群里只发最终结果或下面这几条之一。

use crate::runner::Outcome;
use crate::store::config::Engine;

pub const AGENT_UNAVAILABLE: &str = "本机 {engine} 不可用，请机器人主人在客户端里检查环境。";
pub const TIMEOUT: &str = "这次排查超过 {minutes} 分钟还没完成，已停止。可以稍后再 @ 我重试。";
pub const FAILED: &str = "这次排查没有完成，机器人主人可以在客户端「运行日志」里查看原因。";
/// 审 PR 没拿到约定格式的审查结果（中途结束、只给了中间状态等）。
pub const REVIEW_FAILED: &str = "这次审查没有完成，机器人主人可以在客户端「运行日志」里查看原因，或者稍后重新发一次 PR 链接。";
pub const QUEUED: &str = "前面还有 {n} 个任务，排队中，轮到时会告诉你。";
pub const STARTED: &str = "开始制作，最长 {minutes} 分钟，做完会把结果发在这里。";
pub const CANCELLED: &str = "这次排查已被机器人主人取消。";
pub const GROUP_NOT_ENABLED: &str = "本群还没有接入，请联系机器人主人。";
/// 不在私聊白名单里的人私聊机器人时的回复（同一个人 10 分钟内只回一次）。
pub const P2P_NOT_ALLOWED: &str = "这个机器人只接受主人和白名单里的人私聊，可以到已接入的群里 @ 我；需要私聊请联系机器人主人把你加进白名单。";
/// 只认 PR 链接的机器人被主人 @ 接入新群时，接在用法提示前面。
pub const ONBOARDED: &str = "已接入本群。";
/// 只认 PR 链接的机器人被 @ 了但消息里没有 PR 链接。
pub const PR_LINK_HINT: &str = "把 Gitee / GitHub 的 PR 链接发到群里，我会自动审查，不用 @ 我。";
/// 其他机器人发的消息触发时，prompt 里的发送人名字。
pub const BOT_SENDER: &str = "群里的其他机器人";
/// 其他机器人发的消息触发时，客户端追加给 Agent 的说明（可信文本）。
pub const BOT_TRIGGER_NOTE: &str = "这次是群里其他机器人发的消息（如告警卡片）命中本群的触发关键词后自动触发的，没有人 @ 你。\
运行时配置里 trigger_from_bot 为 true。消息里的「文字（链接）」是卡片里的链接。机器人配了处理这类消息的技能时按那个技能的流程处理；\
没有就按查 bug 的流程排查，结论照常回复在这条消息下。";
/// 点选择卡片后的提示。
pub const CHOICE_PICKED: &str = "收到，按这个做";
pub const CHOICE_ALREADY: &str = "已经选过了";
pub const CHOICE_NOT_OWNER: &str = "请让发起人选择";
pub const CHOICE_EXPIRED: &str = "这张卡片已失效，请重新 @ 我";
pub const CHOICE_NOT_ENABLED: &str = "机器人已经不在这里使用了";
pub const CHOICE_ERROR: &str = "没有记下来，请再点一次";
pub const PR_REVIEWING: &str = "这个 PR 正在审查，结果会回复在之前那条消息下：{url}";
pub const PR_RECENTLY_REVIEWED: &str = "这个 PR 刚审完，结果见之前的回复：{url}，要复审再发一次链接。";

/// 同一 PR 审查进行中再贴时的回复：还在跑说「正在审」；刚结束、还没来得及放开（极短的间隙）说「刚审完」。
pub fn pr_recent_reply(url: &str, running: bool) -> String {
    let t = if running { PR_REVIEWING } else { PR_RECENTLY_REVIEWED };
    t.replace("{url}", url)
}

pub fn engine_display(engine: Engine) -> &'static str {
    match engine {
        Engine::Claude => "Claude Code",
        Engine::Codex => "Codex",
        Engine::Agy => "Antigravity CLI（agy）",
        Engine::Dsh => "DeepSeek Harness（dsh）",
    }
}

/// 把运行结果换成群里要发的文本；`Replied` 原样返回，失败原因不进群。
pub fn outcome_reply(outcome: &Outcome, engine: Engine, timeout_minutes: u32) -> String {
    match outcome {
        Outcome::Replied(text) => text.clone(),
        Outcome::Failed(_) => FAILED.to_string(),
        Outcome::Timeout => TIMEOUT.replace("{minutes}", &timeout_minutes.to_string()),
        Outcome::Cancelled => CANCELLED.to_string(),
        Outcome::AgentUnavailable => {
            AGENT_UNAVAILABLE.replace("{engine}", engine_display(engine))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_reply_copy_is_exact() {
        assert_eq!(
            outcome_reply(&Outcome::Timeout, Engine::Claude, 30),
            "这次排查超过 30 分钟还没完成，已停止。可以稍后再 @ 我重试。"
        );
        assert_eq!(
            outcome_reply(&Outcome::AgentUnavailable, Engine::Codex, 30),
            "本机 Codex 不可用，请机器人主人在客户端里检查环境。"
        );
        assert_eq!(
            outcome_reply(&Outcome::AgentUnavailable, Engine::Claude, 30),
            "本机 Claude Code 不可用，请机器人主人在客户端里检查环境。"
        );
        assert_eq!(
            outcome_reply(&Outcome::Failed("堆栈 xxx".into()), Engine::Claude, 30),
            "这次排查没有完成，机器人主人可以在客户端「运行日志」里查看原因。"
        );
        assert_eq!(
            outcome_reply(&Outcome::Cancelled, Engine::Claude, 30),
            "这次排查已被机器人主人取消。"
        );
        assert_eq!(GROUP_NOT_ENABLED, "本群还没有接入，请联系机器人主人。");
    }

    #[test]
    fn pr_recent_reply_distinguishes_running_and_done() {
        let u = "https://gitee.com/example/demo-service/pulls/29";
        assert_eq!(pr_recent_reply(u, true), format!("这个 PR 正在审查，结果会回复在之前那条消息下：{u}"));
        assert_eq!(pr_recent_reply(u, false), format!("这个 PR 刚审完，结果见之前的回复：{u}，要复审再发一次链接。"));
    }

    #[test]
    fn replied_text_is_returned_verbatim() {
        assert_eq!(
            outcome_reply(&Outcome::Replied("结论：A".into()), Engine::Codex, 30),
            "结论：A"
        );
    }
}
