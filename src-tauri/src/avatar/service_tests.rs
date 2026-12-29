//! 分身服务测试：假 lark、假传输层、假 Agent（runner 的 fake_agent 脚本回放生成的夹具）。

use super::*;
use crate::agent::{AgentEngine, claude::Claude};
use crate::avatar::service_prep::{avatar_bot, avatar_group, incoming_to_raw, trigger_text};
use crate::platform::paths;
use crate::store::avatar_config::AVATAR_BOT_ID;
use crate::store::config::Bot;
use serde_json::{Value, json};
use crate::avatar::lark::P2pChat;
use crate::feishu::lark_cli::UserIds;
use crate::runner::fake_agent::{self, Mode};
use crate::store::config::Engine;
use crate::store::runs::RunStore;
use crate::test_support::{TestHome, test_home};
use crate::workspace::Interpreters;
use futures_util::future::BoxFuture;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

const NOW: i64 = 1_800_000_000_000;
const OWNER: &str = "on_owner";

// ---------- 假 lark ----------

#[derive(Default)]
struct FakeLark {
    /// p2p_chats 返回的错误。
    p2p_err: Option<String>,
    /// messages_since 的数据源（「批次之后」的消息）。
    later: Mutex<Vec<RawMsg>>,
    /// 回读时只返回前两个字（模拟截断）。
    truncate_readback: AtomicBool,
    /// (方式 send/reply, 目标, 正文, 幂等键)
    sent: Mutex<Vec<(String, String, String, String)>>,
    texts: Mutex<HashMap<String, String>>,
    calls: AtomicUsize,
    /// 取上下文时（已登记、AI 还没跑）执行的钩子，用来模拟处理途中改配置。
    on_context: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// owner() 前几次返回错误（模拟开机时网络还没好）。
    owner_fails: AtomicUsize,
    owner_calls: AtomicUsize,
}

impl FakeLark {
    fn hit(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    fn record(&self, how: &str, target: &str, text: &str, idem: &str) -> String {
        let mut sent = self.sent.lock().unwrap();
        sent.push((how.into(), target.into(), text.into(), idem.into()));
        let id = format!("om_sent_{}", sent.len());
        self.texts.lock().unwrap().insert(id.clone(), text.to_string());
        id
    }

    fn sent(&self) -> Vec<(String, String, String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

impl AvatarLark for FakeLark {
    fn owner(&self) -> Result<UserIds, String> {
        self.hit();
        self.owner_calls.fetch_add(1, Ordering::SeqCst);
        if self.owner_fails.load(Ordering::SeqCst) > 0 {
            self.owner_fails.fetch_sub(1, Ordering::SeqCst);
            return Err("网络不通".into());
        }
        Ok(UserIds { open_id: "ou_owner".into(), union_id: OWNER.into() })
    }
    fn scopes_ok(&self) -> Result<Vec<String>, String> {
        self.hit();
        Ok(vec![])
    }
    fn p2p_chats(&self, _limit: u32) -> Result<Vec<P2pChat>, String> {
        self.hit();
        match &self.p2p_err {
            Some(e) => Err(e.clone()),
            None => Ok(vec![]),
        }
    }
    fn messages_since(&self, chat_id: &str, _n: &str, _t: &str, start_ms: i64) -> Result<Vec<RawMsg>, String> {
        self.hit();
        Ok(self
            .later
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.chat_id == chat_id && m.create_ms > start_ms)
            .cloned()
            .collect())
    }
    fn context(&self, _c: &str, _n: &str, _t: &str, _k: u32) -> Result<Vec<RawMsg>, String> {
        self.hit();
        if let Some(f) = self.on_context.lock().unwrap().as_ref() {
            f();
        }
        Ok(vec![])
    }
    fn send(&self, chat_id: &str, text: &str, idem: &str) -> Result<String, String> {
        self.hit();
        Ok(self.record("send", chat_id, text, idem))
    }
    fn reply(&self, msg_id: &str, text: &str, idem: &str) -> Result<String, String> {
        self.hit();
        Ok(self.record("reply", msg_id, text, idem))
    }
    fn message_text(&self, msg_id: &str) -> Result<String, String> {
        self.hit();
        let t = self.texts.lock().unwrap().get(msg_id).cloned().ok_or_else(|| "没有这条消息".to_string())?;
        if self.truncate_readback.load(Ordering::SeqCst) {
            return Ok(t.chars().take(2).collect());
        }
        Ok(t)
    }
    fn message_sender_union(&self, _msg_id: &str) -> Result<Option<String>, String> {
        self.hit();
        Ok(None)
    }
}

// ---------- 假 Gitee PR 接口 ----------

struct FakePr {
    token: Mutex<Option<String>>,
    open: AtomicBool,
    head: Mutex<String>,
    /// 按 PR 编号单独指定最新提交（没指定的用 head）
    heads: Mutex<std::collections::HashMap<u64, String>>,
    merge_err: Mutex<Option<String>>,
    /// 合并调用次数
    merges: AtomicUsize,
}

impl Default for FakePr {
    fn default() -> Self {
        FakePr {
            token: Mutex::new(Some("tok".into())),
            open: AtomicBool::new(true),
            head: Mutex::new("abc123".into()),
            heads: Mutex::new(Default::default()),
            merge_err: Mutex::new(None),
            merges: AtomicUsize::new(0),
        }
    }
}

impl crate::avatar::pr_merge::PrApi for FakePr {
    fn info(&self, pr: crate::dispatcher::pr_link::PrRef, _token: String) -> BoxFuture<'static, Result<crate::avatar::pr_merge::PrInfo, String>> {
        let head = self.heads.lock().unwrap().get(&pr.number).cloned().unwrap_or_else(|| self.head.lock().unwrap().clone());
        let info = crate::avatar::pr_merge::PrInfo { open: self.open.load(Ordering::SeqCst), head_sha: head };
        Box::pin(async move { Ok(info) })
    }
    fn merge(&self, _pr: crate::dispatcher::pr_link::PrRef, _token: String) -> BoxFuture<'static, Result<(), String>> {
        self.merges.fetch_add(1, Ordering::SeqCst);
        let r = match self.merge_err.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        };
        Box::pin(async move { r })
    }
    fn token(&self, _env: &str) -> Option<String> {
        self.token.lock().unwrap().clone()
    }
}

// ---------- 假传输层：只报一次已连接，然后等停止 ----------

