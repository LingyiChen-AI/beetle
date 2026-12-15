//! 私聊轮询器：定时拉最近活跃私聊的新消息，游标持久化在 AvatarStore。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::intake::RawMsg;
use super::lark::AvatarLark;
use super::store::AvatarStore;

/// 每轮最多看多少个私聊。
const CHAT_LIMIT: u32 = 10;
const ACTIVE_MS: i64 = 15_000;
const IDLE_MS: i64 = 120_000;
const MAX_BACKOFF_MS: i64 = 600_000;
/// 多久内有对方消息算「活跃」。
const ACTIVE_WINDOW_MS: i64 = 180_000;

/// 下一轮间隔：有失败按指数退避（上限 10 分钟）；3 分钟内有活动 15 秒；否则 2 分钟。
pub fn next_interval_ms(now_ms: i64, last_activity_ms: Option<i64>, consecutive_failures: u32) -> i64 {
    if consecutive_failures > 0 {
        let factor = 1i64 << consecutive_failures.min(20);
        return (ACTIVE_MS * factor).min(MAX_BACKOFF_MS);
    }
    match last_activity_ms {
        Some(t) if now_ms - t <= ACTIVE_WINDOW_MS => ACTIVE_MS,
        _ => IDLE_MS,
    }
}

/// 一轮轮询的结果：已读到的消息（含主人自己发的）、对方最新活动时间、部分会话的错误。
#[derive(Debug, Default)]
pub struct PollResult {
    pub msgs: Vec<RawMsg>,
    /// 非主人消息里最晚的 create_ms（owner 未知时不统计）。
    pub latest_activity_ms: Option<i64>,
    /// 某个会话读取失败时的第一条错误；其他会话的结果仍保留，失败会话游标不动，下轮重试。
    pub error: Option<String>,
    /// 本轮有会话要读、且全部失败（用于决定是否退避）。
    pub all_failed: bool,
}

/// 每个会话上一轮已见过的 msg_id，用来去掉同一毫秒的重复消息。
type Seen = HashMap<String, HashSet<String>>;

fn poll_inner(
    lark: &dyn AvatarLark,
    store: &AvatarStore,
    default_cursor_ms: i64,
    owner_union: Option<&str>,
    mut seen: Option<&mut Seen>,
) -> Result<PollResult, String> {
    let chats = lark.p2p_chats(CHAT_LIMIT)?;
    let mut res = PollResult::default();
    let (mut total, mut failed) = (0u32, 0u32);
    for chat in chats.iter().filter(|c| !c.peer_is_bot) {
        total += 1;
        // 没有游标的会话以启动时刻为起点：不补历史，也不丢启动后才出现的新会话的第一条。
        let cursor = match store.cursor(&chat.chat_id)? {
            Some(c) => c,
            None => {
                store.set_cursor(&chat.chat_id, default_cursor_ms)?;
                default_cursor_ms
            }
        };
        // 带去重集合时从 cursor-1 起读（messages_since 严格大于 start），不漏同一毫秒的后续消息。
        let start = if seen.is_some() { cursor - 1 } else { cursor };
        let mut msgs = match lark.messages_since(&chat.chat_id, &chat.name, "p2p", start) {
            Ok(m) => m,
            Err(e) => {
                failed += 1;
                res.error.get_or_insert(e);
                continue;
            }
        };
        if let Some(seen) = seen.as_deref_mut() {
            let prev = seen.get(&chat.chat_id);
            msgs.retain(|m| !prev.map(|s| s.contains(&m.msg_id)).unwrap_or(false));
        }
        msgs.retain(|m| m.create_ms > start);
        msgs.sort_by_key(|m| m.create_ms);
        let Some(last) = msgs.last() else { continue };
        // 游标只推进到实际返回的最后一条，不推进到 now。
        store.set_cursor(&chat.chat_id, last.create_ms.max(cursor))?;
        if let Some(seen) = seen.as_deref_mut() {
            let set = seen.entry(chat.chat_id.clone()).or_default();
            set.extend(msgs.iter().map(|m| m.msg_id.clone()));
            // 只需记住最近一批，免得无限增长。
            if set.len() > 300 {
                set.clear();
                set.extend(msgs.iter().map(|m| m.msg_id.clone()));
            }
        }
        if let Some(owner) = owner_union {
            let latest = msgs.iter().filter(|m| m.sender_union_id != owner).map(|m| m.create_ms).max();
            res.latest_activity_ms = res.latest_activity_ms.max(latest);
        }
        res.msgs.extend(msgs);
    }
    res.all_failed = total > 0 && failed == total;
    Ok(res)
}

