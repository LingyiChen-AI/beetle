//! 机器人生命周期：每个机器人一条飞书长连接 + 一个运行队列，收到的消息经
//! `dispatcher::decide` → 队列 → `runner::run_once`，结果回复到触发消息下。
//!
//! 稳定性要点（旧 bridge 的核心故障）：
//! - 启动时只取 App Secret 建连接，**不做 Agent 预检**；Agent 不可用只让那一次运行失败并在群里提示，连接不受影响。
//! - 断线重连由传输层负责（1s 起翻倍、上限 60s）；这里只做状态显示：断线期间显示「连接中」，
//!   连续 5 次失败才显示「异常：连接失败，正在重试：<原因>」，但不停止重试；连上后回到「运行中」。
//! - 飞书应用被删除 → 「异常：飞书应用已被删除」，连接结束。
//! - 每个机器人一个 tokio 任务持有 `watch` 停止信号；`stop` 发信号、取消该机器人还在排队 / 运行的任务。
//!
//! 运行记录：消息入队时先插一条 `Queued` 记录（界面能看到、能按 run_id 取消），开始运行后由 runner 接管同一 id。
//! 排队中被取消的任务不会执行，直接回 `CANCELLED` 文案并把记录标为已取消。
//! 「处理中」表情在入队时加，任务从任何路径结束时统一移除。
//! 只有机器人主人能让机器人接入新群（`decide_all` 判断），自动接入的群默认仅主人可触发。
//! 代码审查机器人（模板 `code-review`）：群里贴 PR 链接也能触发（每个链接一次运行，同一 PR 审查进行中不重复开审，审完可马上复审）；
//! 最终回复按约定 JSON 解析，渲染成飞书卡片回复并保存本轮结果（下一轮增量复审用），解析不了退回发纯文本。
//! 所有配置写入都走 `config::update`（进程级锁内重读 → 修改 → 保存），不会和界面的保存互相覆盖。
//! 客户端启动时（`Supervisor::new`）把上次遗留的排队 / 运行中记录标为失败「客户端退出，运行中断」，并清理 30 天前的记录与原始日志。
//!
//! `Supervisor::new` 必须在 tokio 运行时内调用（记下当前运行时句柄，之后的方法可以在任意线程调用）。

use crate::choice::{self, CardState, ChoiceRecord, ChoiceRequest, Claim};
use crate::materials::{self, Materials};
use crate::agent::{AgentEngine, PromptContext, claude::Claude, codex::Codex};
use crate::dispatcher::queue::{Executor, Queue};
use crate::dispatcher::pr_link::{self, PrDedupe, PrRef};
use crate::pr_comment::CommentOutcome;
use crate::dispatcher::{AgentNoticeThrottle, Decision, Dedupe, Job, append_quoted_prs, attach_resume, copy, decide_all, topic_without_link, wants_quoted_prs};
use crate::feishu::lark_cli::{LarkOps, SystemLark};
use crate::feishu::transport::{self, CardAction, Client, Config, IncomingMessage, MediaRef, SentMessage, Status};
use crate::onboard;
use crate::review_card;
use crate::runner::{self, RunInput, RunnerDeps};
use crate::store::config::{self, AppConfig, Bot, Engine, Group, Trigger};
use crate::store::runs::{RunRecord, RunStatus, RunStore, StepRecord};
use crate::store::secrets;
use crate::workspace::Interpreters;
use futures_util::future::BoxFuture;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// 对外事件名（Task 12 用 `app.emit(名字, 载荷)` 发给前端）。
pub const EVENT_BOT_STATE: &str = "bot-state";
pub const EVENT_RUN_UPDATED: &str = "run-updated";
pub const EVENT_RUN_STEP: &str = "run-step";

/// 上次客户端退出时还没结束的运行，启动时统一标成这个失败原因。
pub const INTERRUPTED: &str = "客户端退出，运行中断";
/// 主人私聊自测时使用的虚拟群名（不登记进配置）。
pub const P2P_GROUP_NAME: &str = "私聊自测";

const DEDUPE_CAP: usize = 4096;
/// 连续失败多少次后状态显示为异常。
const FAILS_BEFORE_ERROR: u32 = 5;
const LOG_RETENTION_DAYS: u32 = config::DEFAULT_LOG_RETENTION_DAYS;
/// 可重试的运行（本次启动后收到的消息）最多记多少条。
const RECENT_CAP: usize = 4096;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "lowercase")]
pub enum BotState {
    Stopped,
    Connecting,
    Running,
    Error(String),
}

/// `bot-state` 事件载荷。
#[derive(Debug, Clone, Serialize)]
pub struct BotStateEvent {
    pub bot_id: String,
    pub state: BotState,
}

/// `run-updated` 事件载荷。
#[derive(Debug, Clone, Serialize)]
pub struct RunUpdatedEvent {
    pub run: RunRecord,
}

/// `run-step` 事件载荷。
#[derive(Debug, Clone, Serialize)]
pub struct RunStepEvent {
    pub step: StepRecord,
}

/// 事件出口。测试里记录下来，Task 12 用 Tauri `AppHandle::emit` 实现。实现必须很快返回、不阻塞。
pub trait EventSink: Send + Sync {
    fn bot_state(&self, event: BotStateEvent);
    fn run_updated(&self, event: RunUpdatedEvent);
    fn run_step(&self, event: RunStepEvent);
}

/// 启动前的环境检查：参数为机器人 id，返回 Err（中文原因）时不启动。生产用 `envcheck::ensure_ready`。
pub type EnvGate = dyn Fn(&str) -> Result<(), String> + Send + Sync;

pub type MessageHandler = Box<dyn Fn(IncomingMessage) -> bool + Send + Sync>;
/// 卡片点击：返回要带给飞书的应答（提示、新卡片）。必须很快返回。
pub type CardHandler = Box<dyn Fn(CardAction) -> Option<serde_json::Value> + Send + Sync>;
pub type StatusHandler = Box<dyn Fn(Status) + Send + Sync>;

/// 传输层抽象：生产用 `FeishuTransport`（包 `feishu::transport::Client`），测试用假实现。
/// 方法返回 `BoxFuture` 以便作为 `dyn Transport` 使用。
pub trait Transport: Send + Sync {
    /// 一直运行到 `stop` 变为 true（或飞书应用被删除）。内部自行断线重连，并通过 `on_status` 报告。
    /// `on_message` 必须立即返回（只入队），返回值表示是否接收（true = 向飞书确认）。
    fn run(&self, stop: watch::Receiver<bool>, on_message: MessageHandler, on_card: CardHandler, on_status: StatusHandler) -> BoxFuture<'_, ()>;
    /// 回复一条消息，返回新消息的 message_id。
    fn reply<'a>(&'a self, message_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<Option<String>, String>>;
    /// 用消息卡片回复，返回新消息的 message_id。默认不支持（调用方退回发纯文本）。
    fn reply_card<'a>(&'a self, _message_id: &'a str, _card: &'a serde_json::Value) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err("传输层不支持卡片消息".to_string()) })
    }
    /// 之后对这条消息的所有回复都收进它的话题。默认什么都不做（照常回复）。
    fn use_topic(&self, _message_id: &str) {}
    /// 以话题形式回复文字。默认退回普通回复。
    fn reply_in_thread<'a>(&'a self, message_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        self.reply(message_id, text)
    }
    /// 以话题形式用卡片回复：原消息还没有话题就开一个。默认不支持（调用方退回普通回复）。
    fn reply_card_in_thread<'a>(&'a self, _message_id: &'a str, _card: &'a serde_json::Value) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err("传输层不支持话题回复".to_string()) })
    }
    /// 上传并用文件消息回复，返回新消息的 message_id。默认不支持。
    fn reply_file<'a>(&'a self, _message_id: &'a str, _file_name: &'a str, _bytes: &'a [u8]) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err("传输层不支持文件消息".to_string()) })
    }
    /// 上传 mp4 并用视频消息回复（可带封面），返回新消息的 message_id。默认不支持（调用方退回发文件）。
    fn reply_video<'a>(
        &'a self,
        _message_id: &'a str,
        _file_name: &'a str,
        _bytes: &'a [u8],
        _cover: Option<(&'a str, &'a [u8])>,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err(VIDEO_UNSUPPORTED.to_string()) })
    }
    /// 加「处理中」表情，返回 reaction_id；失败返回 None。
    fn add_working_reaction<'a>(&'a self, message_id: &'a str) -> BoxFuture<'a, Option<String>>;
    fn remove_working_reaction<'a>(&'a self, message_id: &'a str, reaction_id: &'a str) -> BoxFuture<'a, ()>;
    /// 会话成员（open_id, 名字），私聊被拒时取对方名字用。默认不支持。
    fn chat_members<'a>(&'a self, _chat_id: &'a str) -> BoxFuture<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(async { Err("传输层不支持读成员".to_string()) })
    }
    /// 上传消息用的图片，返回 image_key。
    fn upload_image<'a>(&'a self, _name: &'a str, _bytes: &'a [u8]) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async { Err("传输层不支持上传图片".to_string()) })
    }
    /// 读一条消息；已撤回返回 None。
    fn message<'a>(&'a self, _message_id: &'a str) -> BoxFuture<'a, Result<Option<SentMessage>, String>> {
        Box::pin(async { Err("传输层不支持读消息".to_string()) })
    }
    /// 读群 / 话题里一段时间内的消息。
    fn recent_messages<'a>(&'a self, _thread: Option<&'a str>, _chat_id: &'a str, _from_ms: i64, _to_ms: i64) -> BoxFuture<'a, Result<Vec<SentMessage>, String>> {
        Box::pin(async { Err("传输层不支持读消息".to_string()) })
    }
    /// 下载消息里的图片 / 视频到文件，返回字节数。
    fn download<'a>(&'a self, _m: &'a MediaRef, _dest: &'a std::path::Path, _max: u64) -> BoxFuture<'a, Result<u64, String>> {
        Box::pin(async { Err("传输层不支持下载".to_string()) })
    }
}