/// 带一个「正在运行的长连接数」计数。
struct IdleTransport(Arc<AtomicUsize>);

impl Transport for IdleTransport {
    fn run(&self, mut stop: watch::Receiver<bool>, _on_message: MessageHandler, _on_card: crate::supervisor::CardHandler, on_status: StatusHandler) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            on_status(Status::Connected);
            let _ = stop.wait_for(|s| *s).await;
            self.0.fetch_sub(1, Ordering::SeqCst);
        })
    }
    fn reply<'a>(&'a self, _m: &'a str, _t: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err("不支持".to_string()) })
    }
    fn add_working_reaction<'a>(&'a self, _m: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
    fn remove_working_reaction<'a>(&'a self, _m: &'a str, _r: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

#[derive(Default)]
struct Rec {
    items: Mutex<Vec<AvatarItem>>,
    statuses: Mutex<Vec<AvatarStatus>>,
}

impl AvatarEvents for Rec {
    fn item(&self, item: &AvatarItem) {
        self.items.lock().unwrap().push(item.clone());
    }
    fn status(&self, status: &AvatarStatus) {
        self.statuses.lock().unwrap().push(status.clone());
    }
}

// ---------- 环境 ----------

struct Env {
    _home: TestHome,
    _dir: tempfile::TempDir,
    svc: AvatarService,
    lark: Arc<FakeLark>,
    runs: Arc<RunStore>,
    factory_calls: Arc<AtomicUsize>,
    cfg: AppConfig,
    /// 正在运行的长连接数。
    live: Arc<AtomicUsize>,
    /// 服务时钟，测试里可拨。
    now: Arc<AtomicI64>,
    pr: Arc<FakePr>,
}

/// 生成 Claude stream-json 夹具：init（带 session）+ result（最终文本）。
fn write_fixture(dir: &std::path::Path, final_text: &str) -> PathBuf {
    let init = json!({"type": "system", "subtype": "init", "session_id": "sess-avatar-1"});
    let result = json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": final_text, "session_id": "sess-avatar-1"
    });
    let p = dir.join("avatar-run.jsonl");
    std::fs::write(&p, format!("{init}\n{result}\n")).unwrap();
    p
}

fn ai_output(category: &str, confidence: f32, reply: &str) -> String {
    let block = json!({
        "category": category, "confidence": confidence,
        "conclusion": "看了一下", "reply": reply, "writes": []
    });
    format!("处理完了\n```json\n{block}\n```")
}

fn avatar_cfg(mode: AvatarMode) -> AppConfig {
    let mut av = AvatarConfig::new(Bot::new_default("avatar", "分身", "cli_x"), String::new());
    // 不装技能，准备工作区更快
    av.bot.skills = vec![];
    av.mode = mode;
    AppConfig { avatar: Some(av), ..AppConfig::default() }
}

fn env_with(final_text: &str, lark: FakeLark, mode: AvatarMode) -> Env {
    let home = test_home();
    let dir = tempfile::tempdir().unwrap();
    let fixture = write_fixture(dir.path(), final_text);
    let program = fake_agent::make(dir.path(), Mode::Replay { fixture: &fixture, code: 0 });
    let runs = Arc::new(RunStore::open(paths::config_dir().join("runs.db")).unwrap());
    let mut engines: HashMap<Engine, Arc<dyn AgentEngine>> = HashMap::new();
    engines.insert(Engine::Claude, Arc::new(Claude));
    let runner = Arc::new(RunnerDeps {
        store: runs.clone(),
        engines,
        locate: Arc::new(move |_| Some(program.clone())),
        interpreters: Interpreters { python: "python".into(), node: "node".into() },
    });
    let lark = Arc::new(lark);
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let fc = factory_calls.clone();
    let live = Arc::new(AtomicUsize::new(0));
    let lv = live.clone();
    let transport: TransportFactory = Arc::new(move |_bot: &Bot| {
        fc.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(IdleTransport(lv.clone())) as Arc<dyn Transport>)
    });
    let now = Arc::new(AtomicI64::new(NOW));
    let clock_now = now.clone();
    let store = Arc::new(AvatarStore::open(dir.path().join("avatar.db")).unwrap());
    let pr = Arc::new(FakePr::default());
    let svc = AvatarService::new(AvatarDeps {
        store,
        runner,
        lark: lark.clone(),
        transport,
        events: Arc::new(Rec::default()),
        clock: Arc::new(move || clock_now.load(Ordering::SeqCst)),
        pr_api: pr.clone(),
    });
    let cfg = avatar_cfg(mode);
    Env { _home: home, _dir: dir, svc, lark, runs, factory_calls, cfg, live, now, pr }
}

fn env(final_text: &str) -> Env {
    env_with(final_text, FakeLark::default(), AvatarMode::Assist)
}

/// 不起后台任务，直接把配置和主人身份放进服务，供 process_batch 测试用。
fn prime(e: &Env) {
    *lock(&e.svc.inner.cfg) = Some(Arc::new(e.cfg.clone()));
    *lock(&e.svc.inner.owner) = OWNER.to_string();
}

fn p2p_msg(id: &str, sender: &str, ms: i64, text: &str) -> RawMsg {
    RawMsg {
        msg_id: id.into(),
        chat_id: "oc_p2p_1".into(),
        chat_name: "张三".into(),
        chat_type: "p2p".into(),
        sender_union_id: sender.into(),
        sender_name: "张三".into(),
        text: text.into(),
        create_ms: ms,
        parent_id: None,
        mention_union_ids: vec![],
        mentions_avatar_bot: false,
        sender_is_bot: false,
    }
}

async fn process(e: &Env, batch: Vec<RawMsg>) -> Option<AvatarItem> {
    e.svc.inner.process_batch(batch, CancellationToken::new()).await
}

fn ask() -> Vec<RawMsg> {
    vec![p2p_msg("om_1", "on_zhang", NOW - 25_000, "那个功能做到哪了")]
}

async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..500 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等待超时：{what}");
}

// ---------- 用例 ----------