/// 轮询一次：返回所有新消息（包括主人自己发的）。
/// 某个会话读失败但别的会话有结果时仍返回 Ok；全无结果且有错误才返回 Err。
pub fn poll_once(lark: &dyn AvatarLark, store: &AvatarStore, default_cursor_ms: i64) -> Result<Vec<RawMsg>, String> {
    let r = poll_inner(lark, store, default_cursor_ms, None, None)?;
    match r.error {
        Some(e) if r.msgs.is_empty() => Err(e),
        _ => Ok(r.msgs),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 后台轮询循环；`stop` 变为 true（或发送端关闭）即退出，睡眠中也能被打断。
pub async fn run_poller(
    lark: Arc<dyn AvatarLark>,
    store: Arc<AvatarStore>,
    mut stop: watch::Receiver<bool>,
    on_msgs: impl Fn(Vec<RawMsg>) + Send + 'static,
    on_error: impl Fn(Option<String>) + Send + 'static,
) {
    let mut failures: u32 = 0;
    let mut last_activity: Option<i64> = None;
    let mut owner: Option<String> = None;
    let mut seen: Seen = HashMap::new();
    let started_ms = now_ms();
    loop {
        // 要求停止，或发送端已关闭，都立即退出。
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        let (l, s) = (lark.clone(), store.clone());
        let known_owner = owner.clone();
        let task = tokio::task::spawn_blocking(move || {
            let mut owner_err = None;
            let owner = match known_owner {
                Some(o) => Some(o),
                None => match l.owner() {
                    Ok(u) => Some(u.union_id),
                    Err(e) => {
                        owner_err = Some(format!("拿不到你的飞书身份：{e}"));
                        None
                    }
                },
            };
            let r = poll_inner(l.as_ref(), s.as_ref(), started_ms, owner.as_deref(), Some(&mut seen));
            (r, owner, owner_err, seen)
        });
        let (result, o, owner_err, back) = match task.await {
            Ok(v) => v,
            Err(e) => {
                // 轮询线程崩溃：seen 丢失无妨（库里 msg_id 唯一约束兜底），重新开始。
                failures += 1;
                on_error(Some(format!("轮询异常：{e}")));
                seen = HashMap::new();
                if !sleep_or_stop(&mut stop, next_interval_ms(now_ms(), last_activity, failures)).await {
                    return;
                }
                continue;
            }
        };
        owner = o;
        seen = back;
        match result {
            Ok(r) => {
                if let Some(t) = r.latest_activity_ms {
                    last_activity = last_activity.max(Some(t));
                }
                if !r.msgs.is_empty() {
                    on_msgs(r.msgs);
                }
                // 只有所有会话都失败才退避；部分失败只提示。
                failures = if r.all_failed { failures + 1 } else { 0 };
                match r.error.or(owner_err) {
                    Some(e) => on_error(Some(e)),
                    None => on_error(None),
                }
            }
            Err(e) => {
                failures += 1;
                on_error(Some(e));
            }
        }
        if !sleep_or_stop(&mut stop, next_interval_ms(now_ms(), last_activity, failures)).await {
            return;
        }
    }
}

/// 睡眠 ms 毫秒；期间被要求停止返回 false。
async fn sleep_or_stop(stop: &mut watch::Receiver<bool>, ms: i64) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms.max(0) as u64)) => true,
        r = stop.changed() => match r {
            Ok(()) => !*stop.borrow(),
            Err(_) => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::lark::P2pChat;
    use crate::feishu::lark_cli::UserIds;
    use std::sync::Mutex;

    struct Fake {
        chats: Vec<P2pChat>,
        msgs: Mutex<Vec<RawMsg>>,
    }

    impl AvatarLark for Fake {
        fn owner(&self) -> Result<UserIds, String> {
            Err("未实现".into())
        }
        fn scopes_ok(&self) -> Result<Vec<String>, String> {
            Err("未实现".into())
        }
        fn p2p_chats(&self, _limit: u32) -> Result<Vec<P2pChat>, String> {
            Ok(self.chats.clone())
        }
        fn messages_since(&self, chat_id: &str, _n: &str, _t: &str, start_ms: i64) -> Result<Vec<RawMsg>, String> {
            Ok(self.msgs.lock().unwrap().iter().filter(|m| m.chat_id == chat_id && m.create_ms > start_ms).cloned().collect())
        }
        fn context(&self, _c: &str, _n: &str, _t: &str, _k: u32) -> Result<Vec<RawMsg>, String> {
            Err("未实现".into())
        }
        fn send(&self, _c: &str, _t: &str, _i: &str) -> Result<String, String> {
            Err("未实现".into())
        }
        fn reply(&self, _m: &str, _t: &str, _i: &str) -> Result<String, String> {
            Err("未实现".into())
        }
        fn message_text(&self, _m: &str) -> Result<String, String> {
            Err("未实现".into())
        }
        fn message_sender_union(&self, _m: &str) -> Result<Option<String>, String> {
            Err("未实现".into())
        }
    }

    fn chat(id: &str, bot: bool) -> P2pChat {
        P2pChat { chat_id: id.into(), name: id.into(), peer_is_bot: bot }
    }

    fn msg(id: &str, chat: &str, ms: i64, sender: &str) -> RawMsg {
        RawMsg {
            msg_id: id.into(),
            chat_id: chat.into(),
            chat_name: chat.into(),
            chat_type: "p2p".into(),
            sender_union_id: sender.into(),
            sender_name: sender.into(),
            text: "hi".into(),
            create_ms: ms,
            parent_id: None,
            mention_union_ids: vec![],
            mentions_avatar_bot: false,
            sender_is_bot: false,
        }
    }

    fn store() -> (tempfile::TempDir, AvatarStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = AvatarStore::open(dir.path().join("avatar.db")).unwrap();
        (dir, s)
    }

    #[test]
    fn first_poll_sets_cursor_without_backfill() {
        let (_d, s) = store();
        let lark = Fake { chats: vec![chat("c1", false)], msgs: Mutex::new(vec![msg("m0", "c1", 500, "on_a")]) };
        let out = poll_once(&lark, &s, 1000).unwrap();
        assert!(out.is_empty(), "启动前的旧消息不返回");
        assert_eq!(s.cursor("c1").unwrap(), Some(1000));
        // 启动后才出现的新会话：启动后的第一条要返回
        let (_d2, s2) = store();
        lark.msgs.lock().unwrap().push(msg("m1", "c1", 1500, "on_a"));
        let out = poll_once(&lark, &s2, 1000).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].msg_id, "m1");
        assert_eq!(s2.cursor("c1").unwrap(), Some(1500));
    }

    #[test]
    fn second_poll_returns_new_and_advances() {
        let (_d, s) = store();
        let lark = Fake { chats: vec![chat("c1", false)], msgs: Mutex::new(vec![]) };
        poll_once(&lark, &s, 1000).unwrap();
        lark.msgs.lock().unwrap().extend([msg("m1", "c1", 1500, "on_a"), msg("m2", "c1", 1800, "on_owner")]);
        let out = poll_once(&lark, &s, 2000).unwrap();
        assert_eq!(out.len(), 2, "主人自己发的也要返回");
        assert_eq!(s.cursor("c1").unwrap(), Some(1800));
        assert!(poll_once(&lark, &s, 3000).unwrap().is_empty());
    }

    #[test]
    fn skips_bot_peers() {
        let (_d, s) = store();
        let lark = Fake { chats: vec![chat("bot1", true), chat("c1", false)], msgs: Mutex::new(vec![]) };
        poll_once(&lark, &s, 1000).unwrap();
        assert_eq!(s.cursor("bot1").unwrap(), None);
        assert_eq!(s.cursor("c1").unwrap(), Some(1000));
    }

    #[test]
    fn same_ms_message_not_lost_and_not_duplicated() {
        let (_d, s) = store();
        let lark = Fake { chats: vec![chat("c1", false)], msgs: Mutex::new(vec![]) };
        let mut seen = Seen::new();
        poll_inner(&lark, &s, 1000, Some("on_owner"), Some(&mut seen)).unwrap();
        lark.msgs.lock().unwrap().push(msg("m1", "c1", 1500, "on_a"));
        let r = poll_inner(&lark, &s, 2000, Some("on_owner"), Some(&mut seen)).unwrap();
        assert_eq!(r.msgs.len(), 1);
        assert_eq!(r.latest_activity_ms, Some(1500));
        // 同一毫秒又来一条：只返回新的那条
        lark.msgs.lock().unwrap().push(msg("m2", "c1", 1500, "on_owner"));
        let r = poll_inner(&lark, &s, 3000, Some("on_owner"), Some(&mut seen)).unwrap();
        assert_eq!(r.msgs.iter().map(|m| m.msg_id.as_str()).collect::<Vec<_>>(), vec!["m2"]);
        assert_eq!(r.latest_activity_ms, None, "主人自己的消息不算活动");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_interrupts_sleep() {
        let (tx, mut rx) = watch::channel(false);
        let h = tokio::spawn(async move { sleep_or_stop(&mut rx, 600_000).await });
        tx.send(true).unwrap();
        let r = tokio::time::timeout(Duration::from_secs(5), h).await.expect("应被打断").unwrap();
        assert!(!r, "被 stop 打断应返回 false");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sender_dropped_stops_sleep() {
        let (tx, mut rx) = watch::channel(false);
        drop(tx);
        let r = tokio::time::timeout(Duration::from_secs(5), sleep_or_stop(&mut rx, 600_000)).await.expect("应立即返回");
        assert!(!r);
    }

    #[test]
    fn interval_active_is_15s() {
        assert_eq!(next_interval_ms(100_000, Some(50_000), 0), 15_000);
    }

    #[test]
    fn interval_idle_is_120s() {
        assert_eq!(next_interval_ms(1_000_000, Some(50_000), 0), 120_000);
        assert_eq!(next_interval_ms(1_000_000, None, 0), 120_000);
    }

    #[test]
    fn interval_backoff_caps_at_600() {
        assert_eq!(next_interval_ms(0, None, 1), 30_000);
        assert_eq!(next_interval_ms(0, None, 10), 600_000);
    }
}
