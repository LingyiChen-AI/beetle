//! 分身服务的准备工作（纯函数）：运行用的机器人 / 工作区、消息转换、触发文本、分身输入文件。

use serde_json::{Value, json};

use super::abilities;
use super::intake::RawMsg;
use crate::feishu::transport::IncomingMessage;
use crate::platform::paths;
use crate::store::avatar_config::{AVATAR_BOT_ID, AvatarConfig};
use crate::store::config::{Bot, Group, Trigger};

/// 分身用的内部模板名。
const AVATAR_TEMPLATE: &str = "avatar";

/// 本地时间 HH:MM。
pub(crate) fn hhmm(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local.timestamp_millis_opt(ms).single().map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
}

pub(crate) fn full_time(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// 运行用的机器人：模板固定 avatar，技能 = 主技能 + 其它技能（去重），禁止 / 放开规则按能力开关。
pub(crate) fn avatar_bot(av: &AvatarConfig) -> Bot {
    let mut bot = av.bot.clone();
    bot.id = AVATAR_BOT_ID.to_string();
    bot.template = AVATAR_TEMPLATE.to_string();
    let mut skills: Vec<String> = Vec::new();
    for s in std::iter::once(&av.main_skill).chain(av.bot.skills.iter()) {
        let s = s.trim();
        if !s.is_empty() && !skills.iter().any(|x| x == s) {
            skills.push(s.to_string());
        }
    }
    bot.skills = skills;
    let mut deny = av.bot.extra_deny.clone();
    for r in abilities::deny_rules(&av.abilities) {
        if !deny.contains(&r) {
            deny.push(r);
        }
    }
    bot.extra_deny = deny;
    bot.allow_override = abilities::allow_override(&av.abilities);
    bot
}

/// 每个会话一个工作区：`workspaces/avatar/avatar-<chat_id 去掉 oc_>/`。
pub(crate) fn avatar_group(chat_id: &str, chat_name: &str) -> Group {
    let tail: String = chat_id
        .strip_prefix("oc_")
        .unwrap_or(chat_id)
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '.') { '_' } else { c })
        .collect();
    Group {
        chat_id: chat_id.to_string(),
        name: chat_name.to_string(),
        slug: format!("avatar-{tail}"),
        projects: Vec::new(),
        doc_url: None,
        trigger: Trigger::All,
        all_projects: true,
    }
}

/// 机器人长连接收到的消息 → RawMsg。只收群消息（私聊机器人不算找主人，私聊由轮询器负责）。
pub(crate) fn incoming_to_raw(m: IncomingMessage, av: &AvatarConfig, now_ms: i64) -> Option<RawMsg> {
    if !m.is_group {
        return None;
    }
    let chat_name = av.groups.iter().find(|g| g.chat_id == m.chat_id).map(|g| g.name.clone()).unwrap_or_default();
    let sender = m.sender_union_id.unwrap_or_default();
    Some(RawMsg {
        msg_id: m.message_id,
        chat_id: m.chat_id,
        chat_name,
        chat_type: "group".into(),
        // 没有 union_id 的发送人（应用 / 机器人）没法和名单比对，按机器人处理，不回复。
        sender_is_bot: sender.is_empty(),
        sender_union_id: sender,
        sender_name: String::new(),
        text: m.text,
        create_ms: if m.create_time_ms > 0 { m.create_time_ms } else { now_ms },
        parent_id: m.parent_id,
        // 长连接给的 @ 列表包含机器人自己；只和主人比，所以不影响判定。
        mention_union_ids: m.mention_union_ids,
        mentions_avatar_bot: m.mentions_bot,
    })
}

/// 合并后的触发文本：每条一行，前面带发送人和时间。
pub(crate) fn trigger_text(batch: &[RawMsg], sender_name: &str) -> String {
    batch
        .iter()
        .map(|m| format!("{} {}：{}", sender_name, hhmm(m.create_ms), m.text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn msg_json(m: &RawMsg, owner: &str) -> Value {
    json!({
        "msg_id": m.msg_id,
        "sender_name": m.sender_name,
        "is_owner": !owner.is_empty() && m.sender_union_id == owner,
        "time": full_time(m.create_ms),
        "text": m.text,
    })
}

/// 写 `<工作区>/.beetle/avatar-input.json`：分身配置 + 本批消息 + 最近上下文。
pub(crate) fn write_avatar_input(
    bot: &Bot,
    group: &Group,
    av: &AvatarConfig,
    chat_type: &str,
    batch: &[RawMsg],
    context: &[RawMsg],
    owner: &str,
) -> Result<(), String> {
    let dir = paths::workspaces_dir().join(&bot.id).join(&group.slug).join(".beetle");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建分身工作目录失败：{e}"))?;
    let mut v = abilities::avatar_input_json(av);
    v["chat_type"] = json!(chat_type);
    v["chat_name"] = json!(group.name);
    v["messages"] = Value::Array(batch.iter().map(|m| msg_json(m, owner)).collect());
    v["context"] = Value::Array(context.iter().map(|m| msg_json(m, owner)).collect());
    let text = serde_json::to_string_pretty(&v).map_err(|e| format!("生成分身输入失败：{e}"))?;
    std::fs::write(dir.join("avatar-input.json"), text).map_err(|e| format!("写分身输入失败：{e}"))
}
