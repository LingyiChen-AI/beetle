//! 分身服务：收消息 → 合并连发 → AI 处理 → Rust 判定 → 自动发送 / 待确认。
//!
//! - 群消息走分身机器人的长连接（只收群消息；有人私聊机器人不算找主人）；私聊走用户身份轮询器。
//! - 同一会话同一发送人的连发由 `Debouncer` 合并，每秒检查一次，安静 20 秒后交给 AI。
//! - 会话续用（最简实现）：进程内按 chat_id 记住上一次成功运行的 session id，下次同一会话带 `--resume`；
//!   运行失败时丢掉这条映射，下次新开会话；客户端重启后映射清空，从新会话开始。
//! - 同一会话的事项串行处理（各自一把异步锁），避免同一个 AI 会话被并发续用。
//! - 分身自己发出的消息 id 记在 `sent_ids` 里，判断「你已经回了」时排除，免得把自己的自动回复当成主人回复。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::abilities;
use super::decide::{DecideInput, Decision, decide};
use super::intake::{Debouncer, QUIET_MS, RawMsg, owner_replied_after, relevant};
use super::lark::AvatarLark;
use super::poller::run_poller;
use super::ignore;
use super::pr_merge::{self, PrApi, PrCheck};
use super::result::parse_ai_result;
use super::service_prep::{
    avatar_bot, avatar_group, full_time, incoming_to_raw, main_skill_md, trigger_text, voice_note, write_avatar_input,
};
use super::store::{AvatarItem, AvatarStore, ItemStatus, PrAction};
use crate::agent::PromptContext;
use crate::feishu::transport::{IncomingMessage, Status};
use crate::runner::{Outcome, RunInput, RunnerDeps, run_once};
use crate::store::avatar_config::{AutoLevel, AvatarConfig, AvatarMode};
use crate::store::config::AppConfig;
use crate::store::runs::StepRecord;
use crate::store::secrets;
use crate::supervisor::{MessageHandler, StatusHandler, Transport, TransportFactory};

pub const EVENT_AVATAR_ITEM: &str = "avatar-item-updated";
pub const EVENT_AVATAR_STATUS: &str = "avatar-status";

/// 给 AI 带的上下文条数。
const CONTEXT_N: u32 = 10;
/// 限频窗口：同一会话 60 秒内。
const RATE_WINDOW_MS: i64 = 60_000;
/// 记住的自己发出的消息 id 上限。
const SENT_IDS_MAX: usize = 500;
/// 每个会话记住的发送中 / 已发正文条数。
const OUTGOING_PER_CHAT: usize = 20;
/// 按正文认自发消息的有效期：发送中一直有效，发出后 2 分钟内有效，过期删除。
const OUTGOING_TTL_MS: i64 = 120_000;
/// 拿主人身份失败后的首次重试间隔：15 秒，之后 30、60、120、240，封顶 300 秒。
const OWNER_RETRY_BASE_MS: u64 = 15_000;
/// 重试间隔封顶为首次间隔的倍数。
const OWNER_RETRY_MAX_FACTOR: u64 = 20;

/// 第 `attempt` 次（从 0 起）重试前等多久。
fn owner_retry_delay(base_ms: u64, attempt: u32) -> Duration {
    let factor = 1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(OWNER_RETRY_MAX_FACTOR);
    Duration::from_millis(base_ms.saturating_mul(factor))
}

/// 一条发送中 / 已发出的正文。`sent_at` 为空表示还在发送中。
#[derive(Debug, Clone)]
struct Outgoing {
    text: String,
    sent_at: Option<i64>,
}

/// 去掉发出超过 2 分钟的正文（发送中的保留）。
fn prune_outgoing(list: &mut Vec<Outgoing>, now: i64) {
    list.retain(|o| o.sent_at.is_none_or(|t| now - t <= OUTGOING_TTL_MS));
}

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 界面事件出口（生产实现转成 Tauri 事件 `EVENT_AVATAR_ITEM` / `EVENT_AVATAR_STATUS`）。
pub trait AvatarEvents: Send + Sync {
    fn item(&self, item: &AvatarItem);
    fn status(&self, status: &AvatarStatus);
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AvatarStatus {
    pub running: bool,
    pub mode: AvatarMode,
    pub bot_connected: bool,
    pub poll_error: Option<String>,
    pub missing_scopes: Vec<String>,
}

impl Default for AvatarStatus {
    fn default() -> Self {
        AvatarStatus {
            running: false,
            mode: AvatarMode::Off,
            bot_connected: false,
            poll_error: None,
            missing_scopes: Vec::new(),
        }
    }
}

pub struct AvatarDeps {
    pub store: Arc<AvatarStore>,
    pub runner: Arc<RunnerDeps>,
    pub lark: Arc<dyn AvatarLark>,
    pub transport: TransportFactory,
    pub events: Arc<dyn AvatarEvents>,
    pub clock: Clock,
    /// Gitee PR 接口（合并请求用）
    pub pr_api: Arc<dyn PrApi>,
}

/// 正在运行的一套后台任务的控制柄。
struct Running {
    stop: watch::Sender<bool>,
    cancel: CancellationToken,
}

struct Inner {
    deps: AvatarDeps,
    status: Mutex<AvatarStatus>,
    debouncer: Mutex<Debouncer>,
    /// 当前生效的配置（start 时保存）。
    cfg: Mutex<Option<Arc<AppConfig>>>,
    /// 主人的 union_id；拿不到时为空，不处理任何消息。
    owner: Mutex<String>,
    /// chat_id → 上一次的 AI 会话 id。
    sessions: Mutex<HashMap<String, String>>,
    chat_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// 正在手动发送的事项 id，防止连点重复发。
    sending: Mutex<HashSet<String>>,
    /// 分身自己发出的消息 id。
    sent_ids: Mutex<HashSet<String>>,
    /// chat_id → 发送中 / 最近发出的正文（去首尾空白）。发送前就登记，
    /// 发送期间轮询读到的自己的消息（还没拿到 msg_id）靠正文认出来。
    outgoing: Mutex<HashMap<String, Vec<Outgoing>>>,
    run: Mutex<Option<Running>>,
    /// start / stop / restart 整段串行：启动线程和前端保存并发时，不会留下没停掉的旧长连接 / 轮询器。
    lifecycle: Mutex<()>,
    /// 启动时是否已清理过上次退出遗留的「处理中」事项（每个进程只做一次）。
    cleaned: AtomicBool,
    /// 拿主人身份失败后的首次重试间隔（毫秒），之后每次翻倍，最多 20 倍（默认 15 秒 → 封顶 300 秒）。测试里调小。
    owner_retry_base_ms: AtomicU64,
}

#[derive(Clone)]
pub struct AvatarService {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 在阻塞线程里跑 lark-cli 之类的同步调用。
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("后台任务异常：{e}"))?
}