#[tokio::test]
async fn assist_auto_category_sends_and_reads_back() {
    let e = env(&ai_output("prog", 0.95, "在弄了，下午给你"));
    prime(&e);
    let item = process(&e, ask()).await.expect("应生成事项");
    assert_eq!(item.status, ItemStatus::AutoSent, "原因：{}", item.reason);
    assert_eq!(item.category.as_deref(), Some("prog"));
    assert_eq!(item.draft, "在弄了，下午给你");
    assert_eq!(item.final_text, "在弄了，下午给你");
    let sent = e.lark.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "send", "私聊用 send");
    assert_eq!(sent[0].1, "oc_p2p_1");
    assert_eq!(sent[0].3, item.id, "幂等键为事项 id");
    assert_eq!(item.sent_msg_id.as_deref(), Some("om_sent_1"));
    // 落库的和返回的一致，并且关联了运行记录
    let db = e.svc.inner.deps.store.get_item(&item.id).unwrap().unwrap();
    assert_eq!(db.status, ItemStatus::AutoSent);
    assert!(db.run_id.is_some());
    // 写了分身输入文件
    let input = paths::workspaces_dir().join("avatar/avatar-p2p_1/.beetle/avatar-input.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(v["messages"][0]["text"], "那个功能做到哪了");
    assert!(v["categories"].is_array());
    // 会话续用：记住了 session
    assert_eq!(lock(&e.svc.inner.sessions).get("oc_p2p_1").map(String::as_str), Some("sess-avatar-1"));
}

#[tokio::test]
async fn assist_confirm_category_goes_pending() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "「问 bug / 查问题」设的是要确认");
    assert!(e.lark.sent().is_empty(), "要确认的不发送");
}

#[tokio::test]
async fn readback_mismatch_marks_send_error() {
    let lark = FakeLark::default();
    lark.truncate_readback.store(true, Ordering::SeqCst);
    let e = env_with(&ai_output("prog", 0.95, "在弄了，下午给你"), lark, AvatarMode::Assist);
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::SendError);
    assert_eq!(item.reason, "回读内容不一致");
    assert_eq!(item.sent_msg_id.as_deref(), Some("om_sent_1"));
}

#[tokio::test]
async fn duplicate_msg_processed_once() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    assert!(process(&e, ask()).await.is_some());
    assert!(process(&e, ask()).await.is_none(), "同一条消息第二次不处理");
    let runs = e.runs.list_runs(Some(AVATAR_BOT_ID), 10).unwrap();
    assert_eq!(runs.len(), 1, "只跑一次 AI");
}

#[tokio::test]
async fn owner_already_replied_skips_send() {
    let lark = FakeLark::default();
    lark.later.lock().unwrap().push(p2p_msg("om_owner", OWNER, NOW - 5_000, "下午好"));
    let e = env_with(&ai_output("prog", 0.95, "在弄了"), lark, AvatarMode::Assist);
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::SelfReplied);
    assert!(e.lark.sent().is_empty());
}

#[tokio::test]
async fn manual_send_marks_edited() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    let sent = e.svc.send_item(&item.id, "我看下，十分钟后回你").await.unwrap();
    assert_eq!(sent.status, ItemStatus::Sent);
    assert!(sent.edited);
    assert_eq!(sent.final_text, "我看下，十分钟后回你");
    assert!(sent.sent_msg_id.is_some());
    let s = e.lark.sent();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].2, "我看下，十分钟后回你");
    // 已发送的不能再发
    assert!(e.svc.send_item(&item.id, "再发一次").await.is_err());
}

#[tokio::test]
async fn poll_error_sets_status() {
    let lark = FakeLark { p2p_err: Some("未登录".into()), ..FakeLark::default() };
    let e = env_with("", lark, AvatarMode::Assist);
    e.svc.start(&e.cfg).unwrap();
    until("poll_error 写进状态", || e.svc.status().poll_error.as_deref() == Some("未登录")).await;
    let st = e.svc.status();
    assert!(st.running);
    assert_eq!(st.mode, AvatarMode::Assist);
    assert_eq!(e.factory_calls.load(Ordering::SeqCst), 1);
    e.svc.stop();
    assert!(!e.svc.status().running);
}

#[tokio::test]
async fn off_mode_starts_nothing() {
    let e = env_with("", FakeLark::default(), AvatarMode::Off);
    e.svc.start(&e.cfg).unwrap();
    // 没有分身配置也一样
    e.svc.start(&AppConfig::default()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(e.factory_calls.load(Ordering::SeqCst), 0, "不建长连接");
    assert_eq!(e.lark.calls.load(Ordering::SeqCst), 0, "不调 lark");
    assert!(!e.svc.status().running);
    assert!(lock(&e.svc.inner.run).is_none());
}

// ---------- 审查修复（Fix round 1） ----------

fn owner_msg(id: &str, ms: i64, text: &str) -> RawMsg {
    p2p_msg(id, OWNER, ms, text)
}

/// I1：分身自己发出的消息（按正文或 msg_id 认出）不会把同会话其它待确认事项标成「你自己回了」。
#[tokio::test]
async fn own_sent_message_does_not_mark_other_pending_self_replied() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    let a = process(&e, ask()).await.unwrap();
    let b = process(&e, vec![p2p_msg("om_2", "on_zhang", NOW - 20_000, "还有个报错")]).await.unwrap();
    assert_eq!((a.status, b.status), (ItemStatus::Pending, ItemStatus::Pending));

    e.svc.send_item(&a.id, "我看下").await.unwrap();
    // 轮询读到自己刚发的那条：msg_id 还没对上，靠正文认出来
    e.svc.inner.on_incoming(vec![owner_msg("om_poll_1", NOW, "我看下")]);
    assert_eq!(e.svc.inner.deps.store.get_item(&b.id).unwrap().unwrap().status, ItemStatus::Pending);

    // 重启后内存清空：按库里的 sent_msg_id 认出来
    lock(&e.svc.inner.outgoing).clear();
    lock(&e.svc.inner.sent_ids).clear();
    e.svc.inner.on_incoming(vec![owner_msg("om_sent_1", NOW, "飞书里显示的正文")]);
    assert_eq!(e.svc.inner.deps.store.get_item(&b.id).unwrap().unwrap().status, ItemStatus::Pending);

    // 主人真的自己说了话：转成「你自己回了」
    e.svc.inner.on_incoming(vec![owner_msg("om_real", NOW + 1, "我自己回一句")]);
    assert_eq!(e.svc.inner.deps.store.get_item(&b.id).unwrap().unwrap().status, ItemStatus::SelfReplied);
}

