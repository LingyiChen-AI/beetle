//! `beetle --bot-send`：Agent 让**当前运行的机器人**往它登记过的另一个群发一条消息，可 @ 群里的人。
//!
//! 参数 JSON 从标准输入读（和 `--db-query` 一样，避免命令行转义）：
//! `{"chat": "<群名或 chat_id>", "text": "<正文，支持飞书 Markdown>", "at": ["姓名", …]}`
//!
//! - 机器人取运行时配置（环境变量 `BEETLE_RUNTIME`）里的 `bot_id`，凭据由客户端自己从系统凭据库读，不经过 Agent。
//! - **只能发到这个机器人登记过的群**（客户端配置为准，不信运行时配置里的群列表），不是就拒绝，防止乱发。
//! - @ 人按姓名在目标群成员里找 open_id（应用要开 `im:chat.members:read` 或 `im:chat:readonly`，否则飞书报 99991672）；
//!   找不到或读不了成员时正文前写「@姓名」，不中断，并在输出的「[注意]」里分清是「读不了群成员」还是「群成员里没有」。
//! - 成功打印「已发送到群「…」：<message_id>」；失败退出码非 0，标准错误是中文原因。

use crate::feishu::transport::{Client, Config};
use crate::store::config::{AppConfig, Bot, Group};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;

const USAGE: &str = "用法：beetle --bot-send，标准输入是 JSON：{\"chat\": \"群名或 chat_id\", \"text\": \"正文\", \"at\": [\"姓名\"]}";
const MAX_TEXT: usize = 8000;
const MAX_AT: usize = 10;

#[derive(Debug, Deserialize)]
pub struct SendInput {
    pub chat: String,
    pub text: String,
    #[serde(default)]
    pub at: Vec<String>,
}

/// 校验输入：群、正文不能为空，正文和 @ 人数有上限。
pub fn parse_input(raw: &str) -> Result<SendInput, String> {
    let raw = raw.trim_start_matches('\u{feff}');
    let input: SendInput = serde_json::from_str(raw).map_err(|e| format!("标准输入不是合法 JSON：{e}。{USAGE}"))?;
    if input.chat.trim().is_empty() {
        return Err("chat 不能为空（群名或 chat_id）".into());
    }
    if input.text.trim().is_empty() {
        return Err("text 不能为空".into());
    }
    if input.text.chars().count() > MAX_TEXT {
        return Err(format!("text 太长（超过 {MAX_TEXT} 字）"));
    }
    if input.at.len() > MAX_AT {
        return Err(format!("一次最多 @ {MAX_AT} 个人"));
    }
    Ok(input)
}

/// 在机器人登记的群里按 chat_id 或群名（完全一致）找目标群；找不到就报错并列出能发的群。
pub fn resolve_chat<'a>(bot: &'a Bot, chat: &str) -> Result<&'a Group, String> {
    let chat = chat.trim();
    bot.groups.iter().find(|g| g.chat_id == chat || g.name == chat).ok_or_else(|| {
        let names: Vec<&str> = bot.groups.iter().map(|g| g.name.as_str()).collect();
        format!("机器人「{}」没有登记群「{chat}」，只能发到它登记过的群：{}", bot.name, if names.is_empty() { "（无）".to_string() } else { names.join("、") })
    })
}

/// 姓名 → open_id：先完全一致，再去掉空白后一致；同名多人取第一个。返回 (找到的 open_id, 没找到的姓名)。
pub fn match_members(names: &[String], members: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
    let norm = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for name in names.iter().map(|n| n.trim().trim_start_matches('@').trim()).filter(|n| !n.is_empty()) {
        let hit = members
            .iter()
            .find(|(_, m)| m == name)
            .or_else(|| members.iter().find(|(_, m)| norm(m) == norm(name)));
        match hit {
            Some((id, m)) if !found.iter().any(|(fid, _): &(String, String)| fid == id) => found.push((id.clone(), m.clone())),
            Some(_) => {}
            None => missing.push(name.to_string()),
        }
    }
    (found, missing)
}

/// 富文本消息：第一段 @ 人（找到的用 at，没找到的写文字），第二段正文（md，支持链接、加粗）。
pub fn build_post(text: &str, found: &[(String, String)], missing: &[String]) -> Value {
    let mut content: Vec<Value> = Vec::new();
    if !found.is_empty() || !missing.is_empty() {
        let mut line: Vec<Value> = found.iter().map(|(id, _)| json!({"tag": "at", "user_id": id})).collect();
        for m in missing {
            line.push(json!({"tag": "text", "text": format!(" @{m}")}));
        }
        content.push(Value::Array(line));
    }
    content.push(json!([{"tag": "md", "text": text}]));
    json!({"zh_cn": {"title": "", "content": content}})
}

fn runtime_bot_id() -> Result<String, String> {
    let path = ["BEETLE_RUNTIME", "BUG_PATROL_RUNTIME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .ok_or("缺少环境变量 BEETLE_RUNTIME：只能在 Beetle 拉起的机器人运行里调用")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("读不了运行时配置 {path}：{e}"))?;
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("运行时配置不是合法 JSON：{e}"))?;
    v.get("bot_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| "运行时配置里没有 bot_id（客户端版本太旧？）".into())
}

fn find_bot<'a>(cfg: &'a AppConfig, id: &str) -> Result<&'a Bot, String> {
    cfg.bots.iter().find(|b| b.id == id).ok_or_else(|| format!("配置里找不到机器人 {id}"))
}

