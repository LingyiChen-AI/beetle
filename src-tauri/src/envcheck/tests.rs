use super::install::{self, Os, Plan, Runner};
use super::*;
use crate::skills::SkillInfo;
use std::collections::HashMap;
use std::sync::Mutex;

type RunResult = Result<(i32, String), String>;

#[derive(Default)]
struct FakeProbe {
    found: HashMap<String, PathBuf>,
    versions: HashMap<String, String>,
    /// 程序名 → `run` 的结果。
    runs: HashMap<String, Result<(i32, String), String>>,
    lark_login: bool,
    reachable: Vec<String>,
    env: HashMap<String, String>,
    proxy: Option<String>,
    delay: Option<Duration>,
    /// 程序名 → 依次返回的 `run` 结果（用完再用 `runs`）。
    run_seq: std::sync::Mutex<HashMap<String, Vec<RunResult>>>,
}

impl FakeProbe {
    fn with(mut self, name: &str, path: &str, version: &str) -> Self {
        self.found.insert(name.into(), PathBuf::from(path));
        self.versions.insert(path.into(), version.into());
        self
    }
}

impl Probe for FakeProbe {
    fn find(&self, name: &str) -> Option<PathBuf> {
        if let Some(d) = self.delay {
            std::thread::sleep(d);
        }
        self.found.get(name).cloned()
    }
    fn version(&self, program: &Path) -> Result<String, String> {
        self.versions
            .get(program.to_str().unwrap())
            .cloned()
            .ok_or_else(|| "运行失败".to_string())
    }
    fn run(&self, program: &Path, _args: &[&str]) -> Result<(i32, String), String> {
        let name = program.file_stem().unwrap().to_string_lossy().into_owned();
        if let Some(seq) = self.run_seq.lock().unwrap().get_mut(&name)
            && !seq.is_empty()
        {
            return seq.remove(0);
        }
        self.runs.get(&name).cloned().unwrap_or(Err("未配置".into()))
    }
    fn pause(&self, _d: Duration) {}
    fn lark_logged_in(&self) -> Result<(), String> {
        if self.lark_login { Ok(()) } else { Err("未登录".into()) }
    }
    fn tcp_reach(&self, host: &str, _port: u16) -> bool {
        self.reachable.iter().any(|h| h == host)
    }
    fn env_var(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned()
    }
    fn proxy(&self) -> Option<String> {
        self.proxy.clone()
    }
}

#[test]
fn missing_program_is_error_with_install_action() {
    let it = items::check("node", &FakeProbe::default());
    assert_eq!(it.status, Status::Error);
    assert_eq!(it.action.as_ref().unwrap().kind, ActionKind::Install);
    assert_eq!(it.group, Group::Runtime);
}

#[test]
fn store_stub_python_is_error() {
    let stub = r"C:\Users\a\AppData\Local\Microsoft\WindowsApps\python.exe";
    let name = if cfg!(windows) { "python" } else { "python3" };
    let p = FakeProbe::default().with(name, stub, "Python 3.12.1");
    let it = items::check("python", &p);
    assert_eq!(it.status, Status::Error);
    assert!(it.detail.contains("占位"));
    assert_eq!(it.action.unwrap().kind, ActionKind::Install);
}

#[test]
fn old_versions_warn_and_new_versions_pass() {
    let name = if cfg!(windows) { "python" } else { "python3" };
    let old = FakeProbe::default().with(name, "C:/py/python.exe", "Python 3.9.7");
    assert_eq!(items::check("python", &old).status, Status::Warn);
    let ok = FakeProbe::default().with(name, "C:/py/python.exe", "Python 3.12.1");
    let it = items::check("python", &ok);
    assert_eq!(it.status, Status::Ok);
    assert_eq!(it.version.as_deref(), Some("Python 3.12.1"));

    let old_node = FakeProbe::default().with("node", "C:/n/node.exe", "v16.20.0");
    assert_eq!(items::check("node", &old_node).status, Status::Warn);
    let new_node = FakeProbe::default().with("node", "C:/n/node.exe", "v24.22.1");
    assert_eq!(items::check("node", &new_node).status, Status::Ok);
}

#[test]
fn parse_version_handles_prefixes() {
    assert_eq!(items::parse_version("v24.22.1"), Some((24, 22)));
    assert_eq!(items::parse_version("git version 2.43.0.windows.1"), Some((2, 43)));
    assert_eq!(items::parse_version("Python 3.10"), Some((3, 10)));
    assert_eq!(items::parse_version("none"), None);
}

