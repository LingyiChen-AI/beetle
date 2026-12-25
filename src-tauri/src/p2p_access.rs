//! 私聊白名单：机器人默认只接受主人私聊；别人私聊时回一句提示、记进「最近被拒的私聊」，
//! 主人在机器人配置页点一下把对方加进白名单（`Bot::p2p_allow`），之后对方私聊照常运行（立即生效，不用重启机器人）。
//!
//! 被拒记录存在 `<data>/p2p-requests.json`（按机器人分组，每个机器人最多留 `MAX_REQUESTS` 条，同一个人只留最新一条）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::platform::paths;
use crate::store::config::{self, P2pUser};

/// 每个机器人最多保留的被拒记录数。
pub const MAX_REQUESTS: usize = 20;
/// 同一个人这么久内再私聊不重复回提示（毫秒）。
pub const NOTICE_INTERVAL_MS: i64 = 10 * 60 * 1000;
/// 记录里保留的消息开头字数。
const TEXT_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct P2pRequest {
    #[serde(default)]
    pub union_id: String,
    pub open_id: String,
    /// 取不到名字时为空（应用没开读成员权限）
    #[serde(default)]
    pub name: String,
    /// 对方私聊发的话（开头一段），用来认人
    #[serde(default)]
    pub text: String,
    pub at_ms: i64,
    /// 一共被拒了几次
    #[serde(default = "one")]
    pub count: u32,
}

fn one() -> u32 {
    1
}

impl P2pRequest {
    /// 认人的键：有 union_id 用 union_id（跨应用一致），没有用 open_id。
    pub fn key(&self) -> &str {
        if self.union_id.is_empty() { &self.open_id } else { &self.union_id }
    }
}

/// 机器人配置页「私聊白名单」卡片的数据。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct P2pAccessView {
    pub allow: Vec<P2pUser>,
    pub requests: Vec<P2pRequest>,
}

type Store = BTreeMap<String, Vec<P2pRequest>>;

fn store_path() -> PathBuf {
    paths::data_dir().join("p2p-requests.json")
}

fn load(path: &Path) -> Store {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(path: &Path, store: &Store) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法创建目录：{e}"))?;
    }
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("保存私聊记录失败：{e}"))
}

/// 读写被拒记录串行（多个机器人的消息可能同时到）。
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn truncate(text: &str) -> String {
    let t = text.trim();
    let mut s: String = t.chars().take(TEXT_CHARS).collect();
    if t.chars().count() > TEXT_CHARS {
        s.push('…');
    }
    s
}

/// 记一次被拒的私聊；返回这次要不要回提示（同一个人 `NOTICE_INTERVAL_MS` 内只回一次）。
pub fn record_request_at(path: &Path, bot_id: &str, mut req: P2pRequest) -> bool {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load(path);
    let list = store.entry(bot_id.to_string()).or_default();
    req.text = truncate(&req.text);
    let mut notify = true;
    if let Some(i) = list.iter().position(|r| r.key() == req.key()) {
        let old = list.remove(i);
        notify = req.at_ms - old.at_ms >= NOTICE_INTERVAL_MS;
        req.count = old.count.saturating_add(1);
        if req.name.is_empty() {
            req.name = old.name;
        }
    }
    list.insert(0, req);
    list.truncate(MAX_REQUESTS);
    if let Err(e) = save(path, &store) {
        eprintln!("beetle: {e}");
    }
    notify
}

pub fn record_request(bot_id: &str, req: P2pRequest) -> bool {
    record_request_at(&store_path(), bot_id, req)
}

/// 补上名字（异步取到名字后调用）。
pub fn set_request_name(bot_id: &str, key: &str, name: &str) {
    set_request_name_at(&store_path(), bot_id, key, name);
}

fn set_request_name_at(path: &Path, bot_id: &str, key: &str, name: &str) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load(path);
    let Some(r) = store.get_mut(bot_id).and_then(|l| l.iter_mut().find(|r| r.key() == key)) else { return };
    r.name = name.to_string();
    let _ = save(path, &store);
}

fn take_request(path: &Path, bot_id: &str, key: &str) -> Option<P2pRequest> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load(path);
    let list = store.get_mut(bot_id)?;
    let i = list.iter().position(|r| r.key() == key)?;
    let r = list.remove(i);
    let _ = save(path, &store);
    Some(r)
}

pub fn view_at(path: &Path, bot_id: &str) -> Result<P2pAccessView, String> {
    let cfg = config::load()?;
    let bot = cfg.bots.iter().find(|b| b.id == bot_id).ok_or("机器人不存在")?;
    let requests = load(path).remove(bot_id).unwrap_or_default();
    // 已经在白名单里的不再列在被拒记录里
    let requests = requests.into_iter().filter(|r| !bot.p2p_allow.iter().any(|u| u.key() == r.key())).collect();
    Ok(P2pAccessView { allow: bot.p2p_allow.clone(), requests })
}

