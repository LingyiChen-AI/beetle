//! DeepSeek Harness（`dsh`）引擎（dsh 0.2.2-rc.1，2026-12-19 本机实测）。
//!
//! 启动参数：`--profile headless [--patch <守卫>] [--patch <模型>] --json --permission-mode danger-full-access
//! --approval-policy never [--session-id <id>] -`，prompt 从 stdin 读（`-`），读到 EOF 开始执行。
//! - 权限：和 Claude 的 bypassPermissions 一样整体放开（无人值守没人点审批，`ask` 会把需要审批的调用全拒掉），
//!   禁止清单由守卫插件先判：工作目录 `.agents/beetle-dsh.yml` 这个 patch 把 `.agents/beetle-dsh-guard.mjs`
//!   挂进 dsh，插件用 `ctx.tools.guard` 在每次工具调用前调 `beetle --agy-guard`，和 agy 共用一份规则
//!   （见 `dsh_guard.mjs`、`crate::agy_guard`）。实测 `git push`、改 `AGENTS.md` 都被拒。
//! - 模型：dsh 没有 `--model`，模型在 `agent-default-model` 插件的配置里（提供方 + 模型）。机器人指定的模型
//!   存成 `提供方/模型`（如 `deepseek-official/deepseek-v4-pro`、`tencent-lkeap/deepseek-v3.1`），拉起时多挂一个
//!   patch `.agents/beetle-dsh-model.yml`，两者从环境变量 `BEETLE_DSH_PROVIDER` / `BEETLE_DSH_MODEL` 读（patch 支持 `!!js`）。
//!   不指定就不挂，用 dsh 自己配置的默认模型。
//! - 可选的提供方和模型不写死，按 dsh 实际配置列：挂 `dsh_models.mjs` 插件跑一次 dsh（同一个 patch 禁用
//!   headless-runner，不执行任务、不调模型），插件用 dsh 自己的模型目录列出每个提供方的模型和当前默认模型。
//!   官方 DeepSeek、用户在 dsh 里配的腾讯云等 OpenAI 兼容网关（`llm-pi-ai` 的 providers）都会列出来（实测约 4 秒）。
//! - 说明文件和技能：dsh 读工作目录的 `AGENTS.md` 和 `.agents/skills`，与 agy 相同，不用另写。
//! - 各提供方的 Key 在用户自己定的环境变量里（官方是 `DEEPSEEK_API_KEY`，自定义网关看 `apiKeyEnv`）。
//!   客户端启动后才设的变量不在本进程环境里，所以拉起 dsh 时把用户环境变量的最新值一起带上（见 `user_env`）。
//!
//! 事件流（`--json`，见 tests/fixtures/agent/dsh-*.jsonl）：
//! - `{"type":"session","sessionId":...}`：会话 id，续聊用 `--session-id`。
//! - `{"type":"tool_call","tool":"pwsh","input":{"command":...}}` / `{"type":"tool_result","status":"error","result":...}`。
//! - `{"type":"status","phase":"step_end","usage":{...}}`：每步的用量（增量，`inputTokens` 不含缓存命中）。
//! - `{"type":"text"}` / `{"type":"thinking"}`：过程文字，不用。
//! - `{"type":"final","reason":{"kind":"completed"|"error",...},"text":...}`：最终结果；`kind` 不是 completed 时
//!   错误在 `reason.error.message`。进程被杀 / 崩溃 = 没有 final 行 = 没有 Final。

use super::steps::{classify_command, truncate_chars};
use super::{AgentEngine, AgentEvent, AgentRequest, LaunchSpec, common_env};
use crate::store::config::Engine;
use crate::store::runs::{RunUsage, StepKind};
use serde_json::Value;
use std::path::Path;

pub struct Dsh;

/// 守卫插件（`.agents/` 下）：源码随客户端打包，`workspace::prepare` 每次运行前写入。
pub const GUARD_PLUGIN: &str = "beetle-dsh-guard.mjs";
pub const GUARD_PLUGIN_SRC: &str = include_str!("dsh_guard.mjs");
/// 挂守卫插件的 patch（`.agents/` 下，插件路径相对它解析）。
pub const GUARD_PATCH: &str = "beetle-dsh.yml";
/// 指定模型的 patch（`.agents/` 下），提供方 / 模型取自 `PROVIDER_ENV` / `MODEL_ENV`。
pub const MODEL_PATCH: &str = "beetle-dsh-model.yml";
pub const PROVIDER_ENV: &str = "BEETLE_DSH_PROVIDER";
pub const MODEL_ENV: &str = "BEETLE_DSH_MODEL";
/// 模型 patch 的内容：`agent-default-model` 的配置整体替换成机器人指定的提供方 + 模型。
pub const MODEL_PATCH_SRC: &str = "# Beetle 生成：机器人指定了模型时挂上，提供方 / 模型来自环境变量 BEETLE_DSH_PROVIDER / BEETLE_DSH_MODEL\n\
- id: agent-default-model\n  config:\n    provider: !!js process.env.BEETLE_DSH_PROVIDER\n    model: !!js process.env.BEETLE_DSH_MODEL\n";

