//! 分身用的 lark-cli 用户身份操作：列私聊、拉消息、发送 / 回复。
//!
//! 读消息走原始接口 `api GET /open-apis/im/v1/messages`（`+chat-messages-list` 的 create_time
//! 只到分钟、sender 没有 union_id，不够用）：create_time 是毫秒，带 parent_id / mentions。
//! 实测（lark-cli 1.0.98）：列表接口即使传 `user_id_type=union_id`，用户发送人仍返回 open_id，
//! 只有单条接口 `GET /messages/<id>` 才返回 union_id，所以列表结果里的 ou_ 开头 id
//! 仍用 `contact +get-user` 补换（进程内缓存），已是 on_ 开头的不再查。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use super::intake::RawMsg;
use crate::feishu::lark_cli::{LarkCli, UserIds};

/// 分身需要的三项用户身份权限。
pub const REQUIRED_SCOPES: [&str; 3] = [
    "im:message.p2p_msg:get_as_user",
    "im:message.group_msg:get_as_user",
    "im:message.send_as_user",
];

#[derive(Debug, Clone, PartialEq)]
pub struct P2pChat {
    pub chat_id: String,
    pub name: String,
    pub peer_is_bot: bool,
}

pub trait AvatarLark: Send + Sync {
    fn owner(&self) -> Result<UserIds, String>;
    /// 返回缺失的权限（空表示齐全）。
    fn scopes_ok(&self) -> Result<Vec<String>, String>;
    fn p2p_chats(&self, limit: u32) -> Result<Vec<P2pChat>, String>;
    /// 起点之后的新消息（create_ms > start_ms），按时间正序。最多翻 3 页即 150 条；
    /// 超出时只返回最早的 150 条，调用方游标只推进到已返回的最后一条，剩下的下一轮再取。
    fn messages_since(&self, chat_id: &str, chat_name: &str, chat_type: &str, start_ms: i64) -> Result<Vec<RawMsg>, String>;
    /// 最近 n 条，按时间正序。
    fn context(&self, chat_id: &str, chat_name: &str, chat_type: &str, n: u32) -> Result<Vec<RawMsg>, String>;
    fn send(&self, chat_id: &str, text: &str, idem: &str) -> Result<String, String>;
    fn reply(&self, msg_id: &str, text: &str, idem: &str) -> Result<String, String>;
    fn message_text(&self, msg_id: &str) -> Result<String, String>;
    fn message_sender_union(&self, msg_id: &str) -> Result<Option<String>, String>;
}

/// 生产用：每次调用都现找 lark-cli（同 `SystemLark`）。
pub struct SystemAvatarLark;

// ---------- 纯函数 ----------