/// 发送结果：Ok(新消息 id)；Err((已发出的消息 id, 原因))。
type SendOutcome = Result<String, (Option<String>, String)>;

impl Inner {
    fn now(&self) -> i64 {
        (self.deps.clock)()
    }

    fn set_status(&self, f: impl FnOnce(&mut AvatarStatus)) {
        let snap = {
            let mut s = lock(&self.status);
            let before = s.clone();
            f(&mut s);
            if *s == before {
                return;
            }
            s.clone()
        };
        self.deps.events.status(&snap);
    }

    fn save(&self, item: &AvatarItem) {
        if let Err(e) = self.deps.store.update_item(item) {
            eprintln!("分身：保存事项 {} 失败：{e}", item.id);
        }
        self.deps.events.item(item);
    }

    fn remember_sent(&self, id: &str) {
        let mut s = lock(&self.sent_ids);
        if s.len() >= SENT_IDS_MAX {
            s.clear();
        }
        s.insert(id.to_string());
    }

    /// 发送前登记即将发出的正文。
    fn begin_send(&self, chat_id: &str, text: &str) {
        let now = self.now();
        let mut o = lock(&self.outgoing);
        let list = o.entry(chat_id.to_string()).or_default();
        prune_outgoing(list, now);
        list.push(Outgoing { text: text.trim().to_string(), sent_at: None });
        if list.len() > OUTGOING_PER_CHAT {
            list.remove(0);
        }
    }

    /// 发送结束（成功或失败）：从这一刻起再保留 2 分钟。
    fn finish_send(&self, chat_id: &str, text: &str) {
        let now = self.now();
        let text = text.trim();
        if let Some(o) = lock(&self.outgoing)
            .get_mut(chat_id)
            .and_then(|l| l.iter_mut().find(|o| o.sent_at.is_none() && o.text == text))
        {
            o.sent_at = Some(now);
        }
    }

    /// 这条主人身份的消息是不是分身自己发的：msg_id 命中（内存或库），或正文和发送中 / 已发正文一致。
    fn is_own(&self, m: &RawMsg) -> bool {
        if lock(&self.sent_ids).contains(&m.msg_id) {
            return true;
        }
        let text = m.text.trim();
        if !text.is_empty() {
            let now = self.now();
            let mut o = lock(&self.outgoing);
            if let Some(list) = o.get_mut(&m.chat_id) {
                prune_outgoing(list, now);
                let hit = list.iter().any(|x| x.text == text);
                if list.is_empty() {
                    o.remove(&m.chat_id);
                }
                if hit {
                    return true;
                }
            }
        }
        self.deps.store.is_sent_msg_id(&m.msg_id).unwrap_or(false)
    }

    /// 发送前检查：服务已停止（取消）或当前配置已是关闭，就不发。
    fn sending_allowed(&self, cancel: &CancellationToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        lock(&self.cfg)
            .as_ref()
            .and_then(|c| c.avatar.as_ref())
            .is_some_and(|a| a.mode != AvatarMode::Off)
    }