/// 发送期间（还没拿到 msg_id）轮询读到正文相同的消息，也算自己发的。
#[tokio::test]
async fn outgoing_text_registered_before_send() {
    let e = env("");
    prime(&e);
    e.svc.inner.begin_send("oc_p2p_1", "  在弄了  ");
    assert!(e.svc.inner.is_own(&owner_msg("om_x", NOW, "在弄了")));
    assert!(!e.svc.inner.is_own(&owner_msg("om_y", NOW, "别的话")));
    assert!(!e.svc.inner.is_own(&RawMsg { chat_id: "oc_other".into(), ..owner_msg("om_z", NOW, "在弄了") }));
}

/// 正文识别只在发出后 2 分钟内有效：过期后主人手打的同样一句算主人回复；msg_id 命中不受时间限制。
#[tokio::test]
async fn outgoing_text_expires_two_minutes_after_send() {
    let e = env(&ai_output("bug", 0.95, "好的"));
    prime(&e);
    let a = process(&e, ask()).await.unwrap();
    let b = process(&e, vec![p2p_msg("om_2", "on_zhang", NOW - 20_000, "还有个报错")]).await.unwrap();
    assert_eq!((a.status, b.status), (ItemStatus::Pending, ItemStatus::Pending));
    e.svc.send_item(&a.id, "好的").await.unwrap();

    // 2 分钟内：正文相同认作自己发的
    e.now.store(NOW + 60_000, Ordering::SeqCst);
    assert!(e.svc.inner.is_own(&owner_msg("om_poll", NOW + 60_000, "好的")));

    // 超过 2 分钟：主人手打的「好的」算主人回复
    let later = NOW + OUTGOING_TTL_MS + 1;
    e.now.store(later, Ordering::SeqCst);
    assert!(!e.svc.inner.is_own(&owner_msg("om_typed", later, "好的")));
    assert!(lock(&e.svc.inner.outgoing).get("oc_p2p_1").is_none(), "过期的正文被删掉");
    // msg_id 命中不受时间限制
    assert!(e.svc.inner.is_own(&owner_msg("om_sent_1", later, "随便")));
    e.svc.inner.on_incoming(vec![owner_msg("om_typed", later, "好的")]);
    assert_eq!(e.svc.inner.deps.store.get_item(&b.id).unwrap().unwrap().status, ItemStatus::SelfReplied);
}

/// 发送中（还没发完）的正文不过期。
#[tokio::test]
async fn outgoing_while_sending_never_expires() {
    let e = env("");
    prime(&e);
    e.svc.inner.begin_send("oc_p2p_1", "在弄了");
    e.now.store(NOW + 10 * OUTGOING_TTL_MS, Ordering::SeqCst);
    assert!(e.svc.inner.is_own(&owner_msg("om_x", NOW, "在弄了")));
    e.svc.inner.finish_send("oc_p2p_1", "在弄了");
    e.now.store(NOW + 11 * OUTGOING_TTL_MS + 1, Ordering::SeqCst);
    assert!(!e.svc.inner.is_own(&owner_msg("om_y", NOW, "在弄了")));
}

/// 发送前被拦下的原因：关闭时「分身已关闭」，否则「分身重启中，未发送」。
#[tokio::test]
async fn blocked_reason_depends_on_mode() {
    let e = env("");
    prime(&e);
    assert_eq!(e.svc.inner.blocked_reason(), "分身重启中，未发送");
    *lock(&e.svc.inner.cfg) = Some(Arc::new(avatar_cfg(AvatarMode::Off)));
    assert_eq!(e.svc.inner.blocked_reason(), "分身已关闭");
    *lock(&e.svc.inner.cfg) = None;
    assert_eq!(e.svc.inner.blocked_reason(), "分身已关闭");
}

/// 两个线程并发 restart：最后只有一套在跑，旧的长连接都停掉了。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_restart_leaves_one_running() {
    let e = env("");
    const N: usize = 20;
    let rt = tokio::runtime::Handle::current();
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let (svc, cfg, rt) = (e.svc.clone(), e.cfg.clone(), rt.clone());
            std::thread::spawn(move || {
                let _g = rt.enter();
                for _ in 0..N {
                    svc.restart(&cfg).unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(e.factory_calls.load(Ordering::SeqCst), 2 * N);
    let live = e.live.clone();
    until("最后一套连上", || live.load(Ordering::SeqCst) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(e.live.load(Ordering::SeqCst), 1, "只有一套长连接在跑");
    assert!(lock(&e.svc.inner.run).is_some());
    assert!(e.svc.status().running);
    e.svc.stop();
    let live = e.live.clone();
    until("全部停掉", || live.load(Ordering::SeqCst) == 0).await;
}

/// I3：同一批里重复的消息（长连接和轮询各送一次）按 msg_id 去重后正常处理。
#[tokio::test]
async fn duplicate_msg_inside_batch_is_deduped() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    let m = ask().remove(0);
    let item = process(&e, vec![m.clone(), m]).await.expect("去重后应正常登记");
    assert_eq!(item.msg_text, "那个功能做到哪了");
    assert_eq!(e.svc.inner.deps.store.msg_ids_of(&item.id).unwrap(), vec!["om_1".to_string()]);
}

/// I4：AI 跑的时候分身被改成关闭：不发，转待确认。
#[tokio::test]
async fn turned_off_during_run_goes_pending() {
    let e = env(&ai_output("prog", 0.95, "在弄了"));
    prime(&e);
    let inner = e.svc.inner.clone();
    *e.lark.on_context.lock().unwrap() = Some(Box::new(move || {
        *lock(&inner.cfg) = Some(Arc::new(avatar_cfg(AvatarMode::Off)));
    }));
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "分身已关闭");
    assert!(e.lark.sent().is_empty());
    // 钩子持有 inner，测试结束前拆掉，免得循环引用
    *e.lark.on_context.lock().unwrap() = None;
}

/// I4：服务已停止（取消）时也不发。
#[tokio::test]
async fn cancelled_blocks_sending() {
    let e = env("");
    prime(&e);
    let c = CancellationToken::new();
    assert!(e.svc.inner.sending_allowed(&c));
    c.cancel();
    assert!(!e.svc.inner.sending_allowed(&c));
}

/// I5：连点两次只发一次。
#[tokio::test]
async fn double_click_sends_once() {
    let e = env(&ai_output("bug", 0.95, "我看下"));
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    let (r1, r2) = tokio::join!(e.svc.send_item(&item.id, "我看下"), e.svc.send_item(&item.id, "我看下"));
    assert_eq!([r1.is_ok(), r2.is_ok()].iter().filter(|ok| **ok).count(), 1, "只有一次成功：{r1:?} / {r2:?}");
    assert_eq!(e.lark.sent().len(), 1);
    assert!(lock(&e.svc.inner.sending).is_empty(), "保存后移除发送中标记");
}

/// I5：已发出但回读不一致的，不许直接重发。
#[tokio::test]
async fn send_error_with_sent_id_refuses_resend() {
    let lark = FakeLark::default();
    lark.truncate_readback.store(true, Ordering::SeqCst);
    let e = env_with(&ai_output("prog", 0.95, "在弄了，下午给你"), lark, AvatarMode::Assist);
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::SendError);
    assert!(item.sent_msg_id.is_some());
    let err = e.svc.send_item(&item.id, "在弄了，下午给你").await.unwrap_err();
    assert_eq!(err, "这条已经发出过（回读不一致），请到飞书核对后再处理");
    assert_eq!(e.lark.sent().len(), 1, "没有重发");
}