/// 列模型的插件和挂它的 patch（放在客户端数据目录 `dsh/` 下，不在群工作目录里）。
pub const MODELS_PLUGIN: &str = "beetle-dsh-models.mjs";
pub const MODELS_PLUGIN_SRC: &str = include_str!("dsh_models.mjs");
pub const MODELS_PATCH: &str = "beetle-dsh-models.yml";
pub const MODELS_PATCH_SRC: &str = "# Beetle 生成：列出 dsh 实际配置的提供方和模型后退出（禁用 headless-runner，不执行任务）\n\
- id: headless-runner\n  disabled: true\n- insert:\n    - id: beetle-models\n      name: ./beetle-dsh-models.mjs\n";
/// 插件输出那一行的前缀。
const MODELS_MARK: &str = "BEETLE_DSH_MODELS ";

/// 机器人配置里的模型 `提供方/模型` 拆开；没有 `/`（提供方未知）返回 None，按 dsh 默认模型跑。
/// 提供方路由名不含 `/`，模型 id 可以含（如 `deepseek/deepseek-chat`），所以按第一个 `/` 拆。
pub fn split_model(m: &str) -> Option<(&str, &str)> {
    let (p, m) = m.trim().split_once('/')?;
    (!p.trim().is_empty() && !m.trim().is_empty()).then(|| (p.trim(), m.trim()))
}

/// 一个提供方的一个模型。
#[derive(Debug, Clone, PartialEq)]
pub struct DshModel {
    pub provider: String,
    pub provider_name: String,
    pub id: String,
    pub name: String,
}

impl DshModel {
    /// 存进机器人配置的值：`提供方/模型`。
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

/// dsh 实际配置：当前默认模型（`提供方/模型`）和所有可选模型。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DshModels {
    pub default: Option<String>,
    pub models: Vec<DshModel>,
}

/// 解析插件输出（stdout 里 `BEETLE_DSH_MODELS {...}` 那一行）。找不到那一行返回 None。
pub fn parse_models(stdout: &str) -> Option<DshModels> {
    let line = stdout.lines().find_map(|l| l.trim().strip_prefix(MODELS_MARK))?;
    let v: Value = serde_json::from_str(line).ok()?;
    let s = |x: &Value| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let default = match (s(&v["default"]["provider"]), s(&v["default"]["model"])) {
        (Some(p), Some(m)) => Some(format!("{p}/{m}")),
        _ => None,
    };
    let mut models = Vec::new();
    for p in v["providers"].as_array().into_iter().flatten() {
        let Some(pid) = s(&p["id"]) else { continue };
        let pname = s(&p["name"]).unwrap_or_else(|| pid.clone());
        for m in p["models"].as_array().into_iter().flatten() {
            let Some(id) = s(&m["id"]) else { continue };
            let name = s(&m["name"]).unwrap_or_else(|| id.clone());
            models.push(DshModel { provider: pid.clone(), provider_name: pname.clone(), id, name });
        }
    }
    Some(DshModels { default, models })
}

/// 把列模型的插件和 patch 写到 `dir`（内容不变就不写），返回 patch 路径。
pub fn ensure_models_patch(dir: &Path) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    for (name, src) in [(MODELS_PLUGIN, MODELS_PLUGIN_SRC), (MODELS_PATCH, MODELS_PATCH_SRC)] {
        let p = dir.join(name);
        if std::fs::read_to_string(&p).ok().as_deref() != Some(src) {
            std::fs::write(&p, src).map_err(|e| format!("写 {} 失败：{e}", p.display()))?;
        }
    }
    Ok(dir.join(MODELS_PATCH))
}

/// 列模型的命令行参数（任务文字只是占位，headless-runner 被禁用，不会执行）。
pub fn list_models_args(patch: &Path) -> Vec<String> {
    ["--profile", "headless", "--patch", &fwd(patch), "--json", "list models"].iter().map(|s| s.to_string()).collect()
}