#[test]
fn engine_login_states() {
    let mut p = FakeProbe::default().with("claude", "C:/c/claude.exe", "2.1.0");
    p.runs.insert("claude".into(), Ok((0, "{\n  \"loggedIn\": true\n}".into())));
    let it = items::check("claude", &p);
    assert_eq!((it.status, it.action.is_none()), (Status::Ok, true));

    p.runs.insert("claude".into(), Ok((0, "{\"loggedIn\": false}".into())));
    let it = items::check("claude", &p);
    assert_eq!(it.status, Status::Warn);
    assert_eq!(it.action.unwrap().kind, ActionKind::Login);

    let mut c = FakeProbe::default().with("codex", "C:/c/codex.exe", "0.1.0");
    c.runs.insert("codex".into(), Ok((1, String::new())));
    assert_eq!(items::check("codex", &c).status, Status::Warn);
}

#[test]
fn lark_login_requires_cli_then_login() {
    let none = items::check("lark_login", &FakeProbe::default());
    assert_eq!(none.status, Status::Error);
    assert_eq!(none.action.unwrap().kind, ActionKind::Install);

    let mut p = FakeProbe::default().with("lark-cli", "C:/l/lark-cli.cmd", "1.0.0");
    let it = items::check("lark_login", &p);
    assert_eq!((it.status, it.action.unwrap().kind), (Status::Error, ActionKind::Login));
    p.lark_login = true;
    assert_eq!(items::check("lark_login", &p).status, Status::Ok);
}

/// 没装 ocr：错误 + 一键安装（npm 全局装 open-code-review）；装了就是正常，归在运行环境组。
#[test]
fn ocr_missing_offers_npm_install() {
    let it = items::check("ocr", &FakeProbe::default());
    assert_eq!((it.status, it.group), (Status::Error, Group::Runtime));
    assert_eq!(it.action.unwrap().kind, ActionKind::Install);
    let plan = install::plan_for("ocr", ActionKind::Install, Os::Windows).unwrap();
    assert!(
        matches!(&plan, Plan::Run { program, args, manual_hint } if program == "npm"
            && args == &["install", "-g", "@alibaba-group/open-code-review"]
            && manual_hint.contains("Node.js")),
        "{plan:?}"
    );
    let ok = FakeProbe::default().with("ocr", "C:/n/ocr.cmd", "0.3.1");
    let it = items::check("ocr", &ok);
    assert_eq!((it.status, it.version.as_deref()), (Status::Ok, Some("0.3.1")));
}

/// 用 pr-review 技能的机器人需要 ocr（技能清单的 requires 写了 ocr 也认）；查 bug 机器人不需要。
#[test]
fn review_bot_requires_ocr() {
    let review = Bot::new_review("r", "审查", "cli_r");
    assert!(required_ids(&review, &[skill("pr-review", &["python", "git"])]).contains(&"ocr"));
    let mut other = Bot::new_default("b", "n", "cli_x");
    other.skills = vec!["my-review".into()];
    assert!(required_ids(&other, &[skill("my-review", &["ocr"])]).contains(&"ocr"));
    let plain = Bot::new_default("c", "n", "cli_y");
    assert!(!required_ids(&plain, &[skill("db-query", &[])]).contains(&"ocr"));
}

#[test]
fn network_and_proxy_items() {
    let mut p = FakeProbe::default();
    assert_eq!(items::check("net_feishu", &p).status, Status::Error);
    p.reachable.push("open.feishu.cn".into());
    assert_eq!(items::check("net_feishu", &p).status, Status::Ok);

    // 有代理时检查的是代理地址，不是 api.anthropic.com。
    assert_eq!(items::check("net_anthropic", &p).status, Status::Warn);
    p.proxy = Some("http://127.0.0.1:7890".into());
    p.reachable.push("127.0.0.1".into());
    assert_eq!(items::check("net_anthropic", &p).status, Status::Ok);

    assert_eq!(items::check("system_proxy", &p).status, Status::Ok);
    p.env.insert("HTTPS_PROXY".into(), "http://x".into());
    let it = items::check("system_proxy", &p);
    assert_eq!(it.status, Status::Warn);
    assert_eq!(it.action.unwrap().kind, ActionKind::Fix);
}

fn skill(name: &str, requires: &[&str]) -> SkillInfo {
    SkillInfo {
        name: name.into(),
        display_name: name.into(),
        description: String::new(),
        requires: requires.iter().map(|s| s.to_string()).collect(),
        builtin: true,
    }
}