    /// 发送前被拦下时写给用户的原因：当前配置是关闭就是「已关闭」，否则是重启途中被取消。
    fn blocked_reason(&self) -> &'static str {
        let on = lock(&self.cfg)
            .as_ref()
            .and_then(|c| c.avatar.as_ref())
            .is_some_and(|a| a.mode != AvatarMode::Off);
        if on { "分身重启中，未发送" } else { "分身已关闭" }
    }

    /// 启动后台：确认主人身份、检查权限，再起长连接、私聊轮询器和合并器定时任务。
    async fn boot(
        self: Arc<Self>,
        transport: Arc<dyn Transport>,
        watch_p2p: bool,
        stop: watch::Receiver<bool>,
        cancel: CancellationToken,
    ) {
        // 主人身份：开机时网络可能还没好，失败就在后台退避重试（15 秒起翻倍，封顶 300 秒），直到拿到或被停掉
        let mut attempt: u32 = 0;
        let owner = loop {
            let lark = self.deps.lark.clone();
            let err = match blocking(move || lark.owner()).await {
                Ok(u) if !u.union_id.trim().is_empty() => break u.union_id,
                Ok(_) => "union_id 为空，请先登录 lark-cli".to_string(),
                Err(e) => e,
            };
            if *stop.borrow() {
                return;
            }
            let delay = owner_retry_delay(self.owner_retry_base_ms.load(Ordering::SeqCst), attempt);
            attempt = attempt.saturating_add(1);
            let secs = delay.as_secs();
            self.set_status(|s| {
                s.poll_error = Some(format!("拿不到你的飞书身份，分身暂不处理消息，{secs} 秒后重试：{err}"));
            });
            let mut st = stop.clone();
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                // 停掉（或控制柄已丢）就不再重试
                _ = async { let _ = st.wait_for(|s| *s).await; } => return,
            }
        };
        if *stop.borrow() {
            return;
        }
        *lock(&self.owner) = owner;
        // 重试成功：清掉之前的身份错误
        self.set_status(|s| s.poll_error = None);

        let lark = self.deps.lark.clone();
        match blocking(move || lark.scopes_ok()).await {
            Ok(missing) => self.set_status(|s| s.missing_scopes = missing),
            Err(e) => self.set_status(|s| s.poll_error = Some(format!("检查飞书权限失败：{e}"))),
        }
        if *stop.borrow() {
            return;
        }

        // 1 机器人长连接（群消息）
        {
            let (on_msg, on_st) = (self.clone(), self.clone());
            let st = stop.clone();
            tokio::spawn(async move {
                let on_message: MessageHandler = Box::new(move |m| {
                    on_msg.on_bot_message(m);
                    true
                });
                let on_status: StatusHandler = Box::new(move |s| on_st.on_bot_status(s));
                transport.run(st, on_message, Box::new(|_| None), on_status).await;
            });
        }

        // 2 私聊轮询器
        if watch_p2p {
            let (on_msgs, on_err) = (self.clone(), self.clone());
            tokio::spawn(run_poller(
                self.deps.lark.clone(),
                self.deps.store.clone(),
                stop.clone(),
                move |msgs| on_msgs.on_incoming(msgs),
                move |e| on_err.set_status(|s| s.poll_error = e),
            ));
        }

        // 3 合并器定时任务：每秒取出安静够久的批次
        let me = self.clone();
        let mut st = stop.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = iv.tick() => me.clone().flush(cancel.clone()),
                    r = st.changed() => {
                        if r.is_err() || *st.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    fn on_bot_status(&self, s: Status) {
        let connected = matches!(s, Status::Connected);
        self.set_status(|st| st.bot_connected = connected);
    }

    fn on_bot_message(&self, m: IncomingMessage) {
        let Some(cfg) = lock(&self.cfg).clone() else { return };
        let Some(av) = cfg.avatar.as_ref() else { return };
        if let Some(raw) = incoming_to_raw(m, av, self.now()) {
            self.on_incoming(vec![raw]);
        }
    }

    /// 新消息入口：主人自己的消息用来把待确认事项标成「你自己回了」，其余放进合并器。
    fn on_incoming(&self, msgs: Vec<RawMsg>) {
        let owner = lock(&self.owner).clone();
        for m in msgs {
            if !owner.is_empty() && m.sender_union_id == owner {
                if !self.is_own(&m) {
                    self.mark_self_replied(&m);
                }
                continue;
            }
            lock(&self.debouncer).push(m);
        }
    }

    /// 主人在会话里说了话：之前的待确认事项（私聊）或被他回复 / @ 到的事项（群）转成「你自己回了」。
    fn mark_self_replied(&self, owner_msg: &RawMsg) {
        let pending = match self.deps.store.pending_for_chat(&owner_msg.chat_id) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("分身：读取待确认事项失败：{e}");
                return;
            }
        };
        for mut it in pending {
            if it.received_at >= owner_msg.create_ms {
                continue;
            }
            let hit = if it.chat_type == "p2p" {
                true
            } else {
                let replied = owner_msg.parent_id.as_deref().is_some_and(|p| {
                    p == it.root_msg_id
                        || self.deps.store.msg_ids_of(&it.id).unwrap_or_default().iter().any(|id| id == p)
                });
                replied
                    || owner_msg
                        .mention_union_ids
                        .iter()
                        .any(|u| !u.is_empty() && *u == it.sender_union_id)
            };
            if hit {
                it.status = ItemStatus::SelfReplied;
                it.reason = "你在飞书里自己回了".into();
                it.decided_at = Some(self.now());
                self.save(&it);
            }
        }
    }

    fn flush(self: Arc<Self>, cancel: CancellationToken) {
        let batches = lock(&self.debouncer).drain_ready(self.now(), QUIET_MS);
        for b in batches {
            let me = self.clone();
            let c = cancel.clone();
            tokio::spawn(async move {
                me.process_batch(b, c).await;
            });
        }
    }

    /// 一批里任一条和主人相关就处理；群里回复别人消息的，查一次被回复消息的发送人。
    async fn batch_relevance(&self, batch: &[RawMsg], owner: &str, av: &AvatarConfig) -> Result<(), &'static str> {
        let mut first_err: Option<&'static str> = None;
        for m in batch {
            let mut r = relevant(m, owner, av, None);
            if r == Err("not_for_owner") && m.chat_type == "group" && !owner.is_empty() {
                if let Some(p) = m.parent_id.clone() {
                    let lark = self.deps.lark.clone();
                    let parent = blocking(move || lark.message_sender_union(&p)).await.ok().flatten();
                    r = relevant(m, owner, av, parent.as_deref());
                }
            }
            match r {
                Ok(()) => return Ok(()),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        Err(first_err.unwrap_or("empty"))
    }

    /// 处理一批合并后的消息；返回最终的事项（被过滤 / 重复时返回 None）。
    async fn process_batch(self: &Arc<Self>, mut batch: Vec<RawMsg>, cancel: CancellationToken) -> Option<AvatarItem> {
        // 同一条消息可能被长连接和轮询各送一次：按 msg_id 去重，保留先到的
        let mut seen: HashSet<String> = HashSet::new();
        batch.retain(|m| seen.insert(m.msg_id.clone()));
        let cfg = lock(&self.cfg).clone()?;
        let av = cfg.avatar.as_ref()?;
        let owner = lock(&self.owner).clone();
        let last = batch.last()?.clone();
        let msg_ids: Vec<String> = batch.iter().map(|m| m.msg_id.clone()).collect();

        // 1 相关性
        let relevance = self.batch_relevance(&batch, &owner, av).await;
        let now = self.now();
        let mut item = AvatarItem {
            id: uuid::Uuid::new_v4().to_string(),
            chat_id: last.chat_id.clone(),
            chat_name: last.chat_name.clone(),
            chat_type: last.chat_type.clone(),
            sender_union_id: last.sender_union_id.clone(),
            sender_name: batch.iter().rev().map(|m| m.sender_name.clone()).find(|n| !n.is_empty()).unwrap_or_default(),
            msg_text: batch.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n"),
            received_at: last.create_ms,
            status: ItemStatus::Processing,
            created_at: now,
            root_msg_id: last.msg_id.clone(),
            ..Default::default()
        };
        match relevance {
            Ok(()) => {}
            Err("ignored_user") => {
                item.status = ItemStatus::Ignored;
                item.reason = "在不处理名单里".into();
                item.decided_at = Some(now);
                if matches!(self.deps.store.insert_item(&item, &msg_ids), Ok(true)) {
                    self.deps.events.item(&item);
                    return Some(item);
                }
                return None;
            }
            Err(_) => return None,
        }

        // 1.5 整条都是「好的 / 收到」这类短语：不跑 AI，直接记为已忽略
        let texts: Vec<&str> = batch.iter().map(|m| m.text.as_str()).collect();
        if let Some(p) = ignore::phrase_hit(&av.ignore, &texts) {
            item.status = ItemStatus::Ignored;
            item.reason = format!("消息只是「{p}」，按自动忽略规则不用回");
            item.decided_at = Some(now);
            if matches!(self.deps.store.insert_item(&item, &msg_ids), Ok(true)) {
                self.deps.events.item(&item);
                return Some(item);
            }
            return None;
        }

        // 2 登记（重复的丢掉）
        item.run_id = Some(uuid::Uuid::new_v4().to_string());
        match self.deps.store.insert_item(&item, &msg_ids) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(e) => {
                eprintln!("分身：登记事项失败：{e}");
                return None;
            }
        }
        // 3 处理中
        self.deps.events.item(&item);

        // 同一会话串行
        let chat_lock = lock(&self.chat_locks).entry(item.chat_id.clone()).or_default().clone();
        let _guard = chat_lock.lock().await;

        // 4 上下文
        let context = {
            let lark = self.deps.lark.clone();
            let (c, n, t) = (item.chat_id.clone(), item.chat_name.clone(), item.chat_type.clone());
            blocking(move || lark.context(&c, &n, &t, CONTEXT_N)).await.unwrap_or_default()
        };
        if item.sender_name.is_empty() {
            if let Some(n) = context
                .iter()
                .rev()
                .find(|m| m.sender_union_id == item.sender_union_id && !m.sender_name.is_empty())
            {
                item.sender_name = n.sender_name.clone();
            }
        }

        // 5 消息里有 Gitee PR 链接：先查 PR 状态和审查结果，告诉 AI
        let pr_checks = self.check_prs(&cfg, &item.msg_text).await;

        // 6 跑 AI
        let ai = self.run_ai(&cfg, av, &item, &batch, &context, &owner, &pr_checks, cancel.clone()).await;
        let (text, creds) = match ai {
            Ok(t) => t,
            Err(reason) => {
                item.status = ItemStatus::Failed;
                item.reason = reason;
                item.decided_at = Some(self.now());
                self.save(&item);
                return Some(item);
            }
        };

        // 7 解析
        let mut parsed = parse_ai_result(&text);
        // 回复 / 结论里带出了注入的凭据：打码后存，并且一律等人工确认
        let mut leaked = false;
        if let Some(r) = parsed.as_mut() {
            leaked = mask_creds(&mut r.reply, &creds) | mask_creds(&mut r.conclusion, &creds);
            // runner 会先对输出做通用打码：出现 [REDACTED] 说明里面原本有疑似密钥，同样不自动发
            leaked |= r.reply.contains("[REDACTED]") || r.conclusion.contains("[REDACTED]");
            item.category = Some(r.category.clone());
            item.confidence = Some(r.confidence);
            item.conclusion = r.conclusion.clone();
            item.draft = r.reply.clone();
            item.writes = r.writes.clone();
        }

        // 8 你已经回了
        let later = {
            let lark = self.deps.lark.clone();
            let (c, n, t) = (item.chat_id.clone(), item.chat_name.clone(), item.chat_type.clone());
            let start = last.create_ms;
            blocking(move || lark.messages_since(&c, &n, &t, start)).await.unwrap_or_default()
        };
        let later: Vec<RawMsg> = later.into_iter().filter(|m| !self.is_own(m)).collect();
        if owner_replied_after(&owner, &item.chat_type, &batch, &later) {
            item.status = ItemStatus::SelfReplied;
            item.reason = "AI 处理期间你已经自己回了".into();
            item.decided_at = Some(self.now());
            self.save(&item);
            return Some(item);
        }

        // 9 判定
        let now = self.now();
        let recent = self.deps.store.recent_auto_sent(&item.chat_id, now - RATE_WINDOW_MS).unwrap_or(0);
        // 判定用此刻的配置（AI 跑的时候可能改过分类开关、硬关键词等）；拿不到就用批次开始时的
        let latest = lock(&self.cfg).clone();
        let dav = latest.as_ref().and_then(|c| c.avatar.as_ref()).unwrap_or(av);
        // AI 判断符合「不用回复」规则：记为已忽略。请你合并 PR、提到兜底关键词、回复里漏了凭据的不算
        if let Some(r) = parsed.as_ref().filter(|r| r.no_reply && !r.pr_request)
            && !leaked
            && !ignore::active_rules(&dav.ignore).is_empty()
            && !dav.hard_keywords.iter().any(|k| !k.is_empty() && item.msg_text.contains(k.as_str()))
        {
            item.status = ItemStatus::Ignored;
            let why = r.ignore_reason.trim();
            item.reason = if why.is_empty() { "AI 判断不用回（符合自动忽略规则）".into() } else { format!("AI 判断不用回：{why}") };
            item.decided_at = Some(self.now());
            self.save(&item);
            return Some(item);
        }
        let mut decision = decide(&DecideInput {
            cfg: dav,
            result: parsed.as_ref(),
            msg_text: &item.msg_text,
            msg_age_ms: now - last.create_ms,
            recent_auto_in_chat: recent,
        });
        // 发送人 union_id 没换出来、又配了不处理名单：名单可能没拦住
        let unknown_sender = batch.iter().any(|m| m.sender_union_id.starts_with("ou_"));
        let unsafe_auto = unknown_sender && !dav.ignore_users.is_empty();
        if leaked {
            decision = Decision::Pending("回复里出现了凭据，已打码，等你确认".into());
        } else if decision == Decision::Send && unknown_sender {
            // 发送人 union_id 没换出来，不处理名单可能没拦住：不自动发
            decision = Decision::Pending("发送人身份没查到，先等你确认".into());
        }
        // PR 自动化：对方在请你合并 PR 时，按审查结果和自动化档位覆盖上面的判定
        let pr_request = parsed.as_ref().is_some_and(|r| r.pr_request);
        if pr_request && !pr_checks.is_empty() {
            let blocked = if leaked {
                Some("回复里出现了凭据，已打码，等你确认")
            } else if unsafe_auto {
                Some("发送人身份没查到，先等你确认")
            } else if !self.sending_allowed(&cancel) {
                Some(self.blocked_reason())
            } else {
                None
            };
            // 每个 PR 各自判；都能直接发才发，否则等确认（原因合在一起）
            let mut decided: Vec<Decision> = Vec::new();
            let mut touched = false;
            for c in &pr_checks {
                match self.pr_automation(&cfg, dav, c, &mut item, blocked).await {
                    Some(d) => {
                        touched = true;
                        decided.push(d);
                    }
                    // 不介入的 PR 沿用原判定
                    None => decided.push(decision.clone()),
                }
            }
            if touched {
                decision = combine_decisions(decided);
            }
        }
        match decision {
            // AI 跑的时候分身被停掉或改成关闭了：不发，留给人工确认
            Decision::Send if !self.sending_allowed(&cancel) => {
                item.status = ItemStatus::Pending;
                item.reason = self.blocked_reason().into();
            }
            Decision::Send if item.draft.trim().is_empty() => {
                // PR 合并完了但 AI 没起草回复：记为已处理，不发消息
                item.status = ItemStatus::AutoSent;
                item.decided_at = Some(self.now());
                item.reason = "已合并，AI 没有拟回复，没发消息".into();
            }
            Decision::Send => {
                let draft = item.draft.clone();
                let idem = item.id.clone();
                let r = self.deliver(&item, &draft, &idem).await;
                item.final_text = draft;
                apply_send(&mut item, r, ItemStatus::AutoSent, self.now());
            }
            Decision::Pending(reason) => {
                item.status = ItemStatus::Pending;
                item.reason = reason;
            }
        }
        self.save(&item);
        Some(item)
    }

    /// 准备输入、跑一次 AI。Ok(最终文本) / Err(失败原因)。
    #[allow(clippy::too_many_arguments)]
    async fn run_ai(
        &self,
        cfg: &AppConfig,
        av: &AvatarConfig,
        item: &AvatarItem,
        batch: &[RawMsg],
        context: &[RawMsg],
        owner: &str,
        pr_checks: &[PrCheck],
        cancel: CancellationToken,
    ) -> Result<(String, Vec<String>), String> {
        let bot = avatar_bot(av);
        let group = avatar_group(&item.chat_id, &item.chat_name);
        write_avatar_input(&bot, &group, av, &item.chat_type, batch, context, owner)?;

        let mut extra_env: Vec<(String, String)> = Vec::new();
        // 注入了的凭据值：跑完后检查回复 / 结论里有没有带出来
        let mut creds: Vec<String> = Vec::new();
        // Git 凭据只在开了「提交代码」时才注入；值不落日志。
        if av.abilities.code_mr {
            let envs = abilities::cred_env(&av.abilities.git_credentials, secrets::get).0;
            creds.extend(envs.iter().map(|(_, v)| v.clone()));
            extra_env.extend(envs);
        }
        extra_env.extend(abilities::readonly_env(&av.abilities));

        let last = batch.last().ok_or_else(|| "空批次".to_string())?;
        let ctx = PromptContext {
            chat_id: item.chat_id.clone(),
            group_name: if item.chat_type == "p2p" { String::new() } else { item.chat_name.clone() },
            trigger_message_id: last.msg_id.clone(),
            trigger_text: trigger_text(batch, &item.sender_name),
            sender_name: item.sender_name.clone(),
            sender_open_id: String::new(),
            is_owner: false,
            parent_message_id: last.parent_id.clone(),
            parent_text: None,
            root_id: None,
            time: full_time(last.create_ms),
            pr_url: None,
            followup: None,
            extra: Some({
                let mut e = voice_note(av, main_skill_md(av).as_deref());
                let skip = ignore::prompt_note(&av.ignore);
                if !skip.is_empty() {
                    e.push('\n');
                    e.push_str(&skip);
                }
                if !pr_checks.is_empty() {
                    e.push('\n');
                    e.push_str(&pr_merge::prompt_note(pr_checks));
                }
                e
            }),
            from_bot: false,
        };
        let resume = lock(&self.sessions).get(&item.chat_id).cloned();
        let input = RunInput {
            run_id: item.run_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            bot,
            group,
            cfg: cfg.clone(),
            ctx,
            resume,
            sender_union_id: Some(item.sender_union_id.clone()),
            extra_env,
        };
        let (rec, outcome) = run_once(input, &self.deps.runner, cancel, |_s: &StepRecord| {}).await;
        {
            let mut sessions = lock(&self.sessions);
            match (&outcome, &rec.session_id) {
                (Outcome::Replied(_), Some(s)) => {
                    sessions.insert(item.chat_id.clone(), s.clone());
                }
                (Outcome::Replied(_), None) => {}
                // 失败时丢掉旧会话，下次新开
                _ => {
                    sessions.remove(&item.chat_id);
                }
            }
        }
        match outcome {
            Outcome::Replied(t) => Ok((t, creds)),
            Outcome::Failed(r) => Err(r),
            Outcome::Timeout => Err(rec.error.unwrap_or_else(|| "AI 处理超时".into())),
            Outcome::Cancelled => Err("分身已停止，处理被取消".into()),
            Outcome::AgentUnavailable => Err(rec.error.unwrap_or_else(|| "本机 AI 不可用".into())),
        }
    }

    /// 消息里每个 Gitee PR 链接都查一遍状态、令牌和审查结果；没有链接为空。
    async fn check_prs(&self, cfg: &AppConfig, text: &str) -> Vec<PrCheck> {
        let mut out = Vec::new();
        for pr in pr_merge::gitee_prs(text) {
            out.push(self.check_pr(cfg, pr).await);
        }
        out
    }

    /// 查一个 PR 的状态、令牌和审查结果。
    async fn check_pr(&self, cfg: &AppConfig, pr: crate::dispatcher::pr_link::PrRef) -> PrCheck {
        let api = self.deps.pr_api.clone();
        let env = crate::pr_comment::token_env(&pr, cfg);
        let token = {
            let api = api.clone();
            blocking(move || Ok(api.token(&env))).await.ok().flatten()
        };
        let info = match &token {
            Some(t) => api.info(pr.clone(), t.clone()).await,
            None => Err(format!("没有配置 {}", crate::pr_comment::token_env(&pr, cfg))),
        };
        let review = {
            let pr = pr.clone();
            blocking(move || Ok(pr_merge::load_review(&pr))).await.ok().flatten()
        };
        let gate = pr_merge::gate(review.as_ref(), info.as_ref().map(|i| i.head_sha.as_str()).unwrap_or_default());
        PrCheck { pr, token, info, gate }
    }

    /// 合并前再查一次：PR 还开着、最新提交还是审查过的那个、审查仍然准入，再调接口合并。
    async fn merge_checked(&self, cfg: &AppConfig, pr: &crate::dispatcher::pr_link::PrRef, head_sha: &str) -> Result<(), String> {
        let c = self.check_pr(cfg, pr.clone()).await;
        let token = c.token.clone().ok_or_else(|| format!("没有配置 {}", crate::pr_comment::token_env(pr, cfg)))?;
        let info = c.info.clone()?;
        if !info.open {
            return Err("PR 已经不是打开状态（已合并或已关闭）".into());
        }
        if !head_sha.is_empty() && !info.head_sha.eq_ignore_ascii_case(head_sha) {
            return Err("审查之后 PR 又推了新提交，需要重新审查".into());
        }
        if !c.mergeable() {
            return Err(c.summary());
        }
        self.deps.pr_api.merge(pr.clone(), token).await
    }

    /// PR 自动化：返回 Some(新判定) 覆盖原判定；None 表示不介入。`blocked` 为不能自动执行的原因。
    async fn pr_automation(
        &self,
        cfg: &AppConfig,
        av: &AvatarConfig,
        c: &PrCheck,
        item: &mut AvatarItem,
        blocked: Option<&str>,
    ) -> Option<Decision> {
        let action = |kind: &str, note: String| PrAction {
            url: c.pr.url(),
            label: pr_merge::label(&c.pr),
            head_sha: c.head_sha(),
            kind: kind.to_string(),
            note,
        };
        if c.mergeable() {
            match av.automations.merge_pr {
                AutoLevel::Off => None,
                AutoLevel::Confirm => {
                    item.pr_actions.push(action("merge", c.summary()));
                    Some(Decision::Pending("审查已准入，等你点「合并并回复」".into()))
                }
                AutoLevel::Auto => {
                    if let Some(why) = blocked {
                        item.pr_actions.push(action("merge", c.summary()));
                        return Some(Decision::Pending(why.to_string()));
                    }
                    match self.merge_checked(cfg, &c.pr, &c.head_sha()).await {
                        Ok(()) => {
                            item.pr_actions.push(action("merged", format!("已合并 {}", pr_merge::label(&c.pr))));
                            item.writes.push(format!("合并了 PR {}", pr_merge::label(&c.pr)));
                            Some(Decision::Send)
                        }
                        Err(e) => {
                            item.pr_actions.push(action("merge", format!("自动合并失败：{e}")));
                            Some(Decision::Pending(format!("自动合并失败：{e}")))
                        }
                    }
                }
            }
        } else if c.needs_review() {
            match av.automations.ask_review {
                AutoLevel::Off => None,
                AutoLevel::Confirm => {
                    item.pr_actions.push(action("ask_review", c.summary()));
                    Some(Decision::Pending(format!("{} 要先审查，回复对方先提审，等你确认", pr_merge::label(&c.pr))))
                }
                AutoLevel::Auto if item.draft.trim().is_empty() => {
                    item.pr_actions.push(action("ask_review", c.summary()));
                    Some(Decision::Pending("AI 没有拟回复".into()))
                }
                AutoLevel::Auto => {
                    item.pr_actions.push(action("ask_review", c.summary()));
                    Some(match blocked {
                        Some(why) => Decision::Pending(why.to_string()),
                        None => Decision::Send,
                    })
                }
            }
        } else {
            // 审查没过 / 没令牌 / PR 已关：不改判定，只把情况挂在事项上给主人看
            let kind = if matches!(c.gate, pr_merge::Gate::Blocked { .. }) { "blocked" } else { "note" };
            item.pr_actions.push(action(kind, c.summary()));
            None
        }
    }

    /// 发出去并回读核对：私聊发到会话，群里回复原消息；幂等键由调用方给。
    async fn deliver(&self, item: &AvatarItem, text: &str, idem: &str) -> SendOutcome {
        let lark = self.deps.lark.clone();
        let p2p = item.chat_type == "p2p";
        let target = if p2p { item.chat_id.clone() } else { item.root_msg_id.clone() };
        let (body, key) = (text.to_string(), idem.to_string());
        // 发送前就登记正文：发送期间轮询读到这条（还没拿到 msg_id）也能认出是自己发的
        self.begin_send(&item.chat_id, text);
        let sent = blocking(move || if p2p { lark.send(&target, &body, &key) } else { lark.reply(&target, &body, &key) }).await;
        self.finish_send(&item.chat_id, text);
        let sent_id = match sent {
            Ok(id) => id,
            Err(e) => return Err((None, format!("发送失败：{e}"))),
        };
        self.remember_sent(&sent_id);
        let lark = self.deps.lark.clone();
        let sid = sent_id.clone();
        match blocking(move || lark.message_text(&sid)).await {
            Ok(back) if back.trim() == text.trim() => Ok(sent_id),
            Ok(_) => Err((Some(sent_id), "回读内容不一致".into())),
            Err(e) => Err((Some(sent_id), format!("回读失败：{e}"))),
        }
    }

    /// 人工结束一条事项（忽略 / 我自己回了）。
    fn finish_item(&self, id: &str, status: ItemStatus, reason: &str) -> Result<AvatarItem, String> {
        let mut item = self.deps.store.get_item(id)?.ok_or_else(|| "找不到这条事项".to_string())?;
        if !matches!(item.status, ItemStatus::Pending | ItemStatus::Failed | ItemStatus::SendError) {
            return Err("这条事项已经处理完了".into());
        }
        item.status = status;
        item.reason = reason.to_string();
        item.decided_at = Some(self.now());
        self.save(&item);
        Ok(item)
    }
}