/// 客户端数据目录里放列模型插件的位置。
pub fn models_dir() -> std::path::PathBuf {
    crate::platform::paths::data_dir().join("dsh")
}

/// 最近一次取到的 dsh 配置（环境检查、设置页取模型时更新），给「默认模型」显示用，不另外拉起 dsh。
static LAST: std::sync::Mutex<Option<DshModels>> = std::sync::Mutex::new(None);

pub fn remember(m: &DshModels) {
    // 单测并行跑，进程内共享的值会串到别的测试里
    if cfg!(test) {
        return;
    }
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
}

/// 最近一次取到的 dsh 默认模型（`提供方/模型`）。
pub fn last_default() -> Option<String> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.default.clone())
}

/// 用户环境变量的最新值（Windows 读 `HKCU\Environment` 里的 `REG_SZ`；`Path`、`TEMP`、`TMP` 不动）。
/// 各提供方的 Key 变量名是用户自己在 dsh 里定的，客户端不知道是哪几个，所以整体带上。
pub fn user_env() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("reg");
        cmd.args(["query", r"HKCU\Environment"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(child) = crate::platform::proc::spawn_hidden(&mut cmd) else { return vec![] };
        let Ok(out) = crate::platform::proc::wait_output_timeout(child, std::time::Duration::from_secs(5)) else { return vec![] };
        parse_reg_env(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(windows))]
    {
        vec![]
    }
}

/// `reg query HKCU\Environment` 的输出：`    NAME    REG_SZ    value`，只取 `REG_SZ`（`REG_EXPAND_SZ` 里有 `%VAR%` 要展开，不碰）。
pub fn parse_reg_env(out: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for line in out.lines() {
        let mut it = line.split_whitespace();
        let (Some(name), Some(kind)) = (it.next(), it.next()) else { continue };
        if kind != "REG_SZ" || ["path", "temp", "tmp"].contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let value = it.collect::<Vec<_>>().join(" ");
        if !value.is_empty() {
            v.push((name.to_string(), value));
        }
    }
    v
}

/// 守卫 patch 的内容：插件配置里写客户端程序、规则文件和工作目录的绝对路径。
pub fn guard_patch(exe: &str, rules: &str, cwd: &str) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    format!(
        "# Beetle 生成：每次工具调用前由 beetle --agy-guard 判定禁止清单\n- insert:\n    - id: beetle-guard\n      name: ./{GUARD_PLUGIN}\n      config:\n        exe: {}\n        rules: {}\n        cwd: {}\n",
        q(exe),
        q(rules),
        q(cwd)
    )
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

impl AgentEngine for Dsh {
    fn engine(&self) -> Engine {
        Engine::Dsh
    }

    fn launch(&self, program: &Path, req: &AgentRequest) -> LaunchSpec {
        let agents = req.workspace.join(".agents");
        let mut args: Vec<String> = vec!["--profile".into(), "headless".into()];
        // 用户环境变量的最新值垫底（各提供方的 Key），客户端自己设的变量排在后面覆盖
        let mut env = if cfg!(test) { vec![] } else { user_env() };
        env.extend(common_env(req));
        let guard = agents.join(GUARD_PATCH);
        if guard.is_file() {
            args.push("--patch".into());
            args.push(fwd(&guard));
        }
        let model_patch = agents.join(MODEL_PATCH);
        if let Some((provider, model)) = req.model.as_deref().and_then(split_model)
            && model_patch.is_file()
        {
            args.push("--patch".into());
            args.push(fwd(&model_patch));
            env.push((PROVIDER_ENV.into(), provider.into()));
            env.push((MODEL_ENV.into(), model.into()));
        }
        for a in ["--json", "--permission-mode", "danger-full-access", "--approval-policy", "never"] {
            args.push(a.into());
        }
        if let Some(id) = &req.resume_session {
            args.push("--session-id".into());
            args.push(id.clone());
        }
        args.push("-".into());
        LaunchSpec {
            program: program.to_path_buf(),
            args,
            cwd: req.workspace.clone(),
            env,
            stdin: req.prompt.clone(),
            last_message_file: None,
        }
    }