#[test]
fn required_ids_follow_engine_and_skills() {
    let mut bot = Bot::new_default("b", "n", "cli_x");
    bot.skills = vec!["chat-context".into()];
    let skills = [skill("chat-context", &["node", "lark-cli"])];
    let ids = required_ids(&bot, &skills);
    assert!(ids.contains(&"claude") && !ids.contains(&"codex"));
    assert!(ids.contains(&"lark_cli") && ids.contains(&"lark_login"));
    assert!(!ids.contains(&"net_anthropic") && !ids.contains(&"system_proxy"));

    bot.engine = Engine::Codex;
    let ids = required_ids(&bot, &skills);
    assert!(ids.contains(&"codex") && !ids.contains(&"claude"));
    // 按展示顺序且不重复。
    let mut sorted = ids.clone();
    sorted.dedup();
    assert_eq!(sorted, ids);
}

#[test]
fn ensure_ready_lists_blocking_items_and_ignores_warnings() {
    let mut bot = Bot::new_default("b", "n", "cli_x");
    bot.skills = vec![];
    let probe: Arc<dyn Probe> = Arc::new(FakeProbe::default());
    let err = ensure_ready_with(&probe, &bot, &[], ITEM_TIMEOUT).unwrap_err();
    assert!(err.starts_with("环境未就绪："), "{err}");
    assert!(err.contains("Node.js") && err.contains("Git") && err.contains("Claude Code CLI"), "{err}");

    // 只有警告（版本低 / 未登录）不拦启动。
    let name = if cfg!(windows) { "python" } else { "python3" };
    let mut p = FakeProbe::default()
        .with("node", "C:/n/node.exe", "v16.0.0")
        .with(name, "C:/py/python.exe", "Python 3.12.0")
        .with("git", "C:/g/git.exe", "git version 2.40.0")
        .with("lark-cli", "C:/l/lark-cli.cmd", "1.0")
        .with("claude", "C:/c/claude.exe", "2.1.0");
    p.lark_login = true;
    p.reachable.push("open.feishu.cn".into());
    p.runs.insert("claude".into(), Ok((0, "{\"loggedIn\": false}".into())));
    let probe: Arc<dyn Probe> = Arc::new(p);
    assert!(ensure_ready_with(&probe, &bot, &[], ITEM_TIMEOUT).is_ok());
}

fn item(id: &str, status: Status) -> EnvItem {
    let mut it = items::base(id);
    it.status = status;
    it
}

/// 审查 B1：只装了 Claude Code 时 codex 一项是错误，但它不是 Claude 机器人的所需项，不能拦启动。
#[test]
fn requirements_per_bot_ignore_unused_engine() {
    let mut claude_bot = Bot::new_default("b1", "一", "cli_a");
    claude_bot.skills = vec!["pr-review".into()];
    let mut codex_bot = Bot::new_default("b2", "二", "cli_b");
    codex_bot.engine = Engine::Codex;
    codex_bot.skills = vec![];
    let cfg = config::AppConfig { bots: vec![claude_bot, codex_bot], ..Default::default() };
    let req = requirements(&cfg, &[skill("pr-review", &["python", "git"])]);
    assert_eq!(req.base, BASE_IDS.to_vec());
    assert_eq!(req.engines, vec!["claude", "codex", "agy", "dsh"]);
    assert!(req.bots["b1"].contains(&"claude") && !req.bots["b1"].contains(&"codex"));
    assert!(req.bots["b1"].contains(&"ocr"));
    assert!(req.bots["b2"].contains(&"codex") && !req.bots["b2"].contains(&"ocr"));

    let env = vec![item("claude", Status::Ok), item("codex", Status::Error), item("git", Status::Ok), item("system_proxy", Status::Error)];
    assert!(blockers(&env, &req.bots["b1"]).is_empty(), "未选用的引擎和无关检查项不拦");
    let b2: Vec<&str> = blockers(&env, &req.bots["b2"]).iter().map(|i| i.id.as_str()).collect();
    assert_eq!(b2, vec!["codex"]);
    // 警告不拦
    let env = vec![item("git", Status::Warn)];
    assert!(blockers(&env, &req.bots["b1"]).is_empty());

    // agy 机器人只要 agy 这一个引擎
    let mut agy_bot = Bot::new_default("b3", "三", "cli_c");
    agy_bot.engine = Engine::Agy;
    agy_bot.skills = vec![];
    let cfg = config::AppConfig { bots: vec![agy_bot], ..Default::default() };
    let req = requirements(&cfg, &[]);
    assert!(req.bots["b3"].contains(&"agy") && !req.bots["b3"].contains(&"claude") && !req.bots["b3"].contains(&"codex"));
    let env = vec![item("claude", Status::Error), item("agy", Status::Error)];
    let b3: Vec<&str> = blockers(&env, &req.bots["b3"]).iter().map(|i| i.id.as_str()).collect();
    assert_eq!(b3, vec!["agy"]);
}