/// I2：群里主人回复了事项里较早的一条消息，也算自己回了。
#[tokio::test]
async fn group_reply_to_any_item_msg_marks_self_replied() {
    let e = env("");
    prime(&e);
    let item = AvatarItem {
        id: "it_g".into(),
        chat_id: "oc_g".into(),
        chat_type: "group".into(),
        sender_union_id: "on_zhang".into(),
        status: ItemStatus::Pending,
        received_at: NOW - 10_000,
        root_msg_id: "om_g2".into(),
        ..Default::default()
    };
    let store = &e.svc.inner.deps.store;
    assert!(store.insert_item(&item, &["om_g1".to_string(), "om_g2".to_string()]).unwrap());
    let reply = RawMsg {
        chat_id: "oc_g".into(),
        chat_type: "group".into(),
        parent_id: Some("om_g1".into()),
        ..owner_msg("om_o", NOW, "这个我来")
    };
    e.svc.inner.on_incoming(vec![reply]);
    assert_eq!(store.get_item("it_g").unwrap().unwrap().status, ItemStatus::SelfReplied);
}

/// M1：第一次启动时把上次遗留的「处理中」标成失败；M3：关闭模式启动会先停掉。
#[tokio::test]
async fn start_fails_leftover_processing_and_off_stops() {
    let e = env("");
    let left = AvatarItem { id: "left".into(), chat_id: "oc_x".into(), status: ItemStatus::Processing, ..Default::default() };
    let store = e.svc.inner.deps.store.clone();
    assert!(store.insert_item(&left, &["om_left".to_string()]).unwrap());
    e.svc.start(&e.cfg).unwrap();
    let got = store.get_item("left").unwrap().unwrap();
    assert_eq!(got.status, ItemStatus::Failed);
    assert_eq!(got.reason, "客户端退出，处理中断");
    assert!(lock(&e.svc.inner.run).is_some());
    e.svc.start(&avatar_cfg(AvatarMode::Off)).unwrap();
    assert!(lock(&e.svc.inner.run).is_none(), "关闭模式启动会停掉在跑的");
    assert!(!e.svc.status().running);
}

#[tokio::test]
async fn restart_to_off_reports_off_mode() {
    let mut e = env_with("", FakeLark::default(), AvatarMode::Assist);
    e.svc.start(&e.cfg).unwrap();
    assert_eq!(e.svc.status().mode, AvatarMode::Assist);
    e.cfg.avatar.as_mut().unwrap().mode = AvatarMode::Off;
    e.svc.restart(&e.cfg).unwrap();
    let st = e.svc.status();
    assert!(!st.running);
    assert_eq!(st.mode, AvatarMode::Off, "切到关闭后状态里的模式也要跟着变");
}

#[tokio::test]
async fn reload_config_only_when_running() {
    let mut e = env_with("", FakeLark::default(), AvatarMode::Assist);
    e.svc.reload_config(&e.cfg);
    assert!(lock(&e.svc.inner.cfg).is_none(), "没运行时不记配置");
    e.svc.start(&e.cfg).unwrap();
    e.cfg.avatar.as_mut().unwrap().min_confidence = 0.5;
    e.svc.reload_config(&e.cfg);
    let got = lock(&e.svc.inner.cfg).clone().unwrap();
    assert_eq!(got.avatar.as_ref().unwrap().min_confidence, 0.5);
    assert_eq!(e.factory_calls.load(Ordering::SeqCst), 1, "不重建长连接");
    e.svc.stop();
}

// ---------- 整体审查修复 ----------

/// 发送人 union_id 没换出来（还是 ou_）：不处理名单可能没拦住，不自动发。
#[tokio::test]
async fn unresolved_sender_never_auto_sends() {
    let e = env(&ai_output("prog", 0.95, "在弄了，下午给你"));
    prime(&e);
    let item = process(&e, vec![p2p_msg("om_1", "ou_zhang", NOW - 25_000, "那个功能做到哪了")]).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "发送人身份没查到，先等你确认");
    assert!(e.lark.sent().is_empty());
}

/// 回复里带出了注入的 Git 凭据：打码后存，转人工确认。
#[tokio::test]
async fn leaked_credential_masked_and_pending() {
    let path = std::env::var("PATH").unwrap();
    assert!(path.trim().len() >= 8);
    let mut e = env(&ai_output("prog", 0.95, &format!("token 是 {}", path.trim())));
    {
        let av = e.cfg.avatar.as_mut().unwrap();
        av.abilities.code_mr = true;
        av.abilities.git_credentials = vec![crate::store::avatar_config::GitCredential {
            platform: crate::store::avatar_config::GitPlatform::Gitee,
            host: "gitee.com".into(),
            source: crate::store::avatar_config::CredSource::Env("PATH".into()),
        }];
    }
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "回复里出现了凭据，已打码，等你确认");
    assert_eq!(item.draft, "token 是 ***");
    assert!(e.lark.sent().is_empty());
    let db = e.svc.inner.deps.store.get_item(&item.id).unwrap().unwrap();
    assert_eq!(db.draft, "token 是 ***", "落库的也是打码后的");
}