/// 手动发送前的状态检查：待确认、处理失败、发送失败（还没发出去）的可以发；
/// 发出去了但回读不一致的（有 sent_msg_id）不许直接重发，免得对方收到两条。
fn check_sendable(item: &AvatarItem) -> Result<(), String> {
    match item.status {
        ItemStatus::Pending | ItemStatus::Failed => Ok(()),
        ItemStatus::SendError if item.sent_msg_id.is_none() => Ok(()),
        ItemStatus::SendError => Err("这条已经发出过（回读不一致），请到飞书核对后再处理".into()),
        _ => Err("这条事项已经处理完了".into()),
    }
}

/// 凭据值至少这么长才检查（太短的容易误伤正常文字）。
const CRED_MIN_LEN: usize = 8;

/// 把文本里出现的凭据值换成「***」；有替换返回 true。
fn mask_creds(text: &mut String, creds: &[String]) -> bool {
    let mut hit = false;
    for c in creds.iter().map(|c| c.trim()).filter(|c| c.len() >= CRED_MIN_LEN) {
        if text.contains(c) {
            *text = text.replace(c, "***");
            hit = true;
        }
    }
    hit
}

/// 按发送结果更新事项：成功标 `ok`，失败标「发送异常」。
fn apply_send(item: &mut AvatarItem, r: SendOutcome, ok: ItemStatus, now: i64) {
    item.decided_at = Some(now);
    match r {
        Ok(id) => {
            item.status = ok;
            item.sent_msg_id = Some(id);
            item.reason.clear();
        }
        Err((id, reason)) => {
            item.status = ItemStatus::SendError;
            item.sent_msg_id = id;
            item.reason = reason;
        }
    }
}