#[test]
fn requirements_serialize_for_frontend() {
    let cfg = config::AppConfig { bots: vec![Bot::new_default("b1", "一", "cli_a")], ..Default::default() };
    let v = serde_json::to_value(requirements(&cfg, &[])).unwrap();
    assert_eq!(v["base"][0], "node");
    assert_eq!(v["engines"], serde_json::json!(["claude", "codex", "agy", "dsh"]));
    assert!(v["bots"]["b1"].as_array().unwrap().iter().any(|x| x == "claude"));
}

#[test]
fn slow_item_times_out_without_blocking_others() {
    let p = FakeProbe { delay: Some(Duration::from_millis(500)), ..Default::default() };
    let probe: Arc<dyn Probe> = Arc::new(p);
    let started = std::time::Instant::now();
    let out = check_ids(&probe, &["node", "git"], Duration::from_millis(50));
    assert!(started.elapsed() < Duration::from_millis(400));
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|i| i.status == Status::Error && i.detail.contains("未完成")));
}

#[test]
fn check_all_returns_every_item_in_order() {
    let probe: Arc<dyn Probe> = Arc::new(FakeProbe::default());
    let ids: Vec<String> = check_all(&probe).into_iter().map(|i| i.id).collect();
    assert_eq!(ids, ALL_IDS);
}

#[test]
fn item_serializes_to_the_contract_shape() {
    let it = items::check("node", &FakeProbe::default());
    let v = serde_json::to_value(&it).unwrap();
    assert_eq!(v["status"], "error");
    assert_eq!(v["group"], "runtime");
    assert_eq!(v["action"]["kind"], "install");
    assert!(v.get("version").is_none());
    let v = serde_json::to_value(items::check("ocr", &FakeProbe::default())).unwrap();
    assert_eq!((v["action"]["kind"].as_str(), v["group"].as_str()), (Some("install"), Some("runtime")));
}

#[test]
fn plans_use_expected_packages() {
    let node = install::plan_for("node", ActionKind::Install, Os::Windows).unwrap();
    assert!(matches!(&node, Plan::Run { program, args, .. } if program == "winget" && args.contains(&"OpenJS.NodeJS.LTS".to_string())));
    let py = install::plan_for("python", ActionKind::Install, Os::Windows).unwrap();
    assert!(matches!(&py, Plan::Run { args, .. } if args.contains(&"Python.Python.3.12".to_string())));
    let git = install::plan_for("git", ActionKind::Install, Os::Mac).unwrap();
    assert!(matches!(&git, Plan::Run { program, .. } if program == "brew"));
    let claude = install::plan_for("claude", ActionKind::Install, Os::Windows).unwrap();
    assert!(matches!(&claude, Plan::Run { program, args, .. } if program == "npm" && args[2] == "@anthropic-ai/claude-code"));
    let login = install::plan_for("codex", ActionKind::Login, Os::Windows).unwrap();
    assert_eq!(login, Plan::Terminal { args: vec!["codex".into(), "login".into()] });
    assert!(matches!(install::plan_for("system_proxy", ActionKind::Fix, Os::Windows).unwrap(), Plan::Manual(_)));
    assert!(install::plan_for("net_feishu", ActionKind::Fix, Os::Windows).is_err());
}

#[derive(Default)]
struct FakeRunner {
    calls: Mutex<Vec<String>>,
    code: i32,
    /// 等登录时「睡」过几次（不真睡）。
    sleeps: Mutex<u32>,
}

impl Runner for FakeRunner {
    fn run(&self, program: &str, args: &[String], on_line: &mut dyn FnMut(&str)) -> Result<i32, String> {
        self.calls.lock().unwrap().push(format!("{program} {}", args.join(" ")));
        on_line("正在下载");
        Ok(self.code)
    }
    fn open_terminal(&self, args: &[String]) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("terminal {}", args.join(" ")));
        Ok(())
    }
    fn sleep(&self, _d: Duration) {
        *self.sleeps.lock().unwrap() += 1;
    }
}

/// 查到第 `ok_at` 次才说已登录，模拟用户在终端里慢慢扫码。
struct LoginsLater {
    inner: FakeProbe,
    checks: Mutex<u32>,
    ok_at: u32,
}