#[test]
fn mask_creds_replaces_long_values_only() {
    let mut t = "key=abcdefgh12 和 short".to_string();
    assert!(mask_creds(&mut t, &["abcdefgh12".into(), "short".into()]));
    assert_eq!(t, "key=*** 和 short", "短于 8 个字符的不检查");
    let mut t2 = "没有凭据".to_string();
    assert!(!mask_creds(&mut t2, &["abcdefgh12".into()]));
    assert_eq!(t2, "没有凭据");
}

/// 判定用此刻的配置：AI 跑的时候加了硬关键词，按新配置转人工。
#[tokio::test]
async fn decide_uses_latest_config() {
    let e = env(&ai_output("prog", 0.95, "在弄了，下午给你"));
    prime(&e);
    let inner = e.svc.inner.clone();
    *e.lark.on_context.lock().unwrap() = Some(Box::new(move || {
        let mut c = avatar_cfg(AvatarMode::Assist);
        c.avatar.as_mut().unwrap().hard_keywords.push("下午".into());
        *lock(&inner.cfg) = Some(Arc::new(c));
    }));
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "提到「下午」，一律等你确认");
    assert!(e.lark.sent().is_empty());
    *e.lark.on_context.lock().unwrap() = None;
}

/// 关闭模式启动也清理上次遗留的「处理中」。
#[tokio::test]
async fn off_mode_start_fails_leftover_processing() {
    let e = env_with("", FakeLark::default(), AvatarMode::Off);
    let left = AvatarItem { id: "left".into(), chat_id: "oc_x".into(), status: ItemStatus::Processing, ..Default::default() };
    let store = e.svc.inner.deps.store.clone();
    assert!(store.insert_item(&left, &["om_left".to_string()]).unwrap());
    e.svc.start(&e.cfg).unwrap();
    let got = store.get_item("left").unwrap().unwrap();
    assert_eq!(got.status, ItemStatus::Failed);
    assert_eq!(got.reason, "客户端退出，处理中断");
    assert!(lock(&e.svc.inner.run).is_none());
}

/// 拿主人身份失败两次后成功：后台重试，拿到后清掉错误、正常起长连接。
#[tokio::test]
async fn owner_identity_retried_until_success() {
    let lark = FakeLark::default();
    lark.owner_fails.store(2, Ordering::SeqCst);
    let mut e = env_with("", lark, AvatarMode::Assist);
    // 关掉私聊轮询：轮询器自己也会调一次 owner()
    e.cfg.avatar.as_mut().unwrap().watch_p2p = false;
    e.svc.inner.owner_retry_base_ms.store(1, Ordering::SeqCst);
    e.svc.start(&e.cfg).unwrap();
    until("拿到主人身份", || *lock(&e.svc.inner.owner) == OWNER).await;
    assert_eq!(e.lark.owner_calls.load(Ordering::SeqCst), 3);
    let live = e.live.clone();
    until("长连接起来", || live.load(Ordering::SeqCst) == 1).await;
    assert!(e.svc.status().running);
    assert!(!e.svc.status().poll_error.unwrap_or_default().contains("飞书身份"), "成功后清掉身份错误");
    e.svc.stop();
}

/// 重试等待中被停掉：不再重试。
#[tokio::test]
async fn owner_retry_stops_on_stop() {
    let lark = FakeLark::default();
    lark.owner_fails.store(1_000, Ordering::SeqCst);
    let e = env_with("", lark, AvatarMode::Assist);
    e.svc.inner.owner_retry_base_ms.store(60_000, Ordering::SeqCst);
    e.svc.start(&e.cfg).unwrap();
    until("显示重试提示", || e.svc.status().poll_error.unwrap_or_default().contains("60 秒后重试")).await;
    e.svc.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(e.lark.owner_calls.load(Ordering::SeqCst), 1);
    assert_eq!(e.live.load(Ordering::SeqCst), 0, "没起长连接");
}

#[test]
fn owner_retry_delay_doubles_and_caps() {
    let secs: Vec<u64> = (0..8).map(|a| owner_retry_delay(OWNER_RETRY_BASE_MS, a).as_secs()).collect();
    assert_eq!(secs, vec![15, 30, 60, 120, 240, 300, 300, 300]);
    assert_eq!(owner_retry_delay(OWNER_RETRY_BASE_MS, u32::MAX).as_secs(), 300);
}

// ---------- 纯函数 ----------

#[test]
fn avatar_bot_merges_skills_and_rules() {
    let mut av = AvatarConfig::new(Bot::new_default("x", "分身", "cli_x"), "my-skill".into());
    av.bot.skills = vec!["my-skill".into(), "db-query".into()];
    let bot = avatar_bot(&av);
    assert_eq!(bot.id, AVATAR_BOT_ID);
    assert_eq!(bot.template, "avatar");
    assert_eq!(bot.skills, vec!["my-skill".to_string(), "db-query".to_string()]);
    assert!(bot.extra_deny.iter().any(|r| r == "Bash(lark-cli im +messages-send:*)"));
    assert!(bot.allow_override.is_empty());
}

#[test]
fn group_slug_and_incoming_conversion() {
    let g = avatar_group("oc_abc123", "研发群");
    assert_eq!(g.slug, "avatar-abc123");
    let mut cfg = avatar_cfg(AvatarMode::Assist);
    let av = cfg.avatar.as_mut().unwrap();
    av.groups = vec![crate::store::avatar_config::AvatarGroup { chat_id: "oc_g".into(), name: "研发群".into() }];
    let m = IncomingMessage {
        message_id: "om_x".into(),
        chat_id: "oc_g".into(),
        sender_open_id: "ou_a".into(),
        sender_union_id: Some("on_a".into()),
        text: "看下".into(),
        is_group: true,
        mentions_bot: true,
        message_type: "text".into(),
        parent_id: None,
        root_id: None,
        create_time_ms: 0,
        mention_union_ids: vec!["on_bot".into()],
        from_bot: false,
        ..Default::default()
    };
    let raw = incoming_to_raw(m.clone(), av, NOW).unwrap();
    assert_eq!(raw.chat_name, "研发群");
    assert_eq!(raw.create_ms, NOW, "缺时间戳时用当前时间");
    assert!(raw.mentions_avatar_bot);
    assert!(!raw.sender_is_bot);
    // 只 @ 了机器人：不算找主人
    assert_eq!(relevant(&raw, OWNER, av, None), Err("not_for_owner"));
    let p2p = IncomingMessage { is_group: false, ..m };
    assert!(incoming_to_raw(p2p, av, NOW).is_none(), "私聊机器人不处理");
}