impl AvatarService {
    pub fn new(deps: AvatarDeps) -> Self {
        AvatarService {
            inner: Arc::new(Inner {
                deps,
                status: Mutex::new(AvatarStatus::default()),
                debouncer: Mutex::new(Debouncer::new()),
                cfg: Mutex::new(None),
                owner: Mutex::new(String::new()),
                sessions: Mutex::new(HashMap::new()),
                chat_locks: Mutex::new(HashMap::new()),
                sending: Mutex::new(HashSet::new()),
                sent_ids: Mutex::new(HashSet::new()),
                outgoing: Mutex::new(HashMap::new()),
                run: Mutex::new(None),
                lifecycle: Mutex::new(()),
                cleaned: AtomicBool::new(false),
                owner_retry_base_ms: AtomicU64::new(OWNER_RETRY_BASE_MS),
            }),
        }
    }

    /// 按配置启动；没有分身配置或模式为关闭时只停掉已在跑的，不启动。必须在 tokio 运行时里调用。
    pub fn start(&self, cfg: &AppConfig) -> Result<(), String> {
        let _g = lock(&self.inner.lifecycle);
        self.start_locked(cfg)
    }

    /// 持有 lifecycle 锁时调用。
    fn start_locked(&self, cfg: &AppConfig) -> Result<(), String> {
        self.stop_locked();
        // 关闭时也记下配置：发送前判断不发的原因（已关闭 / 重启中）要看它
        *lock(&self.inner.cfg) = Some(Arc::new(cfg.clone()));
        let Some(av) = cfg.avatar.as_ref() else { return Ok(()) };
        // 上次客户端退出时还在处理的事项不会再有结果：只在本进程第一次启动时清理一次
        // （之后的重启里，正在跑的事项由各自的任务收尾）。关闭模式启动也要清理，不然一直显示「处理中」。
        if !self.inner.cleaned.swap(true, Ordering::SeqCst) {
            if let Err(e) = self.inner.deps.store.fail_processing("客户端退出，处理中断", self.inner.now()) {
                eprintln!("分身：清理中断的事项失败：{e}");
            }
        }
        if av.mode == AvatarMode::Off {
            self.inner.set_status(|s| s.mode = AvatarMode::Off);
            return Ok(());
        }
        let rt = tokio::runtime::Handle::try_current().map_err(|_| "分身服务需要在异步运行时里启动".to_string())?;
        let transport = (self.inner.deps.transport)(&av.bot)?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let cancel = CancellationToken::new();
        *lock(&self.inner.cfg) = Some(Arc::new(cfg.clone()));
        *lock(&self.inner.run) = Some(Running { stop: stop_tx, cancel: cancel.clone() });
        let mode = av.mode;
        self.inner.set_status(|s| {
            *s = AvatarStatus { running: true, mode, ..AvatarStatus::default() };
        });
        let inner = self.inner.clone();
        let watch_p2p = av.watch_p2p;
        rt.spawn(async move { inner.boot(transport, watch_p2p, stop_rx, cancel).await });
        Ok(())
    }