pub fn parse_p2p_chats(v: &Value) -> Vec<P2pChat> {
    v.pointer("/data/chats")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| {
                    Some(P2pChat {
                        chat_id: c["chat_id"].as_str()?.to_string(),
                        name: c["name"].as_str().unwrap_or_default().to_string(),
                        peer_is_bot: c["p2p_target_type"].as_str() == Some("bot"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// post 消息正文：拼接所有段落里的 text / a / at 文本，段落之间换行。
fn post_text(body: &Value) -> String {
    // 有的返回带语言包装 {"zh_cn": {"title":..,"content":[..]}}
    let inner = if body["content"].is_array() {
        body
    } else {
        body.as_object()
            .and_then(|o| o.values().find(|v| v["content"].is_array()))
            .unwrap_or(body)
    };
    let mut lines: Vec<String> = Vec::new();
    if let Some(t) = inner["title"].as_str().filter(|s| !s.is_empty()) {
        lines.push(t.to_string());
    }
    for para in inner["content"].as_array().into_iter().flatten() {
        let mut line = String::new();
        for el in para.as_array().into_iter().flatten() {
            match el["tag"].as_str().unwrap_or_default() {
                "text" => line.push_str(el["text"].as_str().unwrap_or_default()),
                // 链接保留地址（Markdown 写法），AI 和客户端（PR 识别）才看得到
                "a" => {
                    let text = el["text"].as_str().unwrap_or_default();
                    match el["href"].as_str().filter(|h| !h.is_empty()) {
                        Some(h) if text.is_empty() || text == h => line.push_str(h),
                        Some(h) => line.push_str(&format!("[{text}]({h})")),
                        None => line.push_str(text),
                    }
                }
                "img" => line.push_str("[图片]"),
                "media" => line.push_str("[视频]"),
                "at" => {
                    line.push('@');
                    line.push_str(el["user_name"].as_str().unwrap_or_default());
                }
                _ => {}
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// 按消息类型取正文：text / post 取文字，其余用占位。
fn api_body_text(m: &Value) -> String {
    let msg_type = m["msg_type"].as_str().unwrap_or_default();
    let body: Value = m["body"]["content"]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    match msg_type {
        "text" => {
            let mut t = body["text"].as_str().unwrap_or_default().to_string();
            // 按 key 长度从长到短换，免得 @_user_1 先把 @_user_10 的前缀吃掉。
            let mut pairs: Vec<(&str, &str)> = m["mentions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|mt| Some((mt["key"].as_str()?, mt["name"].as_str()?)))
                .collect();
            pairs.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
            for (key, name) in pairs {
                t = t.replace(key, &format!("@{name}"));
            }
            t
        }
        "post" => post_text(&body),
        "image" => "[图片]".to_string(),
        "file" => "[文件]".to_string(),
        other => format!("[{other}]"),
    }
}

/// 解析原始接口 `GET /open-apis/im/v1/messages` 的返回（`data.items[]`）。
/// 发送人 / @ 的 id 取接口返回值：理想情况是 union_id（on_ 开头）；
/// 实测列表接口对用户发送人仍返回 open_id（ou_ 开头），交给 `resolve_unions` 补换。
/// 已撤回的消息跳过；create_time 是毫秒字符串。
pub fn parse_api_messages(v: &Value, chat_id: &str, chat_name: &str, chat_type: &str) -> Vec<RawMsg> {
    v.pointer("/data/items")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter(|m| !m["deleted"].as_bool().unwrap_or(false))
                .filter_map(|m| {
                    let sender = &m["sender"];
                    let is_bot = sender["sender_type"].as_str().map(|t| t != "user").unwrap_or(false);
                    let mentions = m["mentions"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x["id"].as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    Some(RawMsg {
                        msg_id: m["message_id"].as_str()?.to_string(),
                        chat_id: chat_id.to_string(),
                        chat_name: chat_name.to_string(),
                        chat_type: chat_type.to_string(),
                        sender_union_id: sender["id"].as_str()?.to_string(),
                        sender_name: sender["name"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| if is_bot { "机器人".to_string() } else { String::new() }),
                        text: api_body_text(m),
                        create_ms: m["create_time"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                        parent_id: m["parent_id"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
                        mention_union_ids: mentions,
                        mentions_avatar_bot: false,
                        sender_is_bot: is_bot,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 读消息的接口参数（`api GET /open-apis/im/v1/messages --params`）。
pub fn list_params(chat_id: &str, order: &str, page_size: u32, start_secs: Option<i64>, page_token: Option<&str>) -> String {
    let mut p = serde_json::json!({
        "container_id_type": "chat",
        "container_id": chat_id,
        "sort_type": order,
        "page_size": page_size.to_string(),
        "user_id_type": "union_id",
    });
    if let Some(s) = start_secs {
        p["start_time"] = Value::String(s.to_string());
    }
    if let Some(t) = page_token {
        p["page_token"] = Value::String(t.to_string());
    }
    p.to_string()
}


/// 把消息里的 open_id（发送人、@）换成 union_id，并补上发送人姓名；机器人发送人不查。
/// `lookup` 返回 (union_id, 姓名)；查不到（离职等）就保留原 ou_ id、姓名留空，不影响其它消息。
pub fn resolve_unions(msgs: &mut [RawMsg], mut lookup: impl FnMut(&str) -> Option<(String, String)>) {
    for m in msgs.iter_mut() {
        if !m.sender_is_bot && m.sender_union_id.starts_with("ou_") {
            if let Some((union, name)) = lookup(&m.sender_union_id) {
                m.sender_union_id = union;
                if m.sender_name.is_empty() {
                    m.sender_name = name;
                }
            }
        }
        for u in m.mention_union_ids.iter_mut() {
            if u.starts_with("ou_") {
                if let Some((union, _)) = lookup(u) {
                    *u = union;
                }
            }
        }
    }
}

/// 原始接口可能退出码 0 但返回 `ok:false`，必须当错误，不能当成空列表。
pub fn check_ok(v: &Value) -> Result<(), String> {
    if v["ok"].as_bool() == Some(false) {
        let msg = v.pointer("/error/message").and_then(|m| m.as_str()).unwrap_or("未知错误");
        return Err(format!("lark-cli 接口返回失败：{msg}"));
    }
    Ok(())
}

/// 授权状态里缺哪些分身必需的权限。
pub fn missing_scopes(v: &Value) -> Vec<String> {
    let granted = v.pointer("/identities/user/scope").and_then(|s| s.as_str()).unwrap_or_default();
    let have: Vec<&str> = granted.split_whitespace().collect();
    REQUIRED_SCOPES
        .iter()
        .filter(|s| !have.contains(s))
        .map(|s| s.to_string())
        .collect()
}

/// `+messages-send` 的参数。正文作为单个 argv 元素原样传入（多行也完整）。
pub fn send_args(chat_id: &str, text: &str, idem: &str) -> Vec<String> {
    ["im", "+messages-send", "--as", "user", "--chat-id", chat_id, "--text", text, "--idempotency-key", idem]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn reply_args(msg_id: &str, text: &str, idem: &str) -> Vec<String> {
    ["im", "+messages-reply", "--as", "user", "--message-id", msg_id, "--text", text, "--idempotency-key", idem]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn run(cli: &LarkCli, args: &[String]) -> Result<Value, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    cli.run_json(&refs)
}

fn sent_id(v: &Value) -> Result<String, String> {
    v.pointer("/data/message_id")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "lark-cli 没有返回消息 id".to_string())
}

type UnionEntry = Option<(String, String)>;

/// open_id -> (union_id, 姓名) 的进程内缓存；None 表示接口成功但确实没有 union_id。
/// 接口报错（超时 / 网络）不进缓存，下次再查。
fn union_cache() -> &'static Mutex<HashMap<String, UnionEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, UnionEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_cache() -> std::sync::MutexGuard<'static, HashMap<String, UnionEntry>> {
    union_cache().lock().unwrap_or_else(|e| e.into_inner())
}

/// `contact +get-user` 的返回 → (union_id, 姓名)。
/// 实测用户身份查同事时常常不给 union_id、只给姓名：这时 id 保留原 open_id，姓名照样带回，
/// 免得发送人名字也跟着丢（界面上只剩一个「?」）。两样都没有才是 None。
fn union_entry(v: &Value, open_id: &str) -> UnionEntry {
    let name = v.pointer("/data/user/name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
    match v.pointer("/data/user/union_id").and_then(|u| u.as_str()).filter(|s| !s.is_empty()) {
        Some(u) => Some((u.to_string(), name)),
        None if !name.is_empty() => Some((open_id.to_string(), name)),
        None => None,
    }
}

/// 查 open_id 对应的 (union_id, 姓名)。Err 表示查询本身失败（不缓存）。
fn union_of(cli: &LarkCli, open_id: &str) -> Result<UnionEntry, String> {
    if let Some(hit) = lock_cache().get(open_id) {
        return Ok(hit.clone());
    }
    let v = cli.run_json(&["contact", "+get-user", "--user-id", open_id, "--user-id-type", "open_id", "--as", "user"])?;
    check_ok(&v)?;
    let found = union_entry(&v, open_id);
    lock_cache().insert(open_id.to_string(), found.clone());
    Ok(found)
}

/// 主人身份（lark-cli 命名空间的 open_id + union_id）。成功才缓存，失败下次再取。
fn cached_owner(cli: &LarkCli) -> Result<UserIds, String> {
    static OWNER: Mutex<Option<UserIds>> = Mutex::new(None);
    let mut g = OWNER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(o) = g.as_ref() {
        return Ok(o.clone());
    }
    let o = cli.current_user()?;
    *g = Some(o.clone());
    Ok(o)
}

/// 前端人员搜索拿到的 open_id（ou_，lark-cli 命名空间）换成 (union_id, 姓名)。
/// Ok(None)：接口成功但没有 union_id；Err：查询本身失败。
pub fn open_id_to_union(open_id: &str) -> Result<Option<(String, String)>, String> {
    // 只拿到姓名、没有 union_id 的不算换成功
    Ok(union_of(&LarkCli::detect()?, open_id)?.filter(|(u, _)| u != open_id))
}

/// 发送人的姓名和头像，给分身页面显示用。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct UserProfile {
    pub name: String,
    /// 72x72 头像地址；查不到为空
    pub avatar: String,
}

fn profile_cache() -> &'static Mutex<HashMap<String, UserProfile>> {
    static CACHE: OnceLock<Mutex<HashMap<String, UserProfile>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 搜索用户接口（`GET /open-apis/search/v1/user`）的返回里，取 open_id 对应那个人的 72 像素头像。
fn avatar_in_search(v: &Value, open_id: &str) -> String {
    v.pointer("/data/users")
        .and_then(|a| a.as_array())
        .and_then(|a| a.iter().find(|u| u["open_id"].as_str() == Some(open_id)))
        .and_then(|u| u.pointer("/avatar/avatar_72").and_then(|s| s.as_str()))
        .unwrap_or_default()
        .to_string()
}

/// 查发送人姓名和头像。`id` 是 open_id（ou_）或 union_id（on_）。
/// 实测用户身份下 `contact +get-user` 不给头像、通讯录用户接口缺权限，
/// 只有搜索用户接口带头像：先按 id 取姓名和 open_id，再按姓名搜，用 open_id 对上那个人。
/// 成功才缓存；头像没搜到时只返回姓名。
pub fn user_profile(id: &str) -> Result<UserProfile, String> {
    if let Some(p) = profile_cache().lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        return Ok(p.clone());
    }
    let cli = LarkCli::detect()?;
    let id_type = if id.starts_with("on_") { "union_id" } else { "open_id" };
    let v = cli.run_json(&["contact", "+get-user", "--user-id", id, "--user-id-type", id_type, "--as", "user"])?;
    check_ok(&v)?;
    let name = v.pointer("/data/user/name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
    let open_id = v
        .pointer("/data/user/open_id")
        .or_else(|| v.pointer("/data/user/user_id"))
        .and_then(|s| s.as_str())
        .filter(|s| s.starts_with("ou_"))
        .unwrap_or(if id_type == "open_id" { id } else { "" })
        .to_string();
    let mut avatar = String::new();
    if !name.is_empty() && !open_id.is_empty() {
        let params = serde_json::json!({ "query": name, "page_size": "20" }).to_string();
        if let Ok(s) = cli.run_json(&["api", "GET", "/open-apis/search/v1/user", "--as", "user", "--params", &params])
            && check_ok(&s).is_ok()
        {
            avatar = avatar_in_search(&s, &open_id);
        }
    }
    let p = UserProfile { name, avatar };
    profile_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), p.clone());
    Ok(p)
}

/// 补 union_id：主人本人的 open_id 直接换成主人 union_id，不发查询（主人不能因为一次查询失败就被当成别人）；
/// 其它 id 走 `query`。查询失败（Err）时保留原 id，同一轮内同一个 id 只查一次，失败不跨轮缓存。
pub fn resolve_unions_with_owner(
    msgs: &mut [RawMsg],
    owner: &UserIds,
    mut query: impl FnMut(&str) -> Result<UnionEntry, String>,
) {
    let mut round: HashMap<String, UnionEntry> = HashMap::new();
    resolve_unions(msgs, |o| {
        if o == owner.open_id {
            return Some((owner.union_id.clone(), String::new()));
        }
        round.entry(o.to_string()).or_insert_with(|| query(o).unwrap_or(None)).clone()
    });
}

/// 取单条消息（`user_id_type=union_id`，实测单条接口会按此返回 union_id）。
fn get_message(cli: &LarkCli, msg_id: &str) -> Result<Value, String> {
    let v = cli.run_json(&[
        "api", "GET", &format!("/open-apis/im/v1/messages/{msg_id}"), "--as", "user", "--params",
        r#"{"user_id_type":"union_id"}"#,
    ])?;
    check_ok(&v)?;
    Ok(v)
}

/// 调原始接口读消息，最多翻 `max_pages` 页；返回按时间正序、已补好 union_id。
fn fetch_messages(
    cli: &LarkCli,
    owner: &UserIds,
    chat_id: &str,
    chat_name: &str,
    chat_type: &str,
    order: &str,
    page_size: u32,
    start_secs: Option<i64>,
    after_ms: Option<i64>,
    max_pages: u32,
) -> Result<Vec<RawMsg>, String> {
    let mut all: Vec<RawMsg> = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..max_pages {
        let params = list_params(chat_id, order, page_size, start_secs, token.as_deref());
        let v = cli.run_json(&["api", "GET", "/open-apis/im/v1/messages", "--as", "user", "--params", &params])?;
        check_ok(&v)?;
        all.extend(parse_api_messages(&v, chat_id, chat_name, chat_type));
        let has_more = v.pointer("/data/has_more").and_then(|b| b.as_bool()).unwrap_or(false);
        token = v.pointer("/data/page_token").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(str::to_string);
        if !has_more || token.is_none() {
            break;
        }
    }
    // 先过滤再补 union_id，少查不需要的人。
    if let Some(t) = after_ms {
        all.retain(|m| m.create_ms > t);
    }
    resolve_unions_with_owner(&mut all, owner, |o| union_of(cli, o));
    all.sort_by_key(|m| m.create_ms);
    Ok(all)
}

impl AvatarLark for SystemAvatarLark {
    fn owner(&self) -> Result<UserIds, String> {
        cached_owner(&LarkCli::detect()?)
    }

    fn scopes_ok(&self) -> Result<Vec<String>, String> {
        let v = LarkCli::detect()?.run_json(&["auth", "status"])?;
        Ok(missing_scopes(&v))
    }

    fn p2p_chats(&self, limit: u32) -> Result<Vec<P2pChat>, String> {
        let v = LarkCli::detect()?.run_json(&[
            "im", "+chat-list", "--as", "user", "--types", "p2p", "--sort", "active_time", "--page-size", &limit.to_string(),
        ])?;
        Ok(parse_p2p_chats(&v))
    }

    fn messages_since(&self, chat_id: &str, chat_name: &str, chat_type: &str, start_ms: i64) -> Result<Vec<RawMsg>, String> {
        let cli = LarkCli::detect()?;
        let owner = cached_owner(&cli)?;
        // start_time 只到秒，向下取整会多拿到边界那一秒的消息，再按毫秒过滤掉。
        fetch_messages(&cli, &owner, chat_id, chat_name, chat_type, "ByCreateTimeAsc", 50, Some(start_ms.div_euclid(1000)), Some(start_ms), 3)
    }

    fn context(&self, chat_id: &str, chat_name: &str, chat_type: &str, n: u32) -> Result<Vec<RawMsg>, String> {
        let cli = LarkCli::detect()?;
        let owner = cached_owner(&cli)?;
        // 倒序取最近 n 条，fetch_messages 里再翻成时间正序。
        fetch_messages(&cli, &owner, chat_id, chat_name, chat_type, "ByCreateTimeDesc", n.clamp(1, 50), None, None, 1)
    }

    fn send(&self, chat_id: &str, text: &str, idem: &str) -> Result<String, String> {
        let cli = LarkCli::detect()?;
        sent_id(&run(&cli, &send_args(chat_id, text, idem))?)
    }

    fn reply(&self, msg_id: &str, text: &str, idem: &str) -> Result<String, String> {
        let cli = LarkCli::detect()?;
        sent_id(&run(&cli, &reply_args(msg_id, text, idem))?)
    }

    fn message_text(&self, msg_id: &str) -> Result<String, String> {
        let v = get_message(&LarkCli::detect()?, msg_id)?;
        let m = v.pointer("/data/items/0").ok_or("lark-cli 没有返回消息内容")?;
        Ok(api_body_text(m))
    }

    fn message_sender_union(&self, msg_id: &str) -> Result<Option<String>, String> {
        let cli = LarkCli::detect()?;
        let v = get_message(&cli, msg_id)?;
        let s = &v["data"]["items"][0]["sender"];
        if s["sender_type"].as_str().map(|t| t != "user").unwrap_or(false) {
            return Ok(None);
        }
        match s["id"].as_str() {
            Some(id) if id.starts_with("ou_") => {
                let owner = cached_owner(&cli)?;
                if id == owner.open_id {
                    return Ok(Some(owner.union_id));
                }
                // 查询失败返回 Err；Ok(None) 只表示确实没有 union_id
                Ok(union_of(&cli, id)?.map(|(u, _)| u))
            }
            Some(id) => Ok(Some(id.to_string())),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(s: &str) -> Value {
        serde_json::from_str(s).expect("测试数据是合法 JSON")
    }

    #[test]
    fn parse_p2p_chats_marks_bots() {
        let chats = parse_p2p_chats(&fixture(include_str!("testdata/chat_list.json")));
        assert_eq!(chats.len(), 2);
        assert_eq!(chats[0], P2pChat { chat_id: "oc_test_bot".into(), name: "云文档助手".into(), peer_is_bot: true });
        assert!(!chats[1].peer_is_bot);
        assert_eq!(chats[1].name, "张三");
    }

    #[test]
    fn parse_api_messages_extracts_fields() {
        let v = fixture(include_str!("testdata/api_messages.json"));
        let msgs = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        // 已撤回的那条被跳过
        assert_eq!(msgs.len(), 5);
        let m = &msgs[0];
        assert_eq!(m.msg_id, "om_test1");
        assert_eq!(m.chat_id, "oc_test1");
        assert_eq!(m.chat_name, "张三");
        assert_eq!(m.chat_type, "p2p");
        assert_eq!(m.sender_union_id, "on_test2");
        // @_user_1 被替换成 @姓名
        assert_eq!(m.text, "@李四 发版进度怎么样了？");
        assert_eq!(m.create_ms, 1_796_896_560_123);
        assert_eq!(m.parent_id.as_deref(), Some("om_test0"));
        assert_eq!(m.mention_union_ids, vec!["on_test1".to_string()]);
        assert!(!m.sender_is_bot);
        // 多行文本完整
        assert_eq!(msgs[1].text, "收到，\n稍后回复你");
        assert_eq!(msgs[1].parent_id, None);
        // post：段落换行，链接带地址，at 取名字
        assert_eq!(msgs[2].text, "看下[文档](https://example.com/doc)\n@李四 谢谢");
        assert_eq!(msgs[3].text, "[图片]");
        // 机器人发送人
        assert!(msgs[4].sender_is_bot);
        assert_eq!(msgs[4].text, "[interactive]");
    }

    #[test]
    fn post_links_keep_href() {
        let body = serde_json::json!({"title": "", "content": [[
            {"tag": "a", "text": "fix: xx · Pull Request !86", "href": "https://gitee.com/o/r/pulls/86"},
            {"tag": "text", "text": " 看下"}
        ], [
            {"tag": "a", "text": "https://x.cn/a", "href": "https://x.cn/a"},
            {"tag": "a", "text": "无地址"}
        ]]});
        assert_eq!(post_text(&body), "[fix: xx · Pull Request !86](https://gitee.com/o/r/pulls/86) 看下\nhttps://x.cn/a无地址");
    }

    #[test]
    fn union_entry_keeps_name_without_union_id() {
        // 实测：用户身份查同事只返回 name + user_id，没有 union_id
        let v = serde_json::json!({"ok": true, "data": {"user": {"name": "张三", "user_id": "ou_a"}}});
        assert_eq!(union_entry(&v, "ou_a"), Some(("ou_a".into(), "张三".into())));
        let v = serde_json::json!({"ok": true, "data": {"user": {"name": "张三", "union_id": "on_a"}}});
        assert_eq!(union_entry(&v, "ou_a"), Some(("on_a".into(), "张三".into())));
        let v = serde_json::json!({"ok": true, "data": {"user": {}}});
        assert_eq!(union_entry(&v, "ou_a"), None);
    }

    #[test]
    fn avatar_in_search_matches_open_id() {
        let v = serde_json::json!({"data": {"users": [
            {"open_id": "ou_b", "name": "张三", "avatar": {"avatar_72": "https://x/b72"}},
            {"open_id": "ou_a", "name": "张三", "avatar": {"avatar_72": "https://x/a72"}}
        ]}});
        assert_eq!(avatar_in_search(&v, "ou_a"), "https://x/a72");
        assert_eq!(avatar_in_search(&v, "ou_c"), "");
    }

    #[test]
    fn resolve_unions_only_converts_open_ids() {
        let v = fixture(include_str!("testdata/api_messages.json"));
        let mut msgs = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        let mut calls = Vec::new();
        resolve_unions(&mut msgs, |o| {
            calls.push(o.to_string());
            Some((o.replace("ou_", "on_"), "张三".to_string()))
        });
        // 已经是 union_id 的不再查；列表接口仍返回 open_id 的才补换
        assert_eq!(calls, vec!["ou_test2".to_string()]);
        assert_eq!(msgs[3].sender_union_id, "on_test2");
        // 原始接口没有姓名，换 id 时一并补上
        assert_eq!(msgs[3].sender_name, "张三");
        assert_eq!(msgs[4].sender_name, "机器人");
        // 机器人发送人保持原 id
        assert_eq!(msgs[4].sender_union_id, "cli_testbot");
    }

    #[test]
    fn unresolvable_sender_does_not_break_others() {
        let v = fixture(include_str!("testdata/api_messages.json"));
        let mut msgs = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        let base = msgs[3].clone();
        msgs.push(RawMsg { msg_id: "om_x".into(), sender_union_id: "ou_gone".into(), sender_name: String::new(), ..base });
        resolve_unions(&mut msgs, |o| if o == "ou_gone" { None } else { Some((o.replace("ou_", "on_"), "张三".into())) });
        assert_eq!(msgs[3].sender_union_id, "on_test2");
        assert_eq!(msgs[5].sender_union_id, "ou_gone");
        assert_eq!(msgs[5].sender_name, "");
    }

    #[test]
    fn owner_open_id_resolves_without_query_and_failures_retry() {
        let v = fixture(include_str!("testdata/api_messages.json"));
        let owner = UserIds { open_id: "ou_test2".into(), union_id: "on_owner".into() };
        // 查询一律失败：主人本人的消息也要拿到主人 union_id，且不发查询
        let mut msgs = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        let mut calls = 0;
        resolve_unions_with_owner(&mut msgs, &owner, |_| {
            calls += 1;
            Err("超时".to_string())
        });
        assert_eq!(msgs[3].sender_union_id, "on_owner");
        assert_eq!(calls, 0);
        // 非主人查询失败：保留原 id；同一轮同一个 id 只查一次，下一轮会重试
        let other = UserIds { open_id: "ou_me".into(), union_id: "on_me".into() };
        let mut round1 = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        let extra = RawMsg { msg_id: "om_y".into(), ..round1[3].clone() };
        round1.push(extra);
        let mut n1 = 0;
        resolve_unions_with_owner(&mut round1, &other, |_| {
            n1 += 1;
            Err("超时".to_string())
        });
        assert_eq!(round1[3].sender_union_id, "ou_test2");
        assert_eq!(n1, 1);
        let mut round2 = parse_api_messages(&v, "oc_test1", "张三", "p2p");
        let mut n2 = 0;
        resolve_unions_with_owner(&mut round2, &other, |o| {
            n2 += 1;
            Ok(Some((o.replace("ou_", "on_"), "张三".into())))
        });
        assert_eq!(n2, 1);
        assert_eq!(round2[3].sender_union_id, "on_test2");
    }

    #[test]
    fn api_ok_false_is_error() {
        let v = serde_json::json!({"ok": false, "error": {"message": "no permission"}});
        let e = check_ok(&v).unwrap_err();
        assert!(e.contains("no permission"));
        assert!(check_ok(&fixture(include_str!("testdata/api_messages.json"))).is_ok());
    }

    #[test]
    fn mention_keys_longest_first() {
        let m = serde_json::json!({
            "msg_type": "text",
            "body": {"content": "{\"text\":\"@_user_1 和 @_user_10 都来\"}"},
            "mentions": [
                {"key": "@_user_1", "id": "on_a", "name": "甲"},
                {"key": "@_user_10", "id": "on_b", "name": "乙"}
            ]
        });
        assert_eq!(api_body_text(&m), "@甲 和 @乙 都来");
    }

    #[test]
    fn list_params_has_union_id_and_start() {
        let p: Value = serde_json::from_str(&list_params("oc_x", "ByCreateTimeAsc", 50, Some(100), Some("tk"))).unwrap();
        assert_eq!(p["container_id"], "oc_x");
        assert_eq!(p["user_id_type"], "union_id");
        assert_eq!(p["start_time"], "100");
        assert_eq!(p["page_token"], "tk");
        assert_eq!(p["sort_type"], "ByCreateTimeAsc");
    }

    #[test]
    fn missing_scopes_lists_absent() {
        let raw = include_str!("testdata/auth_status.json");
        assert!(missing_scopes(&fixture(raw)).is_empty());
        let without = raw.replace(" im:message.send_as_user", "");
        assert_eq!(missing_scopes(&fixture(&without)), vec!["im:message.send_as_user".to_string()]);
    }

    #[test]
    fn multiline_text_survives() {
        let text = "第一行\n第二行\n\n第四行";
        let args = send_args("oc_test1", text, "idem-1");
        assert_eq!(args.iter().filter(|a| a.as_str() == text).count(), 1);
        assert!(args.contains(&"--idempotency-key".to_string()));
        let r = reply_args("om_test1", text, "idem-2");
        assert_eq!(r.iter().filter(|a| a.as_str() == text).count(), 1);
    }

    /// 只读验证：对真实 lark-cli 列私聊、拉消息，确认能解析。不会发送任何消息。
    #[test]
    #[ignore]
    fn live_p2p_list() {
        let lark = SystemAvatarLark;
        let chats = lark.p2p_chats(3).expect("列私聊");
        assert!(!chats.is_empty());
        println!("{chats:?}");
        let start = chrono::Utc::now().timestamp_millis() - 7 * 86_400_000;
        let c = &chats[0];
        let msgs = lark.messages_since(&c.chat_id, &c.name, "p2p", start).expect("拉消息");
        println!("拉到 {} 条", msgs.len());
        let ctx = lark.context(&c.chat_id, &c.name, "p2p", 3).expect("取上下文");
        assert!(ctx.windows(2).all(|w| w[0].create_ms <= w[1].create_ms));
        println!("缺权限：{:?}", lark.scopes_ok().expect("查权限"));
    }
}