impl LoginsLater {
    fn new(inner: FakeProbe, ok_at: u32) -> Self {
        Self { inner, checks: Mutex::new(0), ok_at }
    }
    fn logged_in(&self) -> bool {
        let mut n = self.checks.lock().unwrap();
        *n += 1;
        *n >= self.ok_at
    }
}

impl Probe for LoginsLater {
    fn find(&self, name: &str) -> Option<PathBuf> {
        self.inner.find(name)
    }
    fn version(&self, program: &Path) -> Result<String, String> {
        self.inner.version(program)
    }
    fn run(&self, program: &Path, args: &[&str]) -> Result<(i32, String), String> {
        if args.first() == Some(&"auth") || args.first() == Some(&"login") {
            let body = if self.logged_in() { "{\"loggedIn\": true}" } else { "{\"loggedIn\": false}" };
            return Ok((0, body.into()));
        }
        self.inner.run(program, args)
    }
    fn lark_logged_in(&self) -> Result<(), String> {
        if self.logged_in() { Ok(()) } else { Err("未登录".into()) }
    }
    fn tcp_reach(&self, host: &str, port: u16) -> bool {
        self.inner.tcp_reach(host, port)
    }
    fn env_var(&self, key: &str) -> Option<String> {
        self.inner.env_var(key)
    }
    fn proxy(&self) -> Option<String> {
        self.inner.proxy()
    }
}

#[test]
fn fix_runs_injected_runner_and_streams_lines() {
    let runner = FakeRunner::default();
    let mut lines = Vec::new();
    let msg = install::fix("git", &FakeProbe::default(), &runner, Os::Windows, &mut |l| lines.push(l.to_string())).unwrap();
    assert!(msg.contains("安装完成"));
    assert!(runner.calls.lock().unwrap()[0].starts_with("winget install"));
    assert!(lines.iter().any(|l| l == "正在下载"));

    let failing = FakeRunner { code: 1, ..Default::default() };
    let err = install::fix("git", &FakeProbe::default(), &failing, Os::Windows, &mut |_| {}).unwrap_err();
    assert!(err.contains("退出码 1") && err.contains("git-scm.com"), "{err}");
}