#[test]
fn trigger_text_prefixes_sender_and_time() {
    let b = vec![p2p_msg("a", "on_z", NOW, "第一句"), p2p_msg("b", "on_z", NOW + 1000, "第二句")];
    let t = trigger_text(&b, "张三");
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("张三 ") && lines[0].ends_with("：第一句"));
    assert!(lines[1].ends_with("：第二句"));
}

/// 通用打码已经改写过的回复（含 [REDACTED]）：不自动发。
#[tokio::test]
async fn redacted_reply_goes_pending() {
    let e = env(&ai_output("prog", 0.95, "token 是 abcd…[REDACTED]"));
    prime(&e);
    let item = process(&e, ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.reason, "回复里出现了凭据，已打码，等你确认");
    assert!(e.lark.sent().is_empty());
}

// ---------- PR 合并请求 ----------

const PR_URL: &str = "https://gitee.com/example/demo-service/pulls/84";

fn ai_pr(reply: &str) -> String {
    let block = json!({
        "category": "release", "confidence": 0.9, "conclusion": "请你合并 PR",
        "reply": reply, "writes": [], "pr_request": true
    });
    format!("```json\n{block}\n```")
}

fn pr_ask() -> Vec<RawMsg> {
    vec![p2p_msg("om_pr", "on_zhang", NOW - 25_000, &format!("[fix(erp): xx]({PR_URL}) 审核通过一下"))]
}

/// 存一份审查记录：审的是 `sha`，带 `high` 个未解决的高问题。
fn save_review(sha: &str, high: usize) {
    let findings: Vec<Value> = (0..high).map(|_| json!({"severity": "high", "status": "new", "text": "有问题"})).collect();
    let r: crate::review_card::ReviewResult =
        serde_json::from_value(json!({"repo": "demo-service", "pr": 84, "head_sha": sha, "findings": findings})).unwrap();
    let pr = crate::avatar::pr_merge::first_gitee_pr(PR_URL).unwrap();
    crate::review_card::save_state(&pr, &r).unwrap();
}

fn set_automations(e: &mut Env, merge: AutoLevel, ask: AutoLevel) {
    let av = e.cfg.avatar.as_mut().unwrap();
    av.automations.merge_pr = merge;
    av.automations.ask_review = ask;
}

#[tokio::test]
async fn pr_pass_confirm_waits_then_merge_and_reply() {
    let e = env(&ai_pr("合了哈"));
    save_review("abc123", 0);
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending, "默认要确认：{}", item.reason);
    let act = item.pr_actions.first().cloned().expect("挂上待合并");
    assert_eq!((act.kind.as_str(), act.label.as_str(), act.head_sha.as_str()), ("merge", "demo-service !84", "abc123"));
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 0, "要确认时不合并");
    assert!(e.lark.sent().is_empty());

    let done = e.svc.merge_item(&item.id, "合了哈").await.expect("合并并回复");
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 1);
    assert_eq!(done.status, ItemStatus::Sent);
    assert_eq!(e.lark.sent()[0].2, "合了哈");
    let db = e.svc.inner.deps.store.get_item(&item.id).unwrap().unwrap();
    assert_eq!(db.pr_actions[0].kind, "merged");
    assert!(db.writes.iter().any(|w| w == "合并了 PR demo-service !84"));
}

#[tokio::test]
async fn pr_merge_refuses_when_new_commit_pushed_after_review() {
    let e = env(&ai_pr("合了哈"));
    save_review("abc123", 0);
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    *e.pr.head.lock().unwrap() = "def456".into();
    let err = e.svc.merge_item(&item.id, "合了哈").await.unwrap_err();
    assert!(err.contains("新提交"), "{err}");
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 0);
    assert!(e.lark.sent().is_empty());
}

#[tokio::test]
async fn pr_pass_auto_merges_and_sends_even_for_release() {
    let mut e = env(&ai_pr("合了哈"));
    save_review("abc123", 0);
    set_automations(&mut e, AutoLevel::Auto, AutoLevel::Confirm);
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::AutoSent, "{}", item.reason);
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 1);
    assert_eq!(e.lark.sent()[0].2, "合了哈");
    assert_eq!(item.pr_actions[0].kind, "merged");
}

#[tokio::test]
async fn pr_auto_merge_failure_goes_pending() {
    let mut e = env(&ai_pr("合了哈"));
    save_review("abc123", 0);
    set_automations(&mut e, AutoLevel::Auto, AutoLevel::Confirm);
    *e.pr.merge_err.lock().unwrap() = Some("有冲突".into());
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert!(item.reason.contains("有冲突"), "{}", item.reason);
    assert_eq!(item.pr_actions[0].kind, "merge", "失败后还能手动再点合并");
    assert!(e.lark.sent().is_empty());
}

#[tokio::test]
async fn pr_without_review_asks_to_submit_review() {
    let mut e = env(&ai_pr("先走一下代码审查哈"));
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert_eq!(item.pr_actions[0].kind, "ask_review");

    // 审的是旧提交也算没审；自动档直接发出提醒
    save_review("old999", 0);
    set_automations(&mut e, AutoLevel::Auto, AutoLevel::Auto);
    prime(&e);
    let msg = vec![p2p_msg("om_pr2", "on_zhang", NOW - 20_000, &format!("{PR_URL} 合一下"))];
    let item = process(&e, msg).await.unwrap();
    assert_eq!(item.status, ItemStatus::AutoSent, "{}", item.reason);
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 0, "没审查不合并");
    assert_eq!(e.lark.sent()[0].2, "先走一下代码审查哈");
}

#[tokio::test]
async fn pr_blocked_or_off_keeps_normal_flow() {
    let mut e = env(&ai_pr("还有问题，改完再合"));
    save_review("abc123", 1);
    set_automations(&mut e, AutoLevel::Auto, AutoLevel::Auto);
    prime(&e);
    let item = process(&e, pr_ask()).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending, "发版类照旧等确认");
    assert_eq!(item.pr_actions[0].kind, "blocked");
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 0);

    // 关：准入也不介入
    save_review("abc123", 0);
    set_automations(&mut e, AutoLevel::Off, AutoLevel::Off);
    prime(&e);
    let msg = vec![p2p_msg("om_pr3", "on_zhang", NOW - 20_000, &format!("{PR_URL} 合一下"))];
    let item = process(&e, msg).await.unwrap();
    assert_eq!(item.status, ItemStatus::Pending);
    assert!(item.pr_actions.is_empty());
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 0);
}