/// 把一条被拒记录里的人加进白名单（name 非空时用它作备注名）。
pub fn allow_at(path: &Path, bot_id: &str, key: &str, name: Option<String>, now_ms: i64) -> Result<P2pAccessView, String> {
    let req = take_request(path, bot_id, key).ok_or("这条私聊记录已经不在了，刷新后再试")?;
    let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(req.name.clone());
    let user = P2pUser { union_id: req.union_id.clone(), open_id: req.open_id.clone(), name, added_at: now_ms };
    let result = config::update(|cfg| {
        let bot = cfg.bots.iter_mut().find(|b| b.id == bot_id).ok_or("机器人不存在")?;
        if !bot.p2p_allow.iter().any(|u| u.key() == user.key()) {
            bot.p2p_allow.push(user.clone());
        }
        Ok(())
    });
    if let Err(e) = result {
        // 没加成功：记录放回去，别丢
        record_request_at(path, bot_id, req);
        return Err(e);
    }
    view_at(path, bot_id)
}

/// 直接把一个人加进白名单（配置页搜人选中后调用；ID 已经用机器人应用查好）。被拒记录里有这个人就一并去掉。
pub fn add_user_at(path: &Path, bot_id: &str, user: P2pUser) -> Result<P2pAccessView, String> {
    if user.key().is_empty() {
        return Err("没有取到这个人的用户 ID".into());
    }
    config::update(|cfg| {
        let bot = cfg.bots.iter_mut().find(|b| b.id == bot_id).ok_or("机器人不存在")?;
        match bot.p2p_allow.iter_mut().find(|u| u.key() == user.key()) {
            // 已经在名单里：更新名字和 open_id（之前从被拒记录加的可能没名字）
            Some(u) => {
                if !user.name.is_empty() {
                    u.name = user.name.clone();
                }
                if u.open_id.is_empty() {
                    u.open_id = user.open_id.clone();
                }
            }
            None => bot.p2p_allow.push(user.clone()),
        }
        Ok(())
    })?;
    let _ = take_request(path, bot_id, user.key());
    view_at(path, bot_id)
}