#[test]
fn fix_opens_terminal_for_login_and_skips_healthy_items() {
    let mut p = FakeProbe::default().with("claude", "C:/c/claude.exe", "2.1.0");
    p.runs.insert("claude".into(), Ok((0, "{\"loggedIn\": false}".into())));
    // 第 1 次是 fix 开头的那次检查（没登录），第 3 次轮询时登录成功
    let late = LoginsLater::new(p, 3);
    let runner = FakeRunner::default();
    let mut lines = Vec::new();
    let msg = install::fix("claude", &late, &runner, Os::Windows, &mut |l| lines.push(l.to_string())).unwrap();
    assert_eq!(runner.calls.lock().unwrap()[0], "terminal claude auth login");
    assert_eq!(msg, "登录完成");
    assert!(lines.iter().any(|l| l == "已检测到登录完成"), "{lines:?}");
    assert_eq!(*runner.sleeps.lock().unwrap(), 2, "登录成功后不再继续轮询");

    let mut ok = FakeProbe::default().with("git", "C:/g/git.exe", "git version 2.40.0");
    ok.lark_login = true;
    let runner = FakeRunner::default();
    let msg = install::fix("git", &ok, &runner, Os::Windows, &mut |_| {}).unwrap();
    assert!(msg.contains("不需要修复"));
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[test]
fn login_wait_times_out_and_tells_user_to_recheck() {
    let mut p = FakeProbe::default().with("claude", "C:/c/claude.exe", "2.1.0");
    p.runs.insert("claude".into(), Ok((0, "{\"loggedIn\": false}".into())));
    let runner = FakeRunner::default();
    let mut lines = Vec::new();
    let err = install::fix("claude", &p, &runner, Os::Windows, &mut |l| lines.push(l.to_string())).unwrap_err();
    assert!(err.contains("重新检查"), "{err}");
    // 3 分钟 / 3 秒 = 60 次；每 15 秒报一次进度 = 12 条
    assert_eq!(*runner.sleeps.lock().unwrap(), 60);
    assert_eq!(lines.iter().filter(|l| l.starts_with("还在等待登录完成")).count(), 12);
}

/// lark-cli 登录走的是另一条判定（`lark_logged_in`），一并盯住。
#[test]
fn lark_login_is_detected_without_manual_recheck() {
    let p = FakeProbe::default().with("lark-cli", "C:/n/lark-cli.cmd", "1.0.87");
    let late = LoginsLater::new(p, 2);
    let runner = FakeRunner::default();
    let msg = install::fix("lark_login", &late, &runner, Os::Windows, &mut |_| {}).unwrap();
    assert_eq!(runner.calls.lock().unwrap()[0], "terminal lark-cli auth login");
    assert_eq!(msg, "登录完成");
}

#[test]
fn meegle_items_warn_when_missing_and_check_login() {
    let missing = items::check("meegle_cli", &FakeProbe::default());
    assert_eq!((missing.status, missing.group), (Status::Warn, Group::Feishu));
    assert_eq!(missing.action.unwrap().kind, ActionKind::Install);
    let login = items::check("meegle_login", &FakeProbe::default());
    assert_eq!(login.status, Status::Warn);

    let mut p = FakeProbe::default().with("meegle", "/npm/meegle", "1.0.27");
    p.runs.insert("meegle".into(), Ok((0, "{\n  \"authenticated\": true,\n  \"host\": \"project.feishu.cn\"\n}".into())));
    assert_eq!(items::check("meegle_cli", &p).status, Status::Ok);
    assert_eq!(items::check("meegle_login", &p).status, Status::Ok);
    // 超时 / 跑不起来：只提示稍后重查，不判成未登录、不给「去登录」
    p.runs.insert("meegle".into(), Err("超过 30 秒未结束，已终止".into()));
    let it = items::check("meegle_login", &p);
    assert_eq!(it.status, Status::Warn);
    assert!(it.detail.contains("重新检查") && it.action.is_none(), "{}", it.detail);
    p.runs.insert("meegle".into(), Ok((0, "{\"authenticated\": false}".into())));
    let it = items::check("meegle_login", &p);
    assert_eq!(it.status, Status::Error);
    assert_eq!(it.action.as_ref().unwrap().kind, ActionKind::Login);
    assert_eq!(
        install::plan_for("meegle_login", ActionKind::Login, Os::Windows).unwrap(),
        Plan::Terminal { args: vec!["meegle".into(), "auth".into(), "login".into()] }
    );
    assert!(matches!(install::plan_for("meegle_cli", ActionKind::Install, Os::Mac).unwrap(), Plan::Run { ref args, .. } if args.contains(&"@lark-project/meegle".to_string())));
}

/// 开机时网络 / 代理还没就绪：meegle 回 authenticated=false、退出码 2（连不上服务器），不能判成未登录。
#[test]
fn meegle_login_unreachable_retries_and_never_says_logged_out() {
    const UNREACHABLE: &str = "{\"authenticated\": false, \"host\": \"project.feishu.cn\", \"reason\": \"server unreachable: dial tcp: connectex\"}";
    const OK: &str = "{\"authenticated\": true, \"host\": \"project.feishu.cn\"}";
    let mut p = FakeProbe::default().with("meegle", "/npm/meegle", "1.0.28");
    // 前两次连不上，第三次连上：已登录
    p.run_seq.lock().unwrap().insert("meegle".into(), vec![Ok((2, UNREACHABLE.into())), Ok((2, UNREACHABLE.into()))]);
    p.runs.insert("meegle".into(), Ok((0, OK.into())));
    assert_eq!(items::check("meegle_login", &p).status, Status::Ok);
    // 一直连不上：警告，不给「去登录」
    p.runs.insert("meegle".into(), Ok((2, UNREACHABLE.into())));
    let it = items::check("meegle_login", &p);
    assert_eq!(it.status, Status::Warn, "{}", it.detail);
    assert!(it.action.is_none() && it.detail.contains("连不上") && it.detail.contains("server unreachable"), "{}", it.detail);
    // 退出码 1、令牌被拒：才是真没登录，带上原因
    p.runs.insert("meegle".into(), Ok((1, "{\"authenticated\": false, \"reason\": \"token rejected by server\"}".into())));
    let it = items::check("meegle_login", &p);
    assert_eq!(it.status, Status::Error);
    assert!(it.detail.contains("token rejected by server"), "{}", it.detail);
    assert_eq!(it.action.unwrap().kind, ActionKind::Login);
}

#[test]
fn meegle_required_only_when_a_bot_project_creates_work_items() {
    let mut cfg = config::AppConfig::default();
    let mut p = config::Project::new("git@x:a/b.git", "release/*", "AGENTS.md", "x", vec![]);
    cfg.projects.insert("demo".into(), p.clone());
    let mut bot = Bot::new_default("b", "n", "cli_x");
    assert!(bot.skills.iter().any(|s| s == "issue-record"));
    cfg.default_projects = vec!["demo".into()];
    assert!(!needs_meegle(&bot, &cfg));
    p.record.meegle = true;
    cfg.projects.insert("demo".into(), p);
    assert!(needs_meegle(&bot, &cfg));
    let ids = required_ids_for(&bot, &[], &cfg);
    assert!(ids.contains(&"meegle_cli") && ids.contains(&"meegle_login"));
    // 没启用 issue-record 技能就不需要
    bot.skills.retain(|s| s != "issue-record");
    assert!(!needs_meegle(&bot, &cfg));
    assert!(!required_ids_for(&bot, &[], &cfg).contains(&"meegle_cli"));
}

/// agy 要读版本再联网查登录，单项超时放宽到 3 倍；其他项不变。
#[test]
fn agy_item_gets_longer_timeout() {
    let base = std::time::Duration::from_secs(10);
    assert_eq!(item_timeout("agy", base), std::time::Duration::from_secs(30));
    assert_eq!(item_timeout("meegle_login", base), std::time::Duration::from_secs(60), "meegle 连不上服务器会重试");
    for id in ["claude", "codex", "node", "lark_login"] {
        assert_eq!(item_timeout(id, base), base, "{id}");
    }
}

/// 手动诊断用：真实环境跑一次 agy 检查项并打印耗时。`cargo test --lib real_agy_probe -- --ignored --nocapture`
#[test]
#[ignore]
fn real_agy_probe() {
    let p = SystemProbe;
    let t = std::time::Instant::now();
    let found = p.find("agy");
    eprintln!("find {:?} {:?}", found, t.elapsed());
    if let Some(path) = &found {
        let t = std::time::Instant::now();
        eprintln!("version {:?} {:?}", p.version(path), t.elapsed());
        let t = std::time::Instant::now();
        let r = p.run(path, &["models"]);
        eprintln!("models {:?} {:?}", r.as_ref().map(|(c, o)| (*c, o.len())), t.elapsed());
    }
    let t = std::time::Instant::now();
    let it = items::check("agy", &p);
    eprintln!("check {:?} {} {:?}", it.status, it.detail, t.elapsed());
}


#[test]
fn agy_models_parsed_from_cli_output() {
    use crate::commands_ext::parse_agy_models;
    let m = parse_agy_models("Fetching available models...
gemini-4-neon-high	Gemini 4 Neon (High)
gemini-4-carbon-low	Gemini 4 Carbon (Low)
");
    assert_eq!(m.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["gemini-4-neon-high", "gemini-4-carbon-low"]);
    assert_eq!(m[1].label, "Gemini 4 Carbon (Low)");
    assert!(parse_agy_models("not logged in").is_empty());
}

#[test]
fn codex_models_skip_hidden() {
    use crate::commands_ext::parse_codex_models;
    let json = r#"{"models":[
        {"slug":"gpt-6.2-sol","display_name":"GPT-6.2-Sol","visibility":"list"},
        {"slug":"gpt-reserve","display_name":"GPT-Reserve","visibility":"hide"},
        {"slug":"gpt-6-sol","display_name":"GPT-6-Sol"},
        {"display_name":"没有 slug"}
    ]}"#;
    let m = parse_codex_models(json);
    assert_eq!(m.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["gpt-6.2-sol", "gpt-6-sol"]);
    assert_eq!(m[0].label, "GPT-6.2-Sol");
    assert!(parse_codex_models("不是 JSON").is_empty());
    assert!(parse_codex_models("{}").is_empty());
}