    fn parse_line(&self, line: &[u8]) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return vec![];
        };
        match v["type"].as_str().unwrap_or("") {
            "session" => v["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|id| vec![AgentEvent::Session(id.to_string())])
                .unwrap_or_default(),
            "tool_call" => {
                let name = v["tool"].as_str().unwrap_or("工具");
                if SILENT_TOOLS.contains(&name) { vec![] } else { vec![tool_step(name, &v["input"])] }
            }
            "tool_result" if v["status"] == "error" => vec![AgentEvent::Step {
                kind: StepKind::Tool,
                title: "工具调用失败".into(),
                detail: truncate_chars(v["result"].as_str().unwrap_or("工具执行失败"), 500),
            }],
            "status" if v["phase"] == "step_end" => step_usage(&v["usage"]).map(AgentEvent::Usage).into_iter().collect(),
            "final" => parse_final(&v),
            _ => vec![],
        }
    }

    fn final_from_files(&self, _spec: &LaunchSpec) -> Option<String> {
        None
    }
}

/// 只做进度展示、不算一步的工具（dsh 自己的任务清单）。
const SILENT_TOOLS: &[&str] = &["todo_write"];

fn tool_step(name: &str, input: &Value) -> AgentEvent {
    if (name == "pwsh" || name == "bash")
        && let Some(cmd) = input["command"].as_str()
    {
        let (kind, title) = classify_command(cmd);
        return AgentEvent::Step {
            kind,
            title,
            detail: truncate_chars(cmd, 2000),
        };
    }
    let summary = ["file_path", "path", "pattern", "url", "query", "description"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("");
    let title = if summary.is_empty() {
        name.to_string()
    } else {
        format!("{name} {}", truncate_chars(summary, 120))
    };
    AgentEvent::Step {
        kind: StepKind::Tool,
        title,
        detail: truncate_chars(&input.to_string(), 500),
    }
}

/// 每步结束时的用量（增量，runner 累加）。
fn step_usage(u: &Value) -> Option<RunUsage> {
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let usage = RunUsage {
        input_tokens: n("inputTokens"),
        output_tokens: n("outputTokens"),
        cache_read_tokens: n("cacheReadTokens"),
        cache_write_tokens: n("cacheWriteTokens"),
        ..Default::default()
    };
    (usage.total() > 0).then_some(usage)
}

fn parse_final(v: &Value) -> Vec<AgentEvent> {
    let reason = &v["reason"];
    let kind = reason["kind"].as_str().unwrap_or("");
    if kind != "completed" {
        let msg = reason["error"]["message"].as_str().unwrap_or("").trim();
        let msg = if msg.is_empty() {
            format!("dsh 运行没有完成（{}）", if kind.is_empty() { "未知" } else { kind })
        } else {
            msg.to_string()
        };
        return vec![AgentEvent::Error(truncate_chars(&msg, 2000))];
    }
    let text = v["text"].as_str().unwrap_or("").trim();
    if text.is_empty() {
        return vec![AgentEvent::Error("dsh 没有给出最终结果".into())];
    }
    vec![AgentEvent::Final(text.to_string())]
}

#[cfg(test)]
mod tests {
    use super::super::{fixture, parse_all};
    use super::*;
    use std::path::PathBuf;

    fn req(ws: &Path, resume: Option<&str>, model: Option<&str>) -> AgentRequest {
        AgentRequest {
            model: model.map(String::from),
            workspace: ws.to_path_buf(),
            runtime_json: ws.join("beetle.runtime.json"),
            prompt: "查一下\n\"引号\"".into(),
            resume_session: resume.map(String::from),
            proxy: None,
            extra_writable_dirs: vec![],
            extra_env: vec![],
        }
    }

    #[test]
    fn dsh_launch_args_exact() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        // 工作目录还没准备（起草模板的临时目录）：不挂 patch，指定了模型也不挂
        let spec = Dsh.launch(Path::new("dsh"), &req(ws, None, Some("deepseek-official/deepseek-v4-pro")));
        assert_eq!(
            spec.args,
            ["--profile", "headless", "--json", "--permission-mode", "danger-full-access", "--approval-policy", "never", "-"]
        );
        assert_eq!(spec.stdin, "查一下\n\"引号\"", "prompt 原样从 stdin 进");
        assert_eq!(spec.cwd, PathBuf::from(ws));
        assert_eq!(spec.last_message_file, None);

        std::fs::create_dir_all(ws.join(".agents")).unwrap();
        std::fs::write(ws.join(".agents").join(GUARD_PATCH), "[]").unwrap();
        std::fs::write(ws.join(".agents").join(MODEL_PATCH), MODEL_PATCH_SRC).unwrap();
        let g = fwd(&ws.join(".agents").join(GUARD_PATCH));
        let m = fwd(&ws.join(".agents").join(MODEL_PATCH));

        let spec = Dsh.launch(Path::new("dsh"), &req(ws, Some("session-1"), None));
        assert_eq!(
            spec.args,
            [
                "--profile", "headless", "--patch", &g, "--json", "--permission-mode", "danger-full-access",
                "--approval-policy", "never", "--session-id", "session-1", "-"
            ]
        );
        assert!(!spec.env.iter().any(|(k, _)| k == MODEL_ENV), "没指定模型就用 dsh 自己的默认");

        let spec = Dsh.launch(Path::new("dsh"), &req(ws, None, Some("tencent-lkeap/deepseek-v3.1")));
        assert_eq!(&spec.args[..6], ["--profile", "headless", "--patch", g.as_str(), "--patch", m.as_str()]);
        assert_eq!(spec.args.last().unwrap(), "-");
        assert!(spec.env.contains(&(PROVIDER_ENV.into(), "tencent-lkeap".into())));
        assert!(spec.env.contains(&(MODEL_ENV.into(), "deepseek-v3.1".into())));

        // 不带提供方的旧写法不知道该走哪家：不挂模型 patch，用 dsh 默认
        let spec = Dsh.launch(Path::new("dsh"), &req(ws, None, Some("deepseek-v4-pro")));
        assert!(!spec.args.contains(&m), "{:?}", spec.args);
        assert!(!spec.env.iter().any(|(k, _)| k == MODEL_ENV || k == PROVIDER_ENV));
    }

    #[test]
    fn split_model_by_first_slash() {
        assert_eq!(split_model("deepseek-official/deepseek-v4-pro"), Some(("deepseek-official", "deepseek-v4-pro")));
        assert_eq!(split_model(" openrouter/deepseek/deepseek-chat "), Some(("openrouter", "deepseek/deepseek-chat")));
        assert_eq!(split_model("deepseek-v4-pro"), None);
        assert_eq!(split_model("/x"), None);
        assert_eq!(split_model("p/"), None);
    }

    #[test]
    fn parse_models_from_plugin_output() {
        // 2026-12-19 实测输出（官方 + 用 patch 配的腾讯云网关）
        let out = concat!(
            "noise\n",
            r#"BEETLE_DSH_MODELS {"default":{"provider":"tencent-lkeap","model":"deepseek-v3.1"},"providers":["#,
            r#"{"id":"deepseek-official","name":"DeepSeek","models":[{"id":"deepseek-flash","name":"DeepSeek-V4.1-Flash","description":null},{"id":"deepseek-v4-pro","name":"DeepSeek-V4-Pro"}],"error":null},"#,
            r#"{"id":"deepseek-account","name":"DeepSeek Account","models":[],"error":null},"#,
            r#"{"id":"tencent-lkeap","name":"腾讯云 DeepSeek","models":[{"id":"deepseek-v3.1","name":"DeepSeek V3.1"},{"id":"deepseek-r1"},{"name":"没有 id"}],"error":null}]}"#,
            "\n"
        );
        let m = parse_models(out).unwrap();
        assert_eq!(m.default.as_deref(), Some("tencent-lkeap/deepseek-v3.1"));
        let keys: Vec<String> = m.models.iter().map(DshModel::key).collect();
        assert_eq!(
            keys,
            ["deepseek-official/deepseek-flash", "deepseek-official/deepseek-v4-pro", "tencent-lkeap/deepseek-v3.1", "tencent-lkeap/deepseek-r1"]
        );
        assert_eq!(m.models[2].provider_name, "腾讯云 DeepSeek");
        assert_eq!(m.models[3].name, "deepseek-r1", "没有名称用 id");
        assert_eq!(parse_models("dsh: a task is required"), None);
    }

    #[test]
    fn models_patch_written_once_and_args() {
        let dir = tempfile::tempdir().unwrap();
        let p = ensure_models_patch(&dir.path().join("dsh")).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), MODELS_PATCH_SRC);
        assert!(MODELS_PATCH_SRC.contains("name: ./beetle-dsh-models.mjs") && MODELS_PATCH_SRC.contains("disabled: true"));
        assert_eq!(std::fs::read_to_string(dir.path().join("dsh").join(MODELS_PLUGIN)).unwrap(), MODELS_PLUGIN_SRC);
        assert!(MODELS_PLUGIN_SRC.contains("BEETLE_DSH_MODELS "));
        let a = list_models_args(&p);
        assert_eq!(a[..3], ["--profile", "headless", "--patch"]);
        assert!(!a.contains(&"-".to_string()), "列模型不读 stdin");
        ensure_models_patch(&dir.path().join("dsh")).unwrap();
    }

    #[test]
    fn reg_env_takes_plain_strings_only() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %USERPROFILE%\\bin\r\n    TEMP    REG_SZ    C:\\t\r\n    DEEPSEEK_API_KEY    REG_SZ    sk-1\r\n    TENCENT_LKEAP_API_KEY    REG_SZ    sk 2\r\n    X    REG_DWORD    0x1\r\n";
        assert_eq!(
            parse_reg_env(out),
            [("DEEPSEEK_API_KEY".to_string(), "sk-1".to_string()), ("TENCENT_LKEAP_API_KEY".to_string(), "sk 2".to_string())]
        );
    }

    #[test]
    fn guard_patch_quotes_paths_and_points_at_plugin() {
        let y = guard_patch(r"C:\Program Files\Beetle\beetle.exe", "C:/ws/g/.agents/beetle-guard.json", "C:/ws/g");
        assert!(y.contains("name: ./beetle-dsh-guard.mjs"), "{y}");
        assert!(y.contains(r#"exe: "C:\\Program Files\\Beetle\\beetle.exe""#), "带空格和反斜杠的路径要按 JSON 字符串转义：{y}");
        assert!(y.contains(r#"rules: "C:/ws/g/.agents/beetle-guard.json""#), "{y}");
        assert!(GUARD_PLUGIN_SRC.contains("ctx.tools.guard"));
        assert!(GUARD_PLUGIN_SRC.contains("--agy-guard"));
        assert!(MODEL_PATCH_SRC.contains("process.env.BEETLE_DSH_MODEL"));
    }

    #[test]
    fn dsh_ok_fixture_yields_session_steps_usage_and_final() {
        let ev = parse_all(&Dsh, &fixture("dsh-ok.jsonl"));
        assert!(matches!(ev.first(), Some(AgentEvent::Session(s)) if s.starts_with("session-")));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Step { title, .. } if title.starts_with("glob"))), "{ev:?}");
        let total: u64 = ev.iter().filter_map(|e| if let AgentEvent::Usage(u) = e { Some(u.total()) } else { None }).sum();
        assert_eq!(total, 6928 + 7006, "每步用量都要计入");
        assert!(matches!(ev.last(), Some(AgentEvent::Final(t)) if t.contains("hello")));
        assert_eq!(ev.iter().filter(|e| matches!(e, AgentEvent::Final(_))).count(), 1);
    }

    #[test]
    fn dsh_denied_tool_yields_failure_step() {
        let ev = parse_all(&Dsh, &fixture("dsh-denied.jsonl"));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Step { detail, .. } if detail.contains("git push") && detail.contains("Beetle"))), "{ev:?}");
        assert!(matches!(ev.last(), Some(AgentEvent::Final(_))));
    }

    #[test]
    fn dsh_error_final_yields_error_not_final() {
        let ev = parse_all(&Dsh, &fixture("dsh-error.jsonl"));
        assert!(matches!(ev.last(), Some(AgentEvent::Error(m)) if m.contains("no-such-model")), "{ev:?}");
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_))));
    }

    #[test]
    fn dsh_no_final_yields_no_final() {
        let text: String = fixture("dsh-ok.jsonl").lines().filter(|l| !l.contains("\"type\":\"final\"")).collect::<Vec<_>>().join("\n");
        let ev = parse_all(&Dsh, &text);
        assert!(!ev.is_empty());
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_) | AgentEvent::Error(_))), "{ev:?}");
    }

    #[test]
    fn dsh_pwsh_is_classified_and_garbage_ignored() {
        let line = br#"{"type":"tool_call","callId":"c1","tool":"pwsh","input":{"description":"x","command":"python C:/x/chat-context/scripts/chat_context.py --limit 20"}}"#;
        assert!(matches!(&Dsh.parse_line(line)[..], [AgentEvent::Step { kind: StepKind::ReadChat, .. }]));
        assert!(Dsh.parse_line(b"not json").is_empty());
        assert!(Dsh.parse_line(br#"{"type":"tool_call","tool":"todo_write","input":{}}"#).is_empty(), "任务清单不算步骤");
        assert!(Dsh.parse_line(br#"{"type":"text","text":"thinking aloud"}"#).is_empty(), "过程文字不当最终结果");
        assert!(Dsh.parse_line(br#"{"type":"tool_result","callId":"c1","status":"completed","result":"ok"}"#).is_empty());
    }
}