/// 从白名单里移除。
pub fn revoke_at(path: &Path, bot_id: &str, key: &str) -> Result<P2pAccessView, String> {
    config::update(|cfg| {
        let bot = cfg.bots.iter_mut().find(|b| b.id == bot_id).ok_or("机器人不存在")?;
        bot.p2p_allow.retain(|u| u.key() != key);
        Ok(())
    })?;
    view_at(path, bot_id)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[tauri::command]
pub async fn get_p2p_access(bot_id: String) -> Result<P2pAccessView, String> {
    crate::commands::blocking(move || view_at(&store_path(), &bot_id)).await
}

#[tauri::command]
pub async fn allow_p2p(bot_id: String, key: String, name: Option<String>) -> Result<P2pAccessView, String> {
    crate::commands::blocking(move || allow_at(&store_path(), &bot_id, &key, name, now_ms())).await
}

/// 配置页搜人选中后加白名单：用机器人自己的应用身份按邮箱查 union_id（跨应用一致）和本应用下的 open_id。
#[tauri::command]
pub async fn add_p2p_user(bot_id: String, email: String, name: String) -> Result<P2pAccessView, String> {
    let id = bot_id.clone();
    let app_id = crate::commands::blocking(move || {
        let cfg = config::load()?;
        cfg.bots.iter().find(|b| b.id == id).map(|b| b.app_id.clone()).ok_or_else(|| "机器人不存在".to_string())
    })
    .await?;
    let secret = crate::commands::blocking({
        let app_id = app_id.clone();
        move || crate::store::secrets::app_secret(&app_id)
    })
    .await?;
    let client = crate::feishu::transport::Client::new(crate::feishu::transport::Config { app_id, app_secret: secret });
    let union_id = client
        .user_id_by_email(&email, "union_id")
        .await?
        .ok_or("机器人应用查不到这个人（可能不在飞书应用的可用范围里，到开发者后台「可用范围」里加上）")?;
    let open_id = client.user_id_by_email(&email, "open_id").await.ok().flatten().unwrap_or_default();
    let user = P2pUser { union_id, open_id, name: name.trim().to_string(), added_at: now_ms() };
    crate::commands::blocking(move || add_user_at(&store_path(), &bot_id, user)).await
}

#[tauri::command]
pub async fn revoke_p2p(bot_id: String, key: String) -> Result<P2pAccessView, String> {
    crate::commands::blocking(move || revoke_at(&store_path(), &bot_id, &key)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::Bot;

    fn req(union: &str, text: &str, at: i64) -> P2pRequest {
        P2pRequest { union_id: union.into(), open_id: union.replacen("on_", "ou_", 1), name: String::new(), text: text.into(), at_ms: at, count: 1 }
    }

    fn seed_bot() {
        config::update(|cfg| {
            cfg.bots.push(Bot::new_default("b1", "bot", "cli_x"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn record_dedupes_by_person_and_throttles_notice() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        assert!(record_request_at(&p, "b1", req("on_a", "第一句", 1_000)));
        assert!(!record_request_at(&p, "b1", req("on_a", "第二句", 2_000)), "10 分钟内不重复提示");
        assert!(record_request_at(&p, "b1", req("on_b", "别人", 3_000)), "另一个人照常提示");
        assert!(record_request_at(&p, "b1", req("on_a", "过了很久", 2_000 + NOTICE_INTERVAL_MS)));
        let list = load(&p).remove("b1").unwrap();
        assert_eq!(list.iter().map(|r| r.key()).collect::<Vec<_>>(), ["on_a", "on_b"], "同一个人只留最新一条，最新的在前");
        assert_eq!((list[0].text.as_str(), list[0].count), ("过了很久", 3));
    }

    #[test]
    fn record_keeps_at_most_max_and_truncates_text() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        for i in 0..(MAX_REQUESTS + 5) {
            record_request_at(&p, "b1", req(&format!("on_{i}"), &"字".repeat(200), i as i64));
        }
        let list = load(&p).remove("b1").unwrap();
        assert_eq!(list.len(), MAX_REQUESTS);
        assert_eq!(list[0].text.chars().count(), TEXT_CHARS + 1, "截断并带省略号");
    }

    #[test]
    fn name_filled_later_and_kept_on_next_request() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        record_request_at(&p, "b1", req("on_a", "hi", 1));
        set_request_name_at(&p, "b1", "on_a", "黄谨");
        record_request_at(&p, "b1", req("on_a", "again", 2));
        assert_eq!(load(&p)["b1"][0].name, "黄谨");
    }

    #[test]
    fn allow_moves_request_into_whitelist_and_revoke_removes() {
        let _home = crate::test_support::test_home();
        seed_bot();
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        record_request_at(&p, "b1", req("on_a", "hi", 1));
        record_request_at(&p, "b1", req("on_b", "hey", 2));
        let v = allow_at(&p, "b1", "on_a", Some(" 黄谨 ".into()), 99).unwrap();
        assert_eq!(v.allow.len(), 1);
        assert_eq!((v.allow[0].union_id.as_str(), v.allow[0].open_id.as_str(), v.allow[0].name.as_str(), v.allow[0].added_at), ("on_a", "ou_a", "黄谨", 99));
        assert_eq!(v.requests.iter().map(|r| r.key()).collect::<Vec<_>>(), ["on_b"]);
        assert_eq!(config::load().unwrap().bots[0].p2p_allow.len(), 1, "写进了机器人配置");
        assert!(allow_at(&p, "b1", "on_a", None, 100).unwrap_err().contains("不在了"));
        let v = revoke_at(&p, "b1", "on_a").unwrap();
        assert!(v.allow.is_empty());
        assert!(config::load().unwrap().bots[0].p2p_allow.is_empty());
    }

    #[test]
    fn add_user_directly_dedupes_and_clears_matching_request() {
        let _home = crate::test_support::test_home();
        seed_bot();
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        record_request_at(&p, "b1", req("on_a", "hi", 1));
        let u = |name: &str| P2pUser { union_id: "on_a".into(), open_id: "ou_a".into(), name: name.into(), added_at: 5 };
        let v = add_user_at(&p, "b1", u("")).unwrap();
        assert_eq!(v.allow.len(), 1);
        assert!(v.requests.is_empty(), "被拒记录里的同一个人一并去掉");
        let v = add_user_at(&p, "b1", u("黄谨")).unwrap();
        assert_eq!(v.allow.len(), 1, "重复添加不重复");
        assert_eq!(v.allow[0].name, "黄谨", "补上名字");
        let empty = P2pUser { union_id: String::new(), open_id: String::new(), name: "x".into(), added_at: 0 };
        assert!(add_user_at(&p, "b1", empty).is_err());
    }

    #[test]
    fn allow_unknown_bot_keeps_request() {
        let _home = crate::test_support::test_home();
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("r.json");
        record_request_at(&p, "nope", req("on_a", "hi", 1));
        assert!(allow_at(&p, "nope", "on_a", None, 1).is_err());
        assert_eq!(load(&p)["nope"].len(), 1, "失败时记录放回去");
    }
}