    /// 停掉长连接、轮询器和定时任务；正在跑的 AI 被取消（事项记为处理失败），已跑完待发送的转待确认。
    /// 注意：合并器里还没到 20 秒安静期、尚未登记成事项的消息会直接丢弃（不补处理）。
    pub fn stop(&self) {
        let _g = lock(&self.inner.lifecycle);
        self.stop_locked();
    }

    /// 持有 lifecycle 锁时调用。
    fn stop_locked(&self) {
        if let Some(r) = lock(&self.inner.run).take() {
            let _ = r.stop.send(true);
            r.cancel.cancel();
        }
        lock(&self.inner.debouncer).pending.clear();
        self.inner.set_status(|s| {
            s.running = false;
            s.bot_connected = false;
        });
    }

    /// 模式或配置变了：先停再按新配置启动。
    pub fn restart(&self, cfg: &AppConfig) -> Result<(), String> {
        let _g = lock(&self.inner.lifecycle);
        self.start_locked(cfg)
    }

    /// 手动发送。`text` 和草稿不同就记为改过；成功标「确认后发送」，回读不一致标「发送异常」并返回 Err。
    pub async fn send_item(&self, id: &str, text: &str) -> Result<AvatarItem, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("回复内容不能为空".into());
        }
        let inner = &self.inner;
        let item = inner.deps.store.get_item(id)?.ok_or_else(|| "找不到这条事项".to_string())?;
        check_sendable(&item)?;
        if !lock(&inner.sending).insert(id.to_string()) {
            return Err("这条正在发送，请稍候".into());
        }
        // 保存完成后才移除发送中标记
        let r = self.send_item_locked(id, text).await;
        lock(&inner.sending).remove(id);
        r
    }

    /// 持有发送中标记时执行：重新读库确认还能发，发送、回读、保存。
    async fn send_item_locked(&self, id: &str, text: &str) -> Result<AvatarItem, String> {
        let inner = &self.inner;
        let mut item = inner.deps.store.get_item(id)?.ok_or_else(|| "找不到这条事项".to_string())?;
        check_sendable(&item)?;
        // 每次手动发送用新的幂等键：上一次发送失败时重发不会被飞书当成重复请求吞掉。
        let idem = format!("{}-{}", item.id, inner.now());
        let r = inner.deliver(&item, text, &idem).await;
        item.edited = text != item.draft.trim();
        item.final_text = text.to_string();
        apply_send(&mut item, r, ItemStatus::Sent, inner.now());
        inner.save(&item);
        if item.status == ItemStatus::SendError {
            return Err(item.reason.clone());
        }
        Ok(item)
    }

    /// 「合并并回复」：把待合并的 PR 逐个合并（合并前再核对一遍 PR 和审查），全部成功后照手动发送的流程发出回复。
    /// 有合并失败的就不发回复；已合上的记为已合并，再点只合剩下的。
    pub async fn merge_item(&self, id: &str, text: &str) -> Result<AvatarItem, String> {
        let inner = &self.inner;
        let mut item = inner.deps.store.get_item(id)?.ok_or_else(|| "找不到这条事项".to_string())?;
        check_sendable(&item)?;
        let todo: Vec<usize> = (0..item.pr_actions.len()).filter(|&i| item.pr_actions[i].kind == "merge").collect();
        if todo.is_empty() {
            return Err("这条不是待合并的 PR".into());
        }
        let cfg = lock(&inner.cfg).clone().ok_or("分身还没启动")?;
        if !lock(&inner.sending).insert(id.to_string()) {
            return Err("这条正在处理，请稍候".into());
        }
        let mut errs: Vec<String> = Vec::new();
        for i in todo {
            let act = item.pr_actions[i].clone();
            let merged = match pr_merge::first_gitee_pr(&act.url) {
                Some(pr) => inner.merge_checked(&cfg, &pr, &act.head_sha).await,
                None => Err("PR 链接不对".into()),
            };
            match merged {
                Ok(()) => {
                    item.pr_actions[i] = PrAction { kind: "merged".into(), note: format!("已合并 {}", act.label), ..act.clone() };
                    item.writes.push(format!("合并了 PR {}", act.label));
                }
                Err(e) => {
                    item.pr_actions[i].note = format!("合并失败：{e}");
                    errs.push(if item.pr_actions.len() > 1 { format!("{}：{e}", act.label) } else { e });
                }
            }
        }
        lock(&inner.sending).remove(id);
        inner.save(&item);
        if !errs.is_empty() {
            return Err(format!("合并失败：{}", errs.join("；")));
        }
        if text.trim().is_empty() {
            return inner.finish_item(id, ItemStatus::Sent, "已合并，没有回复");
        }
        self.send_item(id, text).await
    }

    pub fn ignore_item(&self, id: &str) -> Result<AvatarItem, String> {
        self.inner.finish_item(id, ItemStatus::Ignored, "你选择了忽略")
    }

    pub fn self_reply_item(&self, id: &str) -> Result<AvatarItem, String> {
        self.inner.finish_item(id, ItemStatus::SelfReplied, "你标记为自己已回复")
    }

    /// 只换配置（如分类自动开关），不重启长连接和轮询器；没在运行时什么也不做。
    pub fn reload_config(&self, cfg: &AppConfig) {
        let _g = lock(&self.inner.lifecycle);
        if lock(&self.inner.run).is_some() {
            *lock(&self.inner.cfg) = Some(Arc::new(cfg.clone()));
        }
    }

    pub fn status(&self) -> AvatarStatus {
        lock(&self.inner.status).clone()
    }
}

/// 多个 PR 各自的判定合起来：全部是直接发才发；否则等确认，原因去重后用「；」连起来。
fn combine_decisions(decided: Vec<Decision>) -> Decision {
    let mut reasons: Vec<String> = Vec::new();
    for d in decided {
        if let Decision::Pending(r) = d
            && !reasons.contains(&r)
        {
            reasons.push(r);
        }
    }
    if reasons.is_empty() { Decision::Send } else { Decision::Pending(reasons.join("；")) }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