const PR2_URL: &str = "https://gitee.com/example/demo-service/pulls/85";

/// 给 !85 存一份审查记录（审的是 `sha`，没有问题）。
fn save_review_85(sha: &str) {
    let r: crate::review_card::ReviewResult =
        serde_json::from_value(json!({"repo": "demo-service", "pr": 85, "head_sha": sha, "findings": []})).unwrap();
    crate::review_card::save_state(&crate::avatar::pr_merge::first_gitee_pr(PR2_URL).unwrap(), &r).unwrap();
}

#[tokio::test]
async fn pr_two_links_each_checked_merge_only_passing_one() {
    // !84 审过最新提交；!85 审完又推了新提交
    let e = env(&ai_pr("!84 合了，!85 推过新代码，再审一遍哈"));
    save_review("abc123", 0);
    save_review_85("old999");
    e.pr.heads.lock().unwrap().insert(85, "new777".into());
    prime(&e);
    let msg = vec![p2p_msg("om_pr4", "on_zhang", NOW - 20_000, &format!("[a]({PR_URL})\n[b]({PR2_URL})\nCR没有问题"))];
    let item = process(&e, msg).await.unwrap();
    let kinds: Vec<(&str, &str)> = item.pr_actions.iter().map(|a| (a.label.as_str(), a.kind.as_str())).collect();
    assert_eq!(kinds, vec![("demo-service !84", "merge"), ("demo-service !85", "ask_review")]);
    assert_eq!(item.status, ItemStatus::Pending);
    assert!(item.reason.contains("合并并回复") && item.reason.contains("先提审"), "{}", item.reason);

    // 「合并并回复」只合能合的那个，然后发出回复
    let done = e.svc.merge_item(&item.id, "!84 合了，!85 推过新代码，再审一遍哈").await.expect("合并并回复");
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 1);
    assert_eq!(done.status, ItemStatus::Sent);
    let db = e.svc.inner.deps.store.get_item(&item.id).unwrap().unwrap();
    assert_eq!(db.pr_actions[0].kind, "merged");
    assert_eq!(db.pr_actions[1].kind, "ask_review");
}

#[tokio::test]
async fn pr_two_passing_auto_merges_both() {
    let mut e = env(&ai_pr("都合了哈"));
    save_review("abc123", 0);
    save_review_85("abc123");
    set_automations(&mut e, AutoLevel::Auto, AutoLevel::Confirm);
    prime(&e);
    let msg = vec![p2p_msg("om_pr5", "on_zhang", NOW - 20_000, &format!("{PR_URL} {PR2_URL} 合一下"))];
    let item = process(&e, msg).await.unwrap();
    assert_eq!(item.status, ItemStatus::AutoSent, "{}", item.reason);
    assert_eq!(e.pr.merges.load(Ordering::SeqCst), 2);
    assert!(item.pr_actions.iter().all(|a| a.kind == "merged"));
    assert_eq!(e.lark.sent()[0].2, "都合了哈");
}

// ---------- 自动忽略 ----------

fn ai_no_reply(reason: &str) -> String {
    let block = json!({
        "category": "ok", "confidence": 0.95, "conclusion": "不用回", "reply": "",
        "writes": [], "no_reply": true, "ignore_reason": reason
    });
    format!("```json\n{block}\n```")
}

#[tokio::test]
async fn ignore_phrase_skips_ai() {
    let e = env(&ai_output("ok", 0.95, "嗯"));
    prime(&e);
    let item = process(&e, vec![p2p_msg("om_ok", "on_zhang", NOW - 20_000, "好的哈")]).await.unwrap();
    assert_eq!(item.status, ItemStatus::Ignored);
    assert_eq!(item.reason, "消息只是「好的」，按自动忽略规则不用回");
    assert!(e.runs.list_runs(Some(AVATAR_BOT_ID), 10).unwrap().is_empty(), "不跑 AI");
    assert!(e.lark.sent().is_empty());
    // 存下来了，能在「已处理」里看到
    assert_eq!(e.svc.inner.deps.store.get_item(&item.id).unwrap().unwrap().status, ItemStatus::Ignored);
}

#[tokio::test]
async fn ignore_by_ai_rule() {
    let e = env(&ai_no_reply("对方只是告诉结果"));
    prime(&e);
    let item = process(&e, vec![p2p_msg("om_done", "on_zhang", NOW - 20_000, "那个单子我已经处理完了")]).await.unwrap();
    assert_eq!(item.status, ItemStatus::Ignored, "{}", item.reason);
    assert_eq!(item.reason, "AI 判断不用回：对方只是告诉结果");
    assert!(e.lark.sent().is_empty());
}

#[tokio::test]
async fn ignore_by_ai_needs_enabled_rule_and_no_hard_keyword() {
    // 每段单独建环境；环境占着测试共用的锁，前一个要先释放
    {
        // 规则全关了：AI 给了 no_reply 也不采纳
        let mut e = env(&ai_no_reply("只是通知"));
        e.cfg.avatar.as_mut().unwrap().ignore.rules.iter_mut().for_each(|r| r.enabled = false);
        prime(&e);
        let item = process(&e, vec![p2p_msg("om_n1", "on_zhang", NOW - 20_000, "测试环境已经部署好了")]).await.unwrap();
        assert_ne!(item.status, ItemStatus::Ignored);
    }
    {
        // 提到兜底关键词：不忽略，等你看
        let e = env(&ai_no_reply("只是通知"));
        prime(&e);
        let item = process(&e, vec![p2p_msg("om_n2", "on_zhang", NOW - 20_000, "今晚发版我已经弄好了")]).await.unwrap();
        assert_eq!(item.status, ItemStatus::Pending, "{}", item.reason);
    }
    {
        // 短语清空后，「好的」照常跑 AI
        let mut e = env(&ai_output("ok", 0.95, "嗯"));
        e.cfg.avatar.as_mut().unwrap().ignore.phrases.clear();
        prime(&e);
        let item = process(&e, vec![p2p_msg("om_n3", "on_zhang", NOW - 20_000, "好的")]).await.unwrap();
        assert_eq!(e.runs.list_runs(Some(AVATAR_BOT_ID), 10).unwrap().len(), 1);
        assert_ne!(item.reason, "消息只是「好的」，按自动忽略规则不用回");
    }
}