#[test]
fn claude_models_from_initialize_response() {
    use crate::commands_ext::parse_claude_models;
    let stream = concat!(
        r#"{"type":"system","subtype":"hook_started"}"#, "
",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"beetle_models","response":{"models":["#,
        r#"{"value":"default","displayName":"Default (recommended)","description":"Opus 5.5"},"#,
        r#"{"value":"opus","displayName":"Opus","description":"Opus 5.5 · Best for everyday, complex tasks"},"#,
        r#"{"value":"claude-fable-5-2[1m]","displayName":"Fable","description":""},"#,
        r#"{"value":"gpt-6-sol","displayName":"Codex gpt-6-sol","description":"ChatGPT subscription"}"#,
        r#"]}}}"#, "
"
    );
    let m = parse_claude_models(stream);
    assert_eq!(m.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["opus", "claude-fable-5-2[1m]", "gpt-6-sol"], "default 等于不指定，跳过");
    assert_eq!(m[0].label, "Opus · Opus 5.5 · Best for everyday, complex tasks");
    assert_eq!(m[1].label, "Fable");
    assert!(parse_claude_models("{\"type\":\"result\"}").is_empty());
}

/// 手动诊断：实时拉取三个引擎的模型。`cargo test --lib real_engine_models -- --ignored --nocapture`
#[test]
#[ignore]
fn real_engine_models() {
    for e in [Engine::Claude, Engine::Codex, Engine::Agy] {
        let t = std::time::Instant::now();
        let m = crate::commands_ext::fetch_engine_models(e);
        eprintln!("{e:?} {} 个 {:?}：{:?}", m.len(), t.elapsed(), m.iter().map(|o| o.id.as_str()).collect::<Vec<_>>());
    }
}