/// 按机器人配置建传输层（生产实现在这里读 App Secret）。
pub type TransportFactory = Arc<dyn Fn(&Bot) -> Result<Arc<dyn Transport>, String> + Send + Sync>;

/// 生产传输层。
pub struct FeishuTransport(pub Client);

impl Transport for FeishuTransport {
    fn run(&self, stop: watch::Receiver<bool>, on_message: MessageHandler, on_card: CardHandler, on_status: StatusHandler) -> BoxFuture<'_, ()> {
        Box::pin(self.0.run(stop, on_message, on_card, on_status))
    }

    fn reply<'a>(&'a self, message_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply(message_id, text))
    }

    fn reply_in_thread<'a>(&'a self, message_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply_in_thread(message_id, text))
    }

    fn use_topic(&self, message_id: &str) {
        self.0.use_topic(message_id);
    }

    fn reply_card<'a>(&'a self, message_id: &'a str, card: &'a serde_json::Value) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply_card(message_id, card))
    }

    fn reply_card_in_thread<'a>(&'a self, message_id: &'a str, card: &'a serde_json::Value) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply_card_in_thread(message_id, card))
    }

    fn reply_file<'a>(&'a self, message_id: &'a str, file_name: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply_file(message_id, file_name, bytes))
    }

    fn reply_video<'a>(
        &'a self,
        message_id: &'a str,
        file_name: &'a str,
        bytes: &'a [u8],
        cover: Option<(&'a str, &'a [u8])>,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(self.0.reply_video(message_id, file_name, bytes, cover))
    }

    fn add_working_reaction<'a>(&'a self, message_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(self.0.working_reaction(message_id))
    }

    fn remove_working_reaction<'a>(&'a self, message_id: &'a str, reaction_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(self.0.remove_working_reaction(message_id, reaction_id))
    }

    fn chat_members<'a>(&'a self, chat_id: &'a str) -> BoxFuture<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(self.0.chat_members(chat_id))
    }

    fn upload_image<'a>(&'a self, name: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(self.0.upload_image(name, bytes))
    }

    fn message<'a>(&'a self, message_id: &'a str) -> BoxFuture<'a, Result<Option<SentMessage>, String>> {
        Box::pin(self.0.message(message_id))
    }

    fn recent_messages<'a>(&'a self, thread: Option<&'a str>, chat_id: &'a str, from_ms: i64, to_ms: i64) -> BoxFuture<'a, Result<Vec<SentMessage>, String>> {
        Box::pin(self.0.recent_messages(thread, chat_id, from_ms, to_ms))
    }

    fn download<'a>(&'a self, m: &'a MediaRef, dest: &'a std::path::Path, max: u64) -> BoxFuture<'a, Result<u64, String>> {
        Box::pin(self.0.download(m, dest, max))
    }
}

/// 生产用传输层工厂：从系统凭据库取 App Secret，建飞书客户端。
pub fn feishu_transport() -> TransportFactory {
    Arc::new(|bot: &Bot| {
        let app_secret = secrets::app_secret(&bot.app_id)?;
        let client = Client::new(Config { app_id: bot.app_id.clone(), app_secret });
        Ok(Arc::new(FeishuTransport(client)) as Arc<dyn Transport>)
    })
}

/// 审 PR 的最终回复不是约定格式时，续会话让模型修复的次数。
pub const REVIEW_REPAIR_ATTEMPTS: u32 = 2;

/// 通用 Markdown 卡片（飞书 Card JSON 2.0）单条内容字节上限（飞书卡片整体上限 30 KB，留余量防拒收）。
const MARKDOWN_CARD_MAX_BYTES: usize = 28_000;

/// 构造飞书 Card JSON 2.0 通用 Markdown 卡片（支持标题、加粗、列表、代码块、链接与原生表格）。
pub fn markdown_card(text: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": "2.0",
        "config": {
            "wide_screen_mode": true,
            "update_multi": true
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": text
                }
            ]
        }
    })
}

/// 修复审查结果的追加指令（续上一轮会话发给模型）。
pub fn review_repair_prompt(err: &str) -> String {
    format!(
        "你上一条最终回复不是约定格式的审查结果（{err}），客户端没法把它发到群里。\n\
         如果之前开的子任务被中止了或还没有结果，就自己把剩下的审查做完（不要再开后台任务，也不要等别人）。\n\
         然后严格按工作目录里 CLAUDE.md / AGENTS.md 约定的格式，只输出那一个审查结果 JSON，前后不要有任何其它文字。"
    )
}


pub struct SupervisorDeps {
    pub runner: Arc<RunnerDeps>,
    pub transport: TransportFactory,
    pub lark: Arc<dyn LarkOps>,
    pub events: Arc<dyn EventSink>,
    /// 代码审查结果同步到 PR 评论（测试里换成假的）。
    pub pr_comment: crate::pr_comment::PrCommentFn,
}