/// `beetle --bot-send`（参数从标准输入读）。返回进程退出码。
pub fn cli_main(_args: &[String]) -> i32 {
    match run() {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn run() -> Result<String, String> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).map_err(|e| format!("读取标准输入失败：{e}"))?;
    let input = parse_input(&String::from_utf8(raw).map_err(|_| "标准输入不是 UTF-8".to_string())?)?;
    let cfg = crate::store::config::load()?;
    let bot = find_bot(&cfg, &runtime_bot_id()?)?;
    let group = resolve_chat(bot, &input.chat)?;
    let secret = crate::store::secrets::app_secret(&bot.app_id)?;
    let client = Client::new(Config { app_id: bot.app_id.clone(), app_secret: secret });
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("初始化失败：{e}"))?;
    rt.block_on(async {
        let mut notes = Vec::new();
        let mut members_failed = false;
        let (found, missing) = if input.at.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            match client.chat_members(&group.chat_id).await {
                Ok(members) => match_members(&input.at, &members),
                Err(e) => {
                    members_failed = true;
                    notes.push(format!("读不了群成员，没能真正 @ 到 {}（正文里写了名字）。原因：{e}", input.at.join("、")));
                    (Vec::new(), input.at.clone())
                }
            }
        };
        let post = build_post(&input.text, &found, &missing);
        let id = client.send_to_chat(&group.chat_id, "post", post).await?;
        let mut line = format!("已发送到群「{}」：{}", group.name, id.unwrap_or_default());
        if !missing.is_empty() && !members_failed {
            notes.push(format!("群成员里没有：{}（正文里写了名字，没能真正 @ 到；看看名字是不是写错了）", missing.join("、")));
        }
        for n in notes {
            line.push_str(&format!("\n[注意] {n}"));
        }
        Ok(line)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot() -> Bot {
        let mut b = Bot::new_default("b1", "告警排查", "cli_x");
        for (id, name, notify) in [("oc_alert", "告警群", false), ("oc_notify", "沟通群", true)] {
            b.groups.push(Group {
                chat_id: id.into(),
                name: name.into(),
                slug: id.into(),
                projects: vec![],
                doc_url: None,
                trigger: crate::store::config::Trigger::All,
                all_projects: false,
                bot_trigger_keywords: vec![],
                notify_only: notify,
            });
        }
        b
    }

    #[test]
    fn input_validation() {
        assert!(parse_input(r#"{"chat":"沟通群","text":"hi","at":["张三"]}"#).is_ok());
        assert!(parse_input("\u{feff}{\"chat\":\"沟通群\",\"text\":\"hi\"}").is_ok(), "允许 BOM");
        assert!(parse_input(r#"{"chat":" ","text":"hi"}"#).unwrap_err().contains("chat"));
        assert!(parse_input(r#"{"chat":"x","text":""}"#).unwrap_err().contains("text"));
        let many: Vec<String> = (0..11).map(|i| format!("p{i}")).collect();
        assert!(parse_input(&json!({"chat": "x", "text": "t", "at": many}).to_string()).unwrap_err().contains("最多"));
        assert!(parse_input("not json").unwrap_err().contains("用法"));
    }

    #[test]
    fn only_registered_groups() {
        let b = bot();
        assert_eq!(resolve_chat(&b, "沟通群").unwrap().chat_id, "oc_notify");
        assert_eq!(resolve_chat(&b, "oc_alert").unwrap().name, "告警群");
        let e = resolve_chat(&b, "别的群").unwrap_err();
        assert!(e.contains("没有登记群「别的群」") && e.contains("告警群、沟通群"), "{e}");
        assert!(resolve_chat(&b, "oc_other").is_err());
    }

    #[test]
    fn members_matched_by_name() {
        let members = vec![("ou_1".to_string(), "张三".to_string()), ("ou_2".to_string(), "李 四".to_string())];
        let names = vec!["@张三".to_string(), "李四".to_string(), "王五".to_string(), "张三".to_string(), " ".to_string()];
        let (found, missing) = match_members(&names, &members);
        assert_eq!(found, vec![("ou_1".to_string(), "张三".to_string()), ("ou_2".to_string(), "李 四".to_string())]);
        assert_eq!(missing, vec!["王五".to_string()]);
    }

    #[test]
    fn post_puts_mentions_first_then_markdown() {
        let p = build_post("**问题**：x\n[单子](https://example.test/1)", &[("ou_1".into(), "张三".into())], &["王五".into()]);
        let c = &p["zh_cn"]["content"];
        assert_eq!(c[0][0], json!({"tag": "at", "user_id": "ou_1"}));
        assert_eq!(c[0][1]["text"], " @王五", "@ 不到的人只写名字，不在群消息里写排查用的说明");
        assert_eq!(c[1][0]["tag"], "md");
        assert!(c[1][0]["text"].as_str().unwrap().contains("[单子](https://example.test/1)"));
        let plain = build_post("hi", &[], &[]);
        assert_eq!(plain["zh_cn"]["content"].as_array().unwrap().len(), 1, "没有 @ 就只有正文");
    }
}