#[test]
fn engine_models_cached_until_ttl_or_refresh() {
    use crate::commands_ext::{ModelOption, cached_engine_models};
    use std::cell::Cell;
    let cache = Default::default();
    let calls = Cell::new(0);
    let one = |_e: Engine| {
        calls.set(calls.get() + 1);
        vec![ModelOption { id: "m".into(), label: "M".into() }]
    };
    let ttl = Duration::from_secs(60);
    assert_eq!(cached_engine_models(&cache, Engine::Agy, false, ttl, one).len(), 1);
    cached_engine_models(&cache, Engine::Agy, false, ttl, one);
    assert_eq!(calls.get(), 1, "缓存期内不重新取");
    cached_engine_models(&cache, Engine::Agy, true, ttl, one);
    assert_eq!(calls.get(), 2, "刷新强制重新取");
    cached_engine_models(&cache, Engine::Claude, false, ttl, one);
    assert_eq!(calls.get(), 3, "按引擎分开缓存");
    cached_engine_models(&cache, Engine::Agy, false, Duration::ZERO, one);
    assert_eq!(calls.get(), 4, "过期后重新取");
    // 没取到不缓存
    let empty = |_e: Engine| {
        calls.set(calls.get() + 1);
        vec![]
    };
    cached_engine_models(&cache, Engine::Codex, false, ttl, empty);
    cached_engine_models(&cache, Engine::Codex, false, ttl, empty);
    assert_eq!(calls.get(), 6, "空列表不缓存，下次再试");
}


#[test]
fn dsh_login_is_default_provider_has_models() {
    let _home = crate::test_support::test_home();
    let out = |default: &str, tencent_models: &str| {
        format!(
            "BEETLE_DSH_MODELS {{\"default\":{{\"provider\":\"{default}\",\"model\":\"m\"}},\"providers\":[{{\"id\":\"deepseek-official\",\"models\":[{{\"id\":\"deepseek-flash\"}}]}},{{\"id\":\"tencent-lkeap\",\"models\":[{tencent_models}]}}]}}\n"
        )
    };
    let probe = |stdout: Result<(i32, String), String>| {
        let mut p = FakeProbe::default().with("dsh", "C:/node/dsh.cmd", "0.2.2-rc.1");
        p.runs.insert("dsh".into(), stdout);
        p
    };
    let it = items::check("dsh", &probe(Ok((0, out("deepseek-official", "")))));
    assert_eq!(it.status, Status::Ok, "{}", it.detail);
    assert_eq!(it.version.as_deref(), Some("0.2.2-rc.1"));
    assert_eq!(items::check("dsh", &probe(Ok((0, out("tencent-lkeap", ""))))).status, Status::Warn, "腾讯云没设 Key，列不出模型");
    assert_eq!(items::check("dsh", &probe(Ok((0, out("tencent-lkeap", "{\"id\":\"deepseek-v3.1\"}"))))).status, Status::Ok);
    assert_eq!(items::check("dsh", &probe(Ok((1, "dsh: 出错".into())))).status, Status::Warn, "看不懂输出：无法确认");
    assert_eq!(items::check("dsh", &FakeProbe::default()).status, Status::Error, "没装");
}


/// 手动诊断用：真实环境跑 dsh 检查项和模型列表。`cargo test --lib real_dsh_probe -- --ignored --nocapture`
#[test]
#[ignore]
fn real_dsh_probe() {
    let t = std::time::Instant::now();
    let it = items::check("dsh", &SystemProbe);
    eprintln!("check {:?} {} {:?}", it.status, it.detail, t.elapsed());
    let t = std::time::Instant::now();
    let m = crate::commands_ext::fetch_engine_models(crate::store::config::Engine::Dsh);
    eprintln!("models {:?} {:?}", m, t.elapsed());
}