impl SupervisorDeps {
    /// 生产依赖：Claude / Codex 两个引擎、按 PATH 与常见目录找命令、飞书传输层、本机 lark-cli。
    pub fn production(store: Arc<RunStore>, interpreters: Interpreters, events: Arc<dyn EventSink>) -> Self {
        let mut engines: HashMap<Engine, Arc<dyn AgentEngine>> = HashMap::new();
        engines.insert(Engine::Claude, Arc::new(Claude));
        engines.insert(Engine::Codex, Arc::new(Codex));
        engines.insert(Engine::Agy, Arc::new(crate::agent::agy::Agy));
        engines.insert(Engine::Dsh, Arc::new(crate::agent::dsh::Dsh));
        SupervisorDeps {
            runner: Arc::new(RunnerDeps { store, engines, locate: Arc::new(runner::find_engine), interpreters }),
            transport: feishu_transport(),
            lark: Arc::new(SystemLark),
            events,
            pr_comment: crate::pr_comment::production(),
        }
    }
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

struct Inner {
    deps: SupervisorDeps,
    rt: Handle,
    bots: Mutex<HashMap<String, Arc<BotRuntime>>>,
    states: Mutex<HashMap<String, BotState>>,
    /// 串行化状态事件的发出（不在 states 锁内发）。
    emit: Mutex<()>,
    owner: Mutex<Option<String>>,
    owner_fetching: AtomicBool,
    throttle: Mutex<AgentNoticeThrottle>,
    recent: Mutex<Recent>,
}

/// 一个运行中的机器人。队列只在这里和连接任务里持有，停止后随之释放。
struct BotRuntime {
    shared: Arc<BotShared>,
    queue: Queue,
    stop_tx: watch::Sender<bool>,
}

/// 连接回调和执行器共用的机器人状态（不含队列，避免引用环）。
struct BotShared {
    bot_id: String,
    transport: Arc<dyn Transport>,
    stopped: AtomicBool,
    failures: AtomicU32,
    dedupe: Mutex<Dedupe>,
    /// 同一 PR 审查进行中不重复开审（贴 PR 链接触发时用）。运行结束就放开。
    prs: Mutex<PrDedupe>,
    /// 已提交、还没结束的运行 id。`stop` 在这把锁内置 `stopped`，`submit` 在这把锁内检查 `stopped` 并入队，
    /// 保证 stop 之后不会再有新运行入队，且 stop 时取到的 id 都已在队列里。
    active: Mutex<HashSet<String>>,
    /// 「处理中」表情，键 run_id。入队时异步加，任务结束（任何路径）时移除。
    reactions: Mutex<HashMap<String, Reaction>>,
    /// 执行器已开始处理的运行 id（区分「排队中被取消」和「执行中异常」）。
    started: Mutex<HashSet<String>>,
    /// 开了「排队 / 开始提示」的机器人：入队前先放一个接收端，提交后告诉执行器要不要说「开始制作」。
    /// 先放后提交，执行器什么时候开始都拿得到结论，不会漏发；结论里带着排队提示的发送任务，开始提示等它发完再发。
    notices: Mutex<HashMap<String, tokio::sync::oneshot::Receiver<Option<StartNotice>>>>,
    /// 最近一次读成功的配置，读配置失败时兜底。
    last_cfg: Mutex<AppConfig>,
}

/// 排过队的运行开始时要发的提示。
struct StartNotice {
    message_id: String,
    text: String,
    /// 排队提示的发送任务：先等它发完，保证群里「排队中」在「开始制作」前面。
    queued_sent: tokio::task::JoinHandle<()>,
}

/// 表情状态：加表情的请求可能比任务结束还晚返回，所以要区分。
enum Reaction {
    /// 正在加
    Pending,
    /// 已加上
    Added(String),
    /// 任务已结束、表情还没加上：加上后立即移除
    Finished,
}

#[derive(Default)]
struct Recent {
    /// run_id → 当时的任务
    map: HashMap<String, Job>,
    order: VecDeque<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(text: impl AsRef<str>) {
    eprintln!("beetle: {}", text.as_ref());
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 消息时间（本地时区）；没有时间戳时用当前时间。
fn format_time(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let t = (ms > 0).then(|| Local.timestamp_millis_opt(ms).single()).flatten().unwrap_or_else(Local::now);
    t.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn find_bot(cfg: &AppConfig, bot_id: &str) -> Option<Bot> {
    cfg.bots.iter().find(|b| b.id == bot_id).cloned()
}

/// 主人私聊用的虚拟群：不登记进配置，不建文档；全部项目可查，默认项目优先，由 AI 按问题定位项目。
fn p2p_group(cfg: &AppConfig, chat_id: &str) -> Group {
    Group {
        chat_id: chat_id.to_string(),
        name: P2P_GROUP_NAME.to_string(),
        slug: format!("p2p-{}", onboard::chat_tail(chat_id, 8)),
        projects: cfg.default_projects.clone(),
        doc_url: None,
        trigger: Trigger::Owner,
        all_projects: true,
        bot_trigger_keywords: Vec::new(),
        notify_only: false,
    }
}

/// 排队记录上显示的群名。
fn group_label(bot: &Bot, msg: &IncomingMessage) -> String {
    if !msg.is_group {
        return P2P_GROUP_NAME.to_string();
    }
    bot.groups
        .iter()
        .find(|g| g.chat_id == msg.chat_id)
        .map(|g| g.name.clone())
        .unwrap_or_else(|| "未登记的群".to_string())
}

impl BotShared {
    fn config(&self) -> AppConfig {
        match config::load() {
            Ok(c) => {
                *lock(&self.last_cfg) = c.clone();
                c
            }
            Err(e) => {
                log(format!("读取配置失败，沿用上一次的配置：{e}"));
                lock(&self.last_cfg).clone()
            }
        }
    }
}

impl Supervisor {
    /// 必须在 tokio 运行时内调用。顺带清理上次遗留的运行记录和 30 天前的日志。
    pub fn new(deps: SupervisorDeps) -> Self {
        let store = &deps.runner.store;
        match store.fail_unfinished(INTERRUPTED) {
            Ok(0) => {}
            Ok(n) => log(format!("{n} 条上次未结束的运行已标为失败（{INTERRUPTED}）")),
            Err(e) => log(format!("标记遗留运行失败：{e}")),
        }
        let cfg = config::load().ok();
        // 日志保留天数在「设置 → 运行」里可改；读不到配置时按默认 30 天。
        let retention = cfg.as_ref().map_or(LOG_RETENTION_DAYS, |c| c.log_retention_days());
        if let Err(e) = store.purge_older_than(retention) {
            log(format!("清理旧运行记录失败：{e}"));
        }
        runner::purge_raw_logs(retention);
        // 过期的 PR 检出目录：启动时清一次，之后每天清一次（后台线程，不拖慢启动）
        crate::code_cache::start_daily_purge();
        choice::purge();
        // 内存里的主人身份是 union_id（跨应用一致）；open_id 只给脚本里的 lark-cli 比对用。
        let owner = cfg.and_then(|c| c.owner_union_id);
        Supervisor {
            inner: Arc::new(Inner {
                deps,
                rt: Handle::current(),
                bots: Mutex::new(HashMap::new()),
                states: Mutex::new(HashMap::new()),
                emit: Mutex::new(()),
                owner: Mutex::new(owner),
                owner_fetching: AtomicBool::new(false),
                throttle: Mutex::new(AgentNoticeThrottle::new()),
                recent: Mutex::new(Recent::default()),
            }),
        }
    }

    /// 机器人的连接任务是否还在（运行中、连接中，或「异常：连接失败，正在重试」时都为 true）。
    pub fn is_alive(&self, bot_id: &str) -> bool {
        lock(&self.inner.bots).contains_key(bot_id)
    }

    /// 先过环境检查再启动（界面、托盘、开机自启共用）。`gate` 返回 Err 时不启动：
    /// 机器人没在运行就把状态标为异常（原因 = 缺的环境项），让托盘 / 列表能看到为什么没起来。
    pub fn start_checked(&self, bot_id: &str, gate: &EnvGate) -> Result<(), String> {
        if let Err(e) = gate(bot_id) {
            if !self.is_alive(bot_id) {
                self.inner.set_state(bot_id, BotState::Error(e.clone()));
            }
            return Err(e);
        }
        self.start(bot_id)
    }

    /// 启动机器人：取 App Secret、建连接，立即返回（状态先是「连接中」）。已在运行（连接中 / 运行中）则什么都不做；
    /// 处于「异常：连接失败，正在重试」时先停掉旧连接再重新建立（立即重连，而不是空操作）。
    /// 取不到密钥 / 找不到机器人返回中文错误（取不到密钥时状态为异常）。
    pub fn start(&self, bot_id: &str) -> Result<(), String> {
        let inner = &self.inner;
        if lock(&inner.bots).contains_key(bot_id) {
            if !matches!(inner.state(bot_id), BotState::Error(_)) {
                return Ok(());
            }
            log(format!("机器人 {bot_id} 处于异常重试中，先停止旧连接再重新启动"));
            self.stop(bot_id);
        }
        let cfg = config::load()?;
        let bot = find_bot(&cfg, bot_id).ok_or_else(|| format!("找不到机器人 {bot_id}"))?;
        inner.ensure_owner(&cfg);
        let transport = match (inner.deps.transport)(&bot) {
            Ok(t) => t,
            Err(e) => {
                inner.set_state(bot_id, BotState::Error(e.clone()));
                return Err(e);
            }
        };
        let shared = Arc::new(BotShared {
            bot_id: bot_id.to_string(),
            transport,
            stopped: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            dedupe: Mutex::new(Dedupe::new(DEDUPE_CAP)),
            prs: Mutex::new(PrDedupe::new()),
            active: Mutex::new(HashSet::new()),
            reactions: Mutex::new(HashMap::new()),
            started: Mutex::new(HashSet::new()),
            notices: Mutex::new(HashMap::new()),
            last_cfg: Mutex::new(cfg),
        });
        let weak = Arc::downgrade(inner);
        let queue = Queue::new(bot.concurrency, executor(weak.clone(), shared.clone()));
        let (stop_tx, stop_rx) = watch::channel(false);
        {
            let mut bots = lock(&inner.bots);
            if bots.contains_key(bot_id) {
                return Ok(());
            }
            bots.insert(bot_id.to_string(), Arc::new(BotRuntime { shared: shared.clone(), queue: queue.clone(), stop_tx }));
        }
        inner.set_bot_state(&shared, BotState::Connecting);

        let card_queue = queue.clone();
        let on_message: MessageHandler = {
            let (weak, shared) = (weak.clone(), shared.clone());
            Box::new(move |msg| {
                if let Some(inner) = weak.upgrade()
                    && !shared.stopped.load(Ordering::SeqCst)
                {
                    inner.on_message(&shared, &queue, msg);
                }
                // 不管处理结果都向飞书确认，否则会被反复重推。
                true
            })
        };
        let on_card: CardHandler = {
            let (weak, shared) = (weak.clone(), shared.clone());
            Box::new(move |action| {
                let inner = weak.upgrade().filter(|_| !shared.stopped.load(Ordering::SeqCst))?;
                inner.on_card(&shared, &card_queue, action)
            })
        };
        let on_status: StatusHandler = {
            let (weak, shared) = (weak.clone(), shared.clone());
            Box::new(move |status| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_status(&shared, status);
                }
            })
        };
        inner.rt.spawn(async move {
            let transport = shared.transport.clone();
            transport.run(stop_rx, on_message, on_card, on_status).await;
            let Some(inner) = weak.upgrade() else { return };
            {
                let mut bots = lock(&inner.bots);
                if bots.get(&shared.bot_id).is_some_and(|r| Arc::ptr_eq(&r.shared, &shared)) {
                    bots.remove(&shared.bot_id);
                }
            }
            // 不是 stop 引起的结束：应用被删时已是异常；其它意外结束也标异常，避免界面一直显示运行中。
            if !shared.stopped.load(Ordering::SeqCst) && !matches!(inner.state(&shared.bot_id), BotState::Error(_)) {
                inner.set_bot_state(&shared, BotState::Error("飞书连接意外结束".into()));
            }
        });
        Ok(())
    }

    /// 停止机器人：结束连接，取消它还在排队 / 运行的任务（群里回取消文案），状态变为已停止。
    pub fn stop(&self, bot_id: &str) {
        let runtime = lock(&self.inner.bots).remove(bot_id);
        if let Some(rt) = runtime {
            let ids: Vec<String> = {
                let active = lock(&rt.shared.active);
                rt.shared.stopped.store(true, Ordering::SeqCst);
                active.iter().cloned().collect()
            };
            let _ = rt.stop_tx.send(true);
            for id in ids {
                rt.queue.cancel(&id);
            }
        }
        self.inner.set_state(bot_id, BotState::Stopped);
    }

    pub fn state(&self, bot_id: &str) -> BotState {
        self.inner.state(bot_id)
    }

    /// 启动所有勾了「随客户端启动」的机器人（同样先过环境检查）；单个失败只记日志（状态里能看到原因）。
    pub fn start_autostart_bots(&self, gate: &EnvGate) {
        let cfg = match config::load() {
            Ok(c) => c,
            Err(e) => {
                log(format!("读取配置失败，未自动启动机器人：{e}"));
                return;
            }
        };
        for b in cfg.bots.iter().filter(|b| b.start_with_client) {
            if let Err(e) = self.start_checked(&b.id, gate) {
                log(format!("机器人 {} 自动启动失败：{e}", b.name));
            }
        }
    }

    /// 取消一次运行（运行中的结束进程树，排队中的直接移出队列）。找到并取消返回 true。
    pub fn cancel_run(&self, run_id: &str) -> bool {
        let bots: Vec<Arc<BotRuntime>> = lock(&self.inner.bots).values().cloned().collect();
        bots.iter().any(|rt| lock(&rt.shared.active).contains(run_id) && rt.queue.cancel(run_id))
    }

    /// 用同一条触发消息重新运行一次（生成新的运行记录）。只支持本次客户端启动后收到的消息，且机器人要在运行。
    pub fn retry_run(&self, run_id: &str) -> Result<(), String> {
        let inner = &self.inner;
        let Job { bot_id, msg, pr, choice, .. } = lock(&inner.recent)
            .map
            .get(run_id)
            .cloned()
            .ok_or_else(|| "只能重试本次客户端启动后收到的运行，请在群里重新 @ 机器人".to_string())?;
        let rt = lock(&inner.bots)
            .get(&bot_id)
            .cloned()
            .ok_or_else(|| "机器人没有在运行，请先启动机器人".to_string())?;
        let cfg = rt.shared.config();
        let bot = find_bot(&cfg, &bot_id).ok_or_else(|| format!("找不到机器人 {bot_id}"))?;
        let registered = bot.groups.iter().any(|g| g.chat_id == msg.chat_id);
        let job = Job {
            run_id: uuid::Uuid::new_v4().to_string(),
            bot_id,
            needs_onboard: msg.is_group && !registered && bot.auto_onboard,
            msg,
            resume: None,
            pr,
            // 点过卡片的运行重试时沿用当时的选择和素材，不再问一遍
            choice,
        };
        let job = if job.choice.is_some() { job } else { attach_resume(job, &bot, &inner.deps.runner.store) };
        inner.submit(&rt.shared, &rt.queue, &bot, job);
        Ok(())
    }
}

/// 任务结束时移除「处理中」表情；表情还在加的路上就标记一下，由加表情的任务加上后立即移除。
async fn clear_reaction(shared: &BotShared, run_id: &str, mid: &str) {
    let rid = {
        let mut map = lock(&shared.reactions);
        match map.remove(run_id) {
            Some(Reaction::Added(r)) => Some(r),
            Some(Reaction::Pending) => {
                map.insert(run_id.to_string(), Reaction::Finished);
                None
            }
            _ => None,
        }
    };
    if let Some(r) = rid {
        shared.transport.remove_working_reaction(mid, &r).await;
    }
}

/// 传输层不支持视频消息时 `reply_video` 返回的错误：只有这种情况才改发文件消息（其余失败已在传输层兜底过）。
pub const VIDEO_UNSUPPORTED: &str = "传输层不支持视频消息";

/// 逐个发附件到触发消息下：mp4 先以视频消息发（群里可播放，带封面），失败退回文件消息；都失败的返回一条提示。
async fn deliver_reply_files(t: &dyn Transport, message_id: &str, files: Vec<crate::workspace::ReplyFile>) -> Vec<String> {
    let mut notes = Vec::new();
    for f in files {
        if f.name.to_ascii_lowercase().ends_with(".mp4") {
            let cover = f.cover.as_ref().map(|(n, b)| (n.as_str(), b.as_slice()));
            match t.reply_video(message_id, &f.name, &f.bytes, cover).await {
                Ok(_) => continue,
                Err(e) if e == VIDEO_UNSUPPORTED => {}
                Err(e) => {
                    notes.push(format!("附件「{}」发送失败（{e}）", f.name));
                    continue;
                }
            }
        }
        if let Err(e) = t.reply_file(message_id, &f.name, &f.bytes).await {
            notes.push(format!("附件「{}」发送失败（{e}）", f.name));
        }
    }
    notes
}

fn executor(weak: Weak<Inner>, shared: Arc<BotShared>) -> Executor {
    Arc::new(move |job: Job, cancel: CancellationToken| {
        let (weak, shared) = (weak.clone(), shared.clone());
        Box::pin(async move {
            lock(&shared.started).insert(job.run_id.clone());
            let pending = lock(&shared.notices).remove(&job.run_id);
            if let Some(rx) = pending
                && let Ok(Some(n)) = rx.await
            {
                let _ = n.queued_sent.await;
                if let Err(e) = shared.transport.reply(&n.message_id, &n.text).await {
                    log(format!("开始提示发送失败：{e}"));
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.execute(&shared, job, cancel).await;
            }
        })
    })
}

impl Inner {
    fn state(&self, bot_id: &str) -> BotState {
        lock(&self.states).get(bot_id).cloned().unwrap_or(BotState::Stopped)
    }

    /// 状态有变化才通知。`emit` 锁保证事件顺序与状态变化一致；`states` 锁在通知前释放，
    /// 所以 EventSink 回调里可以放心调用 `state()`（托盘刷新就会）。EventSink 绝不能在任何内部锁持有期间被调用。
    fn put_state(&self, bot_id: &str, state: BotState, skip: Option<&BotShared>) {
        let _emit = lock(&self.emit);
        {
            let mut states = lock(&self.states);
            if skip.is_some_and(|s| s.stopped.load(Ordering::SeqCst)) {
                return;
            }
            if states.get(bot_id).unwrap_or(&BotState::Stopped) == &state {
                return;
            }
            states.insert(bot_id.to_string(), state.clone());
        }
        self.deps.events.bot_state(BotStateEvent { bot_id: bot_id.to_string(), state });
    }

    fn set_state(&self, bot_id: &str, state: BotState) {
        self.put_state(bot_id, state, None);
    }

    /// 连接回调用：机器人已停止后不再改状态（`stop` 先置标志再写「已停止」，同一把锁下判断，不会被迟到的状态覆盖）。
    fn set_bot_state(&self, shared: &BotShared, state: BotState) {
        self.put_state(&shared.bot_id, state, Some(shared));
    }

    fn on_status(&self, shared: &BotShared, status: Status) {
        let state = match status {
            Status::Connecting => {
                // 已显示异常时，后续重试不把异常盖回「连接中」，直到真正连上。
                if shared.failures.load(Ordering::SeqCst) >= FAILS_BEFORE_ERROR {
                    return;
                }
                BotState::Connecting
            }
            Status::Connected => {
                shared.failures.store(0, Ordering::SeqCst);
                BotState::Running
            }
            Status::Disconnected(reason) => {
                let n = shared.failures.fetch_add(1, Ordering::SeqCst) + 1;
                log(format!("机器人 {} 连接断开（连续第 {n} 次），稍后重试：{reason}", shared.bot_id));
                if n >= FAILS_BEFORE_ERROR {
                    BotState::Error(format!("连接失败，正在重试：{reason}"))
                } else {
                    BotState::Connecting
                }
            }
            Status::AppDeleted => BotState::Error(transport::APP_DELETED.to_string()),
        };
        self.set_bot_state(shared, state);
    }

    /// 启动机器人时，配置里没有主人 union_id（首次启动，或旧配置只存了 open_id）就经 lark-cli 取一次，
    /// 同时保存 open_id（lark-cli 命名空间）和 union_id（后台进行，不阻塞启动）。
    fn ensure_owner(self: &Arc<Self>, cfg: &AppConfig) {
        if let Some(o) = cfg.owner_union_id.as_ref().filter(|o| !o.is_empty()) {
            *lock(&self.owner) = Some(o.clone());
            return;
        }
        if lock(&self.owner).is_some() || self.owner_fetching.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = self.clone();
        self.rt.spawn_blocking(move || {
            match inner.deps.lark.current_user() {
                Ok(ids) => {
                    *lock(&inner.owner) = Some(ids.union_id.clone());
                    let saved = config::update(|c| {
                        c.owner_open_id = Some(ids.open_id);
                        c.owner_union_id = Some(ids.union_id);
                        Ok(())
                    });
                    if let Err(e) = saved {
                        log(format!("保存机器人主人身份失败：{e}"));
                    }
                }
                Err(e) => log(format!(
                    "取不到机器人主人的身份（{e}）：「仅机器人主人」可触发的群和私聊不会触发，登录 lark-cli 后重新启动机器人"
                )),
            }
            inner.owner_fetching.store(false, Ordering::SeqCst);
        });
    }

    /// 连接回调里调用，必须很快返回：只做判断和入队。
    fn on_message(self: &Arc<Self>, shared: &Arc<BotShared>, queue: &Queue, msg: IncomingMessage) {
        let cfg = shared.config();
        let Some(bot) = find_bot(&cfg, &shared.bot_id) else {
            log(format!("机器人 {} 已不在配置里，忽略消息 {}", shared.bot_id, msg.message_id));
            return;
        };
        let mut msg = msg;
        // 在某个 PR 的审查话题里 @ 机器人（如「复审」）：不用再贴链接
        if let Some(anchor) = topic_without_link(&msg, &bot).map(String::from) {
            match self.deps.runner.store.pr_topic_urls(&bot.id, &msg.chat_id, &anchor) {
                Ok(urls) => {
                    append_quoted_prs(&mut msg, &urls.join(" "));
                }
                Err(e) => log(format!("查审查话题失败：{e}")),
            }
        }
        // 引用一条 PR 链接再 @ 审查机器人：先读被引用的消息（要走 lark-cli，放后台），把里面的 PR 链接接上再分发
        if wants_quoted_prs(&msg, &bot) {
            let (inner, shared, queue, lark) = (self.clone(), shared.clone(), queue.clone(), self.deps.lark.clone());
            let parent = msg.parent_id.clone().unwrap_or_default();
            self.rt.spawn(async move {
                let p = parent.clone();
                let quoted = tokio::task::spawn_blocking(move || lark.message_text(&p)).await;
                let mut msg = msg;
                match quoted {
                    Ok(Ok(text)) => {
                        if append_quoted_prs(&mut msg, &text) {
                            log(format!("消息 {} 引用的消息 {parent} 里有 PR 链接，按 PR 链接审查", msg.message_id));
                        }
                    }
                    Ok(Err(e)) => log(format!("取被引用消息 {parent} 失败：{e}")),
                    Err(_) => log(format!("取被引用消息 {parent} 的任务异常中断")),
                }
                inner.dispatch(&shared, &queue, &bot, msg);
            });
            return;
        }
        self.dispatch(shared, queue, &bot, msg);
    }

    /// 判断并入队（`on_message` 的后半段；引用 PR 链接的消息在读完被引用消息后从后台任务里调用）。
    fn dispatch(self: &Arc<Self>, shared: &Arc<BotShared>, queue: &Queue, bot: &Bot, msg: IncomingMessage) {
        let mut bot = bot.clone();
        // 私聊白名单在配置页随时增删、立即生效：私聊消息按配置文件里最新的名单判断（机器人配置是启动时的快照）
        if !msg.is_group
            && let Ok(cfg) = config::load()
            && let Some(latest) = cfg.bots.iter().find(|b| b.id == bot.id)
        {
            bot.p2p_allow = latest.p2p_allow.clone();
        }
        let owner = lock(&self.owner).clone();
        let decisions = {
            let mut seen = lock(&shared.dedupe);
            let mut prs = lock(&shared.prs);
            decide_all(&msg, &bot, owner.as_deref(), &mut seen, &mut prs)
        };
        for decision in decisions {
            // 群里一问一答都收在提问那条消息的话题里，接着问也在里面；私聊照常回复
            if msg.is_group && !matches!(decision, Decision::Ignore(_)) {
                shared.transport.use_topic(&msg.message_id);
            }
            match decision {
                Decision::Ignore(reason) => {
                    if owner.is_none() && reason == "not-allowed" {
                        log(format!(
                            "消息 {} 未触发：没有取到机器人主人的 union_id（lark-cli 未登录？），「仅机器人主人」的群和私聊不会触发",
                            msg.message_id
                        ));
                    } else if !matches!(reason, "no-mention" | "group-not-registered" | "bot-message" | "bot-no-keyword" | "notify-only") {
                        log(format!("忽略消息 {}：{reason}", msg.message_id));
                    }
                }
                Decision::ReplyOnly(text) => self.spawn_reply(shared, &msg.message_id, text),
                Decision::P2pDenied => self.p2p_denied(shared, &bot, &msg),
                Decision::RecentPr { url, run_id } => {
                    let running = lock(&shared.active).contains(&run_id);
                    log(format!("消息 {} 里的 PR {url} 正在审，不重复审查", msg.message_id));
                    self.spawn_reply(shared, &msg.message_id, copy::pr_recent_reply(&url, running));
                }
                Decision::Run(job) => {
                    let job = attach_resume(job, &bot, &self.deps.runner.store);
                    self.submit(shared, queue, &bot, job);
                }
            }
        }
    }

    /// 不在白名单的人私聊：记进「最近被拒的私聊」（配置页可一键加白名单），10 分钟内第一次回一句提示，后台补上对方名字。
    fn p2p_denied(&self, shared: &Arc<BotShared>, bot: &Bot, msg: &IncomingMessage) {
        let req = crate::p2p_access::P2pRequest {
            union_id: msg.sender_union_id.clone().unwrap_or_default(),
            open_id: msg.sender_open_id.clone(),
            name: String::new(),
            text: msg.text.clone(),
            at_ms: now_ms(),
            count: 1,
        };
        let key = req.key().to_string();
        log(format!("私聊消息 {} 未触发：发送人 {key} 不是主人，也不在私聊白名单里", msg.message_id));
        let notify = crate::p2p_access::record_request(&bot.id, req);
        if notify {
            self.spawn_reply(shared, &msg.message_id, copy::P2P_NOT_ALLOWED.to_string());
        }
        let (t, bot_id, chat_id, open_id) = (shared.transport.clone(), bot.id.clone(), msg.chat_id.clone(), msg.sender_open_id.clone());
        self.rt.spawn(async move {
            // 私聊会话的成员就是对方（要 im:chat.members:read 权限，没有就只显示 ID 和说的话）
            if let Ok(members) = t.chat_members(&chat_id).await
                && let Some((_, name)) = members.into_iter().find(|(id, name)| id == &open_id && !name.is_empty())
            {
                tokio::task::spawn_blocking(move || crate::p2p_access::set_request_name(&bot_id, &key, &name));
            }
        });
    }

    /// 只回一句固定文案（不运行）。
    fn spawn_reply(&self, shared: &Arc<BotShared>, message_id: &str, text: String) {
        let (t, mid) = (shared.transport.clone(), message_id.to_string());
        self.rt.spawn(async move {
            if let Err(e) = t.reply(&mid, &text).await {
                log(format!("回复消息 {mid} 失败：{e}"));
            }
        });
    }

    /// 插入排队记录并入队；另起一个任务等它结束，处理「排队中被取消」和「执行器异常」。
    /// 返回前面还有几个任务；马上开始（或机器人已停止）为 None。
    fn submit(self: &Arc<Self>, shared: &Arc<BotShared>, queue: &Queue, bot: &Bot, job: Job) -> Option<usize> {
        let rec = RunRecord {
            id: job.run_id.clone(),
            bot_id: bot.id.clone(),
            chat_id: job.msg.chat_id.clone(),
            group_name: group_label(bot, &job.msg),
            trigger_message_id: job.msg.message_id.clone(),
            // 姓名在开始运行时经 lark-cli 解析，排队时先用 open_id 占位。
            sender_name: job.msg.sender_open_id.clone(),
            text: job.msg.text.clone(),
            engine: bot.engine,
            engine_version: None,
            session_id: None,
            status: RunStatus::Queued,
            started_at: now_ms(),
            finished_at: None,
            final_reply: None,
            error: None,
            sql_count: 0,
            reply_message_id: None,
            sender_union_id: job.msg.sender_union_id.clone(),
            usage: Default::default(),
        };
        let run_id = job.run_id.clone();
        let mid = job.msg.message_id.clone();
        let pr_key = job.pr.as_ref().map(PrRef::key);
        let queued_rec = rec.clone();
        let mut notice_tx = None;
        // 点卡片来的：排队情况已经写在卡片上，不再另发一句
        let on_card = job.choice.is_some();
        let handle = {
            // 与 stop 同一把锁：stop 之后不再入队；入队的 id 在 stop 取 id 时一定已在队列里。
            let mut active = lock(&shared.active);
            if shared.stopped.load(Ordering::SeqCst) {
                log(format!("机器人 {} 已停止，消息 {mid} 不再处理", shared.bot_id));
                if let Some(k) = &pr_key {
                    lock(&shared.prs).release(k, &run_id);
                }
                return None;
            }
            if let Err(e) = self.deps.runner.store.insert_run(&rec) {
                log(format!("写入排队记录失败：{e}"));
            }
            if job.msg.is_group {
                // 点卡片接着做的，客户端可能重启过，这里再登记一次
                shared.transport.use_topic(&mid);
                if let Err(e) = self.deps.runner.store.save_run_topic(&run_id, job.msg.topic_root()) {
                    log(format!("记录运行所在话题失败：{e}"));
                }
            }
            {
                let mut recent = lock(&self.recent);
                if recent.order.len() >= RECENT_CAP
                    && let Some(old) = recent.order.pop_front()
                {
                    recent.map.remove(&old);
                }
                recent.order.push_back(run_id.clone());
                recent.map.insert(run_id.clone(), job.clone());
            }
            active.insert(run_id.clone());
            // 入队时就加「处理中」表情（spec §7：排队时先给原消息加表情）。
            lock(&shared.reactions).insert(run_id.clone(), Reaction::Pending);
            self.spawn_add_reaction(shared, &run_id, &mid);
            if bot.queue_notice {
                let (tx, rx) = tokio::sync::oneshot::channel();
                lock(&shared.notices).insert(run_id.clone(), rx);
                notice_tx = Some(tx);
            }
            let _enter = self.rt.enter();
            queue.submit(job)
        };
        // 排队提示：没能马上开始时告诉对方前面还有几个；轮到时由执行器说「开始制作」（马上开始的两句都不发）
        if let Some(tx) = notice_tx {
            let notice = handle.ahead.map(|n| {
                let (t, text, m) = (shared.transport.clone(), copy::QUEUED.replace("{n}", &n.to_string()), mid.clone());
                let queued_sent = self.rt.spawn(async move {
                    if on_card {
                        return;
                    }
                    if let Err(e) = t.reply(&m, &text).await {
                        log(format!("排队提示发送失败：{e}"));
                    }
                });
                StartNotice { message_id: mid.clone(), text: copy::STARTED.replace("{minutes}", &bot.timeout_minutes.to_string()), queued_sent }
            });
            let _ = tx.send(notice);
        }
        let ahead = handle.ahead;
        // 不在 active 锁内通知 EventSink
        self.deps.events.run_updated(RunUpdatedEvent { run: queued_rec });
        let (weak, shared) = (Arc::downgrade(self), shared.clone());
        self.rt.spawn(async move {
            let finished = handle.finished().await;
            lock(&shared.active).remove(&run_id);
            lock(&shared.notices).remove(&run_id);
            let started = lock(&shared.started).remove(&run_id);
            if !finished && let Some(inner) = weak.upgrade() {
                let t = shared.transport.clone();
                if started {
                    inner.finish_without_run(&t, &run_id, RunStatus::Failed, "运行异常中断（内部错误）", copy::FAILED).await;
                } else {
                    inner.finish_without_run(&t, &run_id, RunStatus::Cancelled, "排队中被机器人主人取消", copy::CANCELLED).await;
                }
            }
            // 所有结束路径（正常结束、排队中取消、接入失败、执行器 panic）都在这里统一移除表情。
            clear_reaction(&shared, &run_id, &mid).await;
            // 贴链接触发的审查结束（不管成功与否）：放开这个 PR，允许马上重贴复审；只在审查进行中拦住重复触发
            if let Some(k) = pr_key {
                lock(&shared.prs).release(&k, &run_id);
            }
        });
        ahead
    }

    /// 用户点了选择卡片：校验、记下选择、入队，应答里带提示和新卡片。只做本机读写，不等网络。
    fn on_card(self: &Arc<Self>, shared: &Arc<BotShared>, queue: &Queue, a: CardAction) -> Option<serde_json::Value> {
        let field = |k: &str| a.value.get(k).and_then(|v| v.as_str()).unwrap_or_default();
        let (id, option) = (field("choice"), field("option"));
        if id.is_empty() || option.is_empty() {
            return None;
        }
        let toast = |kind: &str, text: &str| serde_json::json!({ "toast": { "type": kind, "content": text } });
        let with_card = |mut v: serde_json::Value, card: serde_json::Value| {
            v["card"] = serde_json::json!({ "type": "raw", "data": card });
            v
        };
        let cfg = shared.config();
        let bot = find_bot(&cfg, &shared.bot_id);
        let Some(rec) = choice::get(id) else { return Some(toast("warning", copy::CHOICE_EXPIRED)) };
        // 群被移除、改成只发消息，或私聊资格被取消后，点击不再运行
        let allowed = bot.as_ref().is_some_and(|b| {
            if rec.msg.is_group {
                return b.groups.iter().any(|g| g.chat_id == rec.msg.chat_id && !g.notify_only);
            }
            let owner = lock(&self.owner).clone();
            crate::dispatcher::is_owner(&rec.msg, owner.as_deref()) || b.p2p_allow.iter().any(|u| u.matches(rec.msg.sender_union_id.as_deref(), &rec.msg.sender_open_id))
        });
        let Some(bot) = bot.filter(|_| allowed) else { return Some(toast("warning", copy::CHOICE_NOT_ENABLED)) };
        match choice::claim(id, option, &bot.id, &a.operator_open_id, now_ms()) {
            Ok(Claim::Picked(rec)) => {
                log(format!("选择卡片 {id} 选了 {option}，接着做消息 {}", rec.msg.message_id));
                let job = Job {
                    run_id: uuid::Uuid::new_v4().to_string(),
                    bot_id: bot.id.clone(),
                    msg: rec.msg.clone(),
                    resume: rec.session_id.clone().filter(|_| rec.engine == bot.engine),
                    needs_onboard: false,
                    pr: None,
                    choice: Some(rec.clone()),
                };
                let ahead = self.submit(shared, queue, &bot, job);
                Some(with_card(toast("success", copy::CHOICE_PICKED), rec.card(CardState::Picked { ahead })))
            }
            Ok(Claim::Already(rec)) => Some(with_card(toast("info", copy::CHOICE_ALREADY), rec.card(CardState::Done))),
            Ok(Claim::NotOwner) => Some(toast("warning", copy::CHOICE_NOT_OWNER)),
            Ok(Claim::Expired) => Some(with_card(toast("warning", copy::CHOICE_EXPIRED), rec.card(CardState::Expired))),
            Ok(Claim::Unknown) => Some(toast("warning", copy::CHOICE_EXPIRED)),
            Err(e) => {
                log(format!("处理选择卡片 {id} 的点击失败：{e}"));
                Some(toast("error", copy::CHOICE_ERROR))
            }
        }
    }

    /// Agent 要让用户选：上传预览图、存记录、发卡片；卡片发不出去改发文字列表。
    /// 没写选择文件返回 false（照常回复）；写了但格式不对也返回 false，原因记日志。
    async fn offer_choice(&self, t: &Arc<dyn Transport>, bot: &Bot, msg: &IncomingMessage, rec: &mut RunRecord, file: &std::path::Path, materials: &Materials) -> bool {
        let loaded = ChoiceRequest::load(file);
        let _ = std::fs::remove_file(file);
        let mut request = match loaded {
            Ok(Some(r)) => r,
            Ok(None) => return false,
            Err(e) => {
                log(format!("运行 {} 的选择卡片没发：{e}", rec.id));
                return false;
            }
        };
        let uploads = request.options.iter().map(|o| async {
            let path = std::path::Path::new(o.image.as_deref()?);
            let name = path.file_name()?.to_str()?;
            let bytes = tokio::fs::read(path).await.map_err(|e| log(format!("读预览图 {} 失败：{e}", path.display()))).ok()?;
            t.upload_image(name, &bytes).await.map_err(|e| log(format!("预览图上传失败（卡片上不带图）：{e}"))).ok()
        });
        let keys = futures_util::future::join_all(uploads).await;
        for (o, k) in request.options.iter_mut().zip(keys) {
            o.image_key = k;
        }
        let choice = ChoiceRecord::new(&bot.id, msg.clone(), bot.engine, rec.session_id.clone(), request, materials.clone(), now_ms());
        // 先存再发：卡片一出现就可能被点
        let sent = match choice.save() {
            Ok(()) => t.reply_card(&rec.trigger_message_id, &choice.card(CardState::Waiting)).await,
            Err(e) => Err(e),
        };
        rec.final_reply = Some(choice.fallback_text());
        match sent {
            Ok(id) => {
                rec.reply_message_id = id;
                if let Err(e) = self.deps.runner.store.update_run(rec) {
                    log(format!("更新运行记录失败：{e}"));
                }
                self.deps.events.run_updated(RunUpdatedEvent { run: rec.clone() });
            }
            Err(e) => {
                log(format!("运行 {} 的选择卡片发送失败，改发文字：{e}", rec.id));
                choice::remove(&choice.id);
                self.reply_and_record(t, rec, &choice.fallback_text()).await;
            }
        }
        true
    }

    fn spawn_add_reaction(&self, shared: &Arc<BotShared>, run_id: &str, mid: &str) {
        let (shared, run_id, mid) = (shared.clone(), run_id.to_string(), mid.to_string());
        self.rt.spawn(async move {
            let rid = shared.transport.add_working_reaction(&mid).await;
            let leftover = {
                let mut map = lock(&shared.reactions);
                match (map.remove(&run_id), rid) {
                    (Some(Reaction::Pending), Some(r)) => {
                        map.insert(run_id, Reaction::Added(r));
                        None
                    }
                    // 任务在表情加上之前就结束了：加上后马上去掉
                    (Some(Reaction::Finished), Some(r)) => Some(r),
                    _ => None,
                }
            };
            if let Some(r) = leftover {
                shared.transport.remove_working_reaction(&mid, &r).await;
            }
        });
    }

    /// 一次任务：（自动接入）→ 解析发送者姓名与被引用消息 → run_once → 回复 → 记回复 id。
    /// 「处理中」表情在入队时加、结束时由 `submit` 的等待任务统一移除。
    /// 开头和自动接入之后各检查一次取消：已取消就按 CANCELLED 收尾，不接入、不建文档、不拉起 Agent。
    async fn execute(self: &Arc<Self>, shared: &Arc<BotShared>, job: Job, cancel: CancellationToken) {
        let t = shared.transport.clone();
        let msg = job.msg.clone();
        if cancel.is_cancelled() {
            self.finish_cancelled(&t, &job.run_id).await;
            return;
        }
        let mut cfg = shared.config();
        let Some(mut bot) = find_bot(&cfg, &shared.bot_id) else {
            self.finish_without_run(&t, &job.run_id, RunStatus::Failed, "机器人已被删除", copy::FAILED).await;
            return;
        };
        let group = if !msg.is_group {
            p2p_group(&cfg, &msg.chat_id)
        } else if let Some(g) = bot.groups.iter().find(|g| g.chat_id == msg.chat_id).cloned() {
            g
        } else if job.needs_onboard {
            match self.onboard(&bot.id, &msg.chat_id).await {
                Ok((g, new_cfg)) => {
                    log(format!("群「{}」（{}）已自动接入", g.name, g.chat_id));
                    cfg = new_cfg;
                    bot = find_bot(&cfg, &shared.bot_id).unwrap_or(bot);
                    g
                }
                Err(e) => {
                    log(format!("群 {} 自动接入失败：{e}", msg.chat_id));
                    let error = format!("自动接入失败：{e}");
                    self.finish_without_run(&t, &job.run_id, RunStatus::Failed, &error, copy::FAILED).await;
                    return;
                }
            }
        } else {
            let error = "本群已不在机器人的群列表里";
            self.finish_without_run(&t, &job.run_id, RunStatus::Failed, error, copy::GROUP_NOT_ENABLED).await;
            return;
        };
        if cancel.is_cancelled() {
            self.finish_cancelled(&t, &job.run_id).await;
            return;
        }
        // 只认 PR 链接的机器人被主人 @ 来接入新群：接入完只回用法，没有 PR 可审，不拉起 Agent
        if msg.is_group && !msg.from_bot && job.pr.is_none() && !bot.trigger_mode.accepts_mention() {
            let reply = format!("{}{}", copy::ONBOARDED, copy::PR_LINK_HINT);
            self.finish_without_run(&t, &job.run_id, RunStatus::Replied, "只接入群，没有 PR 链接可审", &reply).await;
            return;
        }

        let (sender_name, parent_text) = self.resolve_people(&msg).await;
        let sender_name = if msg.from_bot { copy::BOT_SENDER.to_string() } else { sender_name };
        let owner = lock(&self.owner).clone();
        // 附带的图片、视频：点卡片接着做的沿用第一次收到的
        let materials = match &job.choice {
            Some(c) => c.materials.clone(),
            None if bot.accept_media && !msg.from_bot => {
                let dir = crate::workspace::materials_dir_for(&bot.id, &group.slug, &job.run_id);
                tokio::select! {
                    m = materials::collect(&*t, &msg, &dir) => m,
                    _ = cancel.cancelled() => {
                        self.finish_cancelled(&t, &job.run_id).await;
                        return;
                    }
                }
            }
            None => Materials::default(),
        };
        let extra: Vec<String> = [msg.from_bot.then(|| copy::BOT_TRIGGER_NOTE.to_string()), materials.note(), job.choice.as_ref().map(|c| c.picked_note())]
            .into_iter()
            .flatten()
            .collect();
        let choice_file = crate::workspace::choice_file_for(&bot.id, &group.slug, &job.run_id);
        // 机器人发的消息没有人能点；代码审查有自己的卡片
        let extra_env = if msg.from_bot || bot.is_code_review() {
            vec![]
        } else {
            vec![("BEETLE_CHOICE_FILE".to_string(), choice_file.to_string_lossy().replace('\\', "/"))]
        };
        let ctx = PromptContext {
            chat_id: msg.chat_id.clone(),
            group_name: group.name.clone(),
            trigger_message_id: msg.message_id.clone(),
            trigger_text: msg.text.clone(),
            sender_name,
            sender_open_id: msg.sender_open_id.clone(),
            is_owner: crate::dispatcher::is_owner(&msg, owner.as_deref()),
            parent_message_id: msg.parent_id.clone(),
            parent_text,
            root_id: msg.root_id.clone(),
            time: format_time(msg.create_time_ms),
            pr_url: job.pr.as_ref().map(PrRef::url),
            followup: None,
            extra: (!extra.is_empty()).then(|| extra.join("\n\n")),
            from_bot: msg.from_bot,
        };
        let input = |resume: Option<String>| RunInput {
            run_id: job.run_id.clone(),
            bot: bot.clone(),
            group: group.clone(),
            cfg: cfg.clone(),
            ctx: ctx.clone(),
            resume,
            sender_union_id: msg.sender_union_id.clone(),
            extra_env: extra_env.clone(),
        };
        let (mut rec, mut outcome) = runner::run_once(input(job.resume.clone()), &self.deps.runner, cancel.clone(), self.on_step()).await;
        // 点了卡片、原来的会话却接不上（会话被清理等，一个字都没生成）：需求和素材都在，新开一次
        if job.choice.is_some() && job.resume.is_some() && matches!(outcome, runner::Outcome::Failed(_)) && rec.usage.output_tokens == 0 && !cancel.is_cancelled() {
            log(format!("运行 {} 接不上原来的会话，重新开始", rec.id));
            (rec, outcome) = runner::run_once(input(None), &self.deps.runner, cancel.clone(), self.on_step()).await;
        }
        if bot.is_code_review()
            && let runner::Outcome::Replied(text) = &outcome
        {
            let mut text = text.clone();
            // 审 PR 却没给出约定格式的审查结果：续上同一个会话让模型修复，最多重试 REVIEW_REPAIR_ATTEMPTS 次
            if job.pr.is_some() {
                for attempt in 1..=REVIEW_REPAIR_ATTEMPTS {
                    let Err(e) = review_card::parse(&text) else { break };
                    let Some(session) = rec.session_id.clone() else { break };
                    if cancel.is_cancelled() {
                        break;
                    }
                    log(format!("运行 {} 的审查结果格式不对（{e}），第 {attempt} 次续会话修复", rec.id));
                    let repair = RunInput {
                        run_id: uuid::Uuid::new_v4().to_string(),
                        bot: bot.clone(),
                        group: group.clone(),
                        cfg: cfg.clone(),
                        ctx: PromptContext { followup: Some(review_repair_prompt(&e)), ..ctx.clone() },
                        resume: Some(session),
                        sender_union_id: msg.sender_union_id.clone(),
                        extra_env: vec![],
                    };
                    let (fixed, out) = runner::run_once(repair, &self.deps.runner, cancel.clone(), self.on_step()).await;
                    if let runner::Outcome::Replied(t2) = out {
                        text = t2;
                    }
                    if fixed.session_id.is_some() {
                        rec.session_id = fixed.session_id;
                    }
                }
            }
            self.reply_review(&t, &mut rec, &text, job.pr.as_ref(), &msg).await;
            crate::workspace::cleanup_reply_files(&crate::workspace::reply_files_dir_for(&bot.id, &group.slug, &job.run_id));
            return;
        }
        let files_dir = crate::workspace::reply_files_dir_for(&bot.id, &group.slug, &job.run_id);
        if matches!(outcome, runner::Outcome::Replied(_)) && self.offer_choice(&t, &bot, &msg, &mut rec, &choice_file, &materials).await {
            crate::workspace::cleanup_reply_files(&files_dir);
            return;
        }
        let text = lock(&self.throttle).reply(&bot.id, &outcome, bot.engine, bot.timeout_minutes);
        if matches!(outcome, runner::Outcome::Replied(_)) {
            // 没收到的素材由客户端如实补一句，不靠 Agent 记得说（点卡片来的，卡片上已经写过）
            let text = if job.choice.is_some() || materials.problems.is_empty() { text } else { format!("{text}\n\n没收到的素材：{}", materials.problems.join("；")) };
            if bot.reply_card {
                self.reply_markdown_and_record(&t, &mut rec, &text).await;
            } else {
                // 普通消息不渲染 Markdown：转回以前的纯文本格式（【结论】、去掉 ** 和表格竖线）
                let plain = crate::plain_reply::markdown_to_plain(&text);
                self.reply_and_record(&t, &mut rec, &plain).await;
            }
            self.send_reply_files(&t, &mut rec, &files_dir).await;
        } else {
            crate::workspace::cleanup_reply_files(&files_dir);
            let _ = std::fs::remove_file(&choice_file);
            self.reply_and_record(&t, &mut rec, &text).await;
        }
    }

    /// 运行步骤推给界面：第一个步骤落库时运行记录刚变成「运行中」，顺便推一次记录。
    fn on_step(&self) -> impl Fn(&StepRecord) + Send + Sync + 'static {
        let (events, store) = (self.deps.events.clone(), self.deps.runner.store.clone());
        move |s: &StepRecord| {
            if s.seq == 1
                && let Ok(Some((run, _))) = store.get_run(&s.run_id)
            {
                events.run_updated(RunUpdatedEvent { run });
            }
            events.run_step(RunStepEvent { step: s.clone() });
        }
    }

    /// 代码审查的最终回复：按约定 JSON 解析 → 保存本轮结果 → 同步到 PR 评论 → 卡片回复（卡片发不出去改发同内容的纯文本）。
    /// PR 评论失败不影响群里的回复，原因写在卡片底注和运行记录里。
    /// 审 PR 时解析不了：记失败，群里只回「审查没有完成」，原文留在运行记录里（多半是中间状态，不能当结论）；
    /// 被 @ 问问题（没有 PR）时解析不了就把（runner 已打码的）原文当纯文本发出去，并在运行记录里注明。卡片里的文字再过一遍打码。
    /// 运行记录的 `final_reply` 存解析后的 JSON，界面按卡片样式预览。
    async fn reply_review(&self, t: &Arc<dyn Transport>, rec: &mut RunRecord, text: &str, pr: Option<&PrRef>, msg: &IncomingMessage) {
        let result = match review_card::parse(text) {
            Ok(r) => r.redacted(),
            // 审 PR 却拿不到审查结果：最终回复多半是「还在审」之类的中间话，不能当结论发进群
            Err(e) if pr.is_some() => {
                log(format!("运行 {} 没有给出审查结果：{e}", rec.id));
                rec.status = RunStatus::Failed;
                rec.error = Some(format!("没有给出约定格式的审查结果（{e}），未把原文发到群里"));
                self.reply_and_record(t, rec, copy::REVIEW_FAILED).await;
                return;
            }
            Err(e) => {
                log(format!("运行 {} 的审查结果解析失败，按纯文本回复：{e}", rec.id));
                rec.error = Some(format!("审查结果不是约定的 JSON（{e}），已按纯文本回复"));
                self.reply_and_record(t, rec, text).await;
                return;
            }
        };
        if let Ok(json) = serde_json::to_string(&result) {
            rec.final_reply = Some(json);
        }
        // 保存本轮结果：PR 取触发时识别的；@ 触发的从结果里的链接认
        let target = pr.cloned().or_else(|| pr_link::find_pr_links(&result.url).into_iter().next());
        let comment = match target.clone() {
            Some(p) => {
                let r = result.clone();
                let pr_for_save = p.clone();
                let saved = tokio::task::spawn_blocking(move || review_card::save_state(&pr_for_save, &r))
                    .await
                    .unwrap_or_else(|_| Err("保存任务异常中断".into()));
                if let Err(e) = saved {
                    log(format!("保存运行 {} 的审查结果失败：{e}", rec.id));
                }
                let env = crate::pr_comment::token_env(&p, &config::load().unwrap_or_default());
                match (self.deps.pr_comment)(p, env, crate::pr_comment::comment_body(&result)).await {
                    Ok(url) => CommentOutcome::Posted(url),
                    Err(e) => {
                        log(format!("运行 {} 的审查结果同步到 PR 评论失败：{e}", rec.id));
                        rec.error = Some(format!("PR 评论未同步：{e}"));
                        CommentOutcome::Failed(e)
                    }
                }
            }
            None => {
                log(format!("运行 {} 的审查结果里没有可识别的 PR 链接，本轮结果不保存、不评论", rec.id));
                CommentOutcome::Skipped
            }
        };
        // 私聊里只有一个人，不用话题归集
        let sent = match target.filter(|_| msg.is_group) {
            Some(p) => self.send_to_topic(t, &rec.bot_id, &p, &result, &comment, msg).await,
            None => t.reply_card(&rec.trigger_message_id, &review_card::render(&result, &comment)).await,
        };
        match sent {
            Ok(id) => {
                rec.reply_message_id = id;
                if let Err(e) = self.deps.runner.store.update_run(rec) {
                    log(format!("更新运行记录失败：{e}"));
                }
                self.deps.events.run_updated(RunUpdatedEvent { run: rec.clone() });
            }
            Err(e) => {
                log(format!("运行 {} 的审查卡片发送失败，改发纯文本：{e}", rec.id));
                rec.error = Some(format!("卡片发送失败（{e}），已改发纯文本"));
                self.reply_and_record(t, rec, &review_card::render_text(&result, &comment)).await;
            }
        }
    }

    /// 把审查卡片发进这个 PR 在本群的话题：第一次审就开在触发消息上，以后每一轮都接在里面。
    /// 原来的话题发不进去（消息已撤回等）就改开在这次的消息上；还不行就当普通回复发，结果不能丢。
    async fn send_to_topic(
        &self,
        t: &Arc<dyn Transport>,
        bot_id: &str,
        pr: &PrRef,
        result: &review_card::ReviewResult,
        comment: &CommentOutcome,
        msg: &IncomingMessage,
    ) -> Result<Option<String>, String> {
        let store = &self.deps.runner.store;
        let prev = store.pr_topic(bot_id, &msg.chat_id, &pr.key()).unwrap_or_else(|e| {
            log(format!("查 PR {} 的审查话题失败：{e}", pr.url()));
            None
        });
        let round = prev.as_ref().map_or(0, |p| p.rounds) + 1;
        let here = msg.topic_root();
        let at = (round > 1 && !msg.from_bot).then_some(msg.sender_open_id.as_str()).filter(|s| !s.is_empty());
        let card = review_card::render_round(result, comment, round, at);
        let mut anchor = prev.map_or_else(|| here.to_string(), |p| p.anchor);
        let mut sent = t.reply_card_in_thread(&anchor, &card).await;
        if let Err(e) = &sent
            && anchor != here
        {
            log(format!("PR {} 原来的话题（{anchor}）发不进去，改开在 {here}：{e}", pr.url()));
            anchor = here.to_string();
            sent = t.reply_card_in_thread(&anchor, &card).await;
        }
        let in_topic = sent.is_ok();
        if let Err(e) = &sent {
            log(format!("PR {} 的审查结果发不了话题，改为普通回复：{e}", pr.url()));
            sent = t.reply_card(&msg.message_id, &card).await;
        }
        if let Err(e) = store.save_pr_topic(bot_id, &msg.chat_id, &pr.key(), &pr.url(), &anchor, round) {
            log(format!("保存 PR {} 的审查话题失败：{e}", pr.url()));
        }
        if in_topic
            && anchor != here
            // 同样用话题回复，和审查卡片一个样式，都收在原消息的框里
            && let Err(e) = t.reply_in_thread(&msg.message_id, &review_card::topic_pointer(result, round)).await
        {
            log(format!("回复消息 {} 失败：{e}", msg.message_id));
        }
        sent
    }

    async fn finish_cancelled(&self, t: &Arc<dyn Transport>, run_id: &str) {
        self.finish_without_run(t, run_id, RunStatus::Cancelled, "已被机器人主人取消", copy::CANCELLED).await;
    }

    /// 登记群（群已登记则直接返回它，不会重复建文档）；配置写入走 `config::update`。
    async fn onboard(self: &Arc<Self>, bot_id: &str, chat_id: &str) -> Result<(Group, AppConfig), String> {
        let lark = self.deps.lark.clone();
        let (bot_id, chat_id) = (bot_id.to_string(), chat_id.to_string());
        tokio::task::spawn_blocking(move || onboard::register_group(&bot_id, &chat_id, lark.as_ref()))
            .await
            .map_err(|_| "自动接入任务异常中断".to_string())?
    }

    /// 发送者姓名（取不到用 open_id）与被引用消息内容（取不到为 None）。
    /// 姓名按 union_id 经 lark-cli 查：机器人事件里的 open_id 属于机器人应用，拿到 lark-cli 应用里查会报 99992361。
    async fn resolve_people(&self, msg: &IncomingMessage) -> (String, Option<String>) {
        let lark = self.deps.lark.clone();
        let (open_id, union_id, parent) = (msg.sender_open_id.clone(), msg.sender_union_id.clone(), msg.parent_id.clone());
        let fallback = open_id.clone();
        tokio::task::spawn_blocking(move || {
            let name = match union_id.as_deref().filter(|u| !u.is_empty()) {
                Some(u) => lark.user_name(u).unwrap_or_else(|e| {
                    log(format!("取发送者姓名失败，用 open_id 代替：{e}"));
                    open_id.clone()
                }),
                None => {
                    log("消息里没有发送者的 union_id，姓名用 open_id 代替");
                    open_id.clone()
                }
            };
            let parent_text = parent.and_then(|p| {
                lark.message_text(&p)
                    .map_err(|e| log(format!("取被引用消息 {p} 失败：{e}")))
                    .ok()
            });
            (name, parent_text)
        })
        .await
        .unwrap_or((fallback, None))
    }

    /// 没有真正运行就结束的任务（排队中取消、自动接入失败等）：改记录、回复固定文案。
    async fn finish_without_run(&self, t: &Arc<dyn Transport>, run_id: &str, status: RunStatus, error: &str, reply: &str) {
        let mut rec = match self.deps.runner.store.get_run(run_id) {
            Ok(Some((rec, _))) => rec,
            other => {
                log(format!("找不到运行记录 {run_id}（{:?}），未回复群里", other.err()));
                return;
            }
        };
        rec.status = status;
        rec.error = Some(error.to_string());
        rec.finished_at = Some(now_ms());
        self.reply_and_record(t, &mut rec, reply).await;
    }

    /// 优先用飞书 Card 2.0 Markdown 卡片回复；超长或发送失败时自动退回纯文本，不丢消息。
    async fn reply_markdown_and_record(&self, t: &Arc<dyn Transport>, rec: &mut RunRecord, text: &str) {
        if text.len() <= MARKDOWN_CARD_MAX_BYTES {
            let card = markdown_card(text);
            match t.reply_card(&rec.trigger_message_id, &card).await {
                Ok(id) => {
                    rec.reply_message_id = id;
                    if let Err(e) = self.deps.runner.store.update_run(rec) {
                        log(format!("更新运行记录失败：{e}"));
                    }
                    self.deps.events.run_updated(RunUpdatedEvent { run: rec.clone() });
                    return;
                }
                Err(e) => {
                    log(format!("运行 {} 的 Markdown 卡片发送失败，改发纯文本：{e}", rec.id));
                }
            }
        }
        self.reply_and_record(t, rec, text).await;
    }

    /// 扫描并发送本次运行产出的待发附件（Excel / CSV 等），发完清理目录。
    async fn send_reply_files(&self, t: &Arc<dyn Transport>, rec: &mut RunRecord, files_dir: &std::path::Path) {
        let (files, mut notes) = crate::workspace::take_reply_files(files_dir);
        for n in deliver_reply_files(&**t, &rec.trigger_message_id, files).await {
            log(format!("运行 {} {n}", rec.id));
            notes.push(n);
        }
        if !notes.is_empty() {
            let summary = notes.join("；");
            rec.error = Some(match rec.error.take() {
                Some(prev) => format!("{prev}；{summary}"),
                None => summary.clone(),
            });
            let _ = t.reply(&rec.trigger_message_id, &format!("【附件提示】{summary}")).await;
            if let Err(e) = self.deps.runner.store.update_run(rec) {
                log(format!("更新运行记录失败：{e}"));
            }
            self.deps.events.run_updated(RunUpdatedEvent { run: rec.clone() });
        }
    }

    /// 回复到触发消息下，记下回复的 message_id（续聊用）后落库并通知界面。
    /// 回复失败：记日志、把原因追加进记录；本来是「已回复」的改成「失败」（群里其实没收到，不能算成功），
    /// `final_reply` 保留，方便主人在客户端里复制后手工转发。
    async fn reply_and_record(&self, t: &Arc<dyn Transport>, rec: &mut RunRecord, text: &str) {
        match t.reply(&rec.trigger_message_id, text).await {
            Ok(id) => rec.reply_message_id = id,
            Err(e) => {
                log(format!("回复消息 {} 失败：{e}", rec.trigger_message_id));
                rec.error = Some(match rec.error.take() {
                    Some(prev) => format!("{prev}；群里回复失败：{e}"),
                    None => format!("群里回复失败：{e}"),
                });
                if rec.status == RunStatus::Replied {
                    rec.status = RunStatus::Failed;
                }
            }
        }
        if let Err(e) = self.deps.runner.store.update_run(rec) {
            log(format!("更新运行记录失败：{e}"));
        }
        self.deps.events.run_updated(RunUpdatedEvent { run: rec.clone() });
    }
}

#[cfg(test)]
mod tests;
