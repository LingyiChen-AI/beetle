//! Antigravity CLI（`agy`）引擎（agy 1.5.18，2026-12-01 本机实测）。
//!
//! 启动参数：`--input-format stream-json --output-format stream-json -p=`，续聊加 `--conversation <id>`，
//! 额外可写目录逐个 `--add-dir <dir>`。注意 `-p` 会把下一个参数吞成提示词，所以必须写成 `-p=`（空提示），
//! 其他选项都放在它前面。
//! 子进程带 `AGY_CLI_DISABLE_AUTO_UPDATE=1`：agy 启动时会联网检查更新，可能拖慢甚至中途替换程序。
//! prompt 走 stdin：一行 NDJSON `{"event":"user","message":{"content":"<prompt>"}}`，读到 EOF 结束。
//!
//! 项目级加载实测：工作目录下的 `AGENTS.md` 会被读入；`.agents/hooks.json` 里的 `PreToolUse` 钩子会执行，
//! 返回 `{"decision":"deny"}` 时工具调用被拦下，钩子自己报错（非 0 退出）时同样被拦下（失败即拒绝）。
//! agy 的 `permissions.deny` 只认整条命令完全相同（`command(git status)` 拦不住 `git status --short`），
//! 所以禁止清单不用它，改由钩子调 `beetle.exe --agy-guard` 判定（见 `crate::agy_guard`）。
//! 钩子对其余调用返回 `allow`，这样非交互模式下不需要 `--dangerously-skip-permissions` 也能跑命令。
//!
//! 终端沙箱（2026-12-01 实测，agy 1.5.20）：命令默认在 agy 的终端沙箱里跑，写工作目录外（如代码缓存）会
//! `Permission denied`；`--add-dir` 只放开文件工具，不放开终端沙箱，`enableTerminalSandbox:false` 在非交互模式下也无效。
//! 沙箱里失败后 agy 会申请「在沙箱外运行」，这个申请钩子批不了（agy 规定钩子的 allow 不能绕过离开沙箱的确认），
//! 非交互模式又没人点确认，于是被自动拒绝、整次运行没有结果。所以启动时用 `--settings` 加允许规则
//! `command(*)`：沙箱外运行由规则批准；禁止清单仍由钩子先判（实测加了这条规则后 `git push` 照样被钩子拒绝）。
//!
//! 事件流（见 tests/fixtures/agent/agy-*.jsonl）：
//! - `{"event":"init","conversation_id":...}`：会话 id，续聊用。
//! - `{"event":"step_update","step_update":{...}}`：`step_type` 为 `user_input` / `agent_response` / `tool`；
//!   `state` 为 `ACTIVE` / `DONE` / `ERROR`。工具在 `ACTIVE` 时登记一步（`tool_info.parameters`），
//!   `ERROR` 时补一步失败原因（如被钩子拒绝）；`agent_response` 的 `text_delta` 是流式片段，不记步骤。
//! - `{"event":"result","result":{"status":"SUCCESS","response":...}}`：最终结果；`status` 不是 SUCCESS 时
//!   错误在 `result.error`。进程被杀 / 崩溃 = 没有 result 行 = 没有 Final。

use super::steps::{classify_command, truncate_chars};
use super::{AgentEngine, AgentEvent, AgentRequest, LaunchSpec, common_env};
use crate::store::config::Engine;
use crate::store::runs::{RunUsage, StepKind};
use serde_json::{Value, json};
use std::path::Path;

pub struct Agy;

/// 本次会话的设置（不落盘）：允许命令在沙箱外运行，见模块说明「终端沙箱」。禁止清单由钩子先判。
pub const UNSANDBOXED_ALLOW: &str = r#"{"permissions":{"allow":["command(*)"]}}"#;

impl AgentEngine for Agy {
    fn engine(&self) -> Engine {
        Engine::Agy
    }

    fn launch(&self, program: &Path, req: &AgentRequest) -> LaunchSpec {
        let mut args: Vec<String> = ["--input-format", "stream-json", "--output-format", "stream-json"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        args.push("--settings".into());
        args.push(UNSANDBOXED_ALLOW.into());
        for d in &req.extra_writable_dirs {
            args.push("--add-dir".into());
            args.push(d.to_string_lossy().replace('\\', "/"));
        }
        if let Some(m) = &req.model {
            args.push("--model".into());
            args.push(m.clone());
        }
        if let Some(id) = &req.resume_session {
            args.push("--conversation".into());
            args.push(id.clone());
        }
        args.push("-p=".into());
        let line = json!({"event": "user", "message": {"content": req.prompt}});
        let mut env = common_env(req);
        let (k, v) = crate::platform::locate::AGY_NO_UPDATE_ENV;
        env.push((k.to_string(), v.to_string()));
        LaunchSpec {
            program: program.to_path_buf(),
            args,
            cwd: req.workspace.clone(),
            env,
            stdin: format!("{line}\n"),
            last_message_file: None,
        }
    }

    fn parse_line(&self, line: &[u8]) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return vec![];
        };
        match v["event"].as_str().unwrap_or("") {
            "init" => v["conversation_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|id| vec![AgentEvent::Session(id.to_string())])
                .unwrap_or_default(),
            "step_update" => parse_step(&v["step_update"]),
            "result" => parse_result(&v["result"]),
            _ => vec![],
        }
    }

    fn final_from_files(&self, _spec: &LaunchSpec) -> Option<String> {
        None
    }
}

/// 只做进度展示、不算一步的工具（agy 自己的任务清单）。
const SILENT_TOOLS: &[&str] = &["update_steps"];

fn parse_step(s: &Value) -> Vec<AgentEvent> {
    if s["step_type"] == "agent_response" {
        let delta = s["text_delta"].as_str().unwrap_or("");
        if delta.is_empty() {
            return vec![];
        }
        let step = s["step_index"].as_i64().unwrap_or(0);
        return vec![AgentEvent::ResponseDelta {
            step,
            text: delta.to_string(),
        }];
    }
    if s["step_type"] != "tool" {
        return vec![];
    }
    let name = s["tool_name"].as_str().or_else(|| s["tool_info"]["name"].as_str()).unwrap_or("工具");
    if SILENT_TOOLS.contains(&name) {
        return vec![];
    }
    match s["state"].as_str().unwrap_or("") {
        "ACTIVE" => vec![tool_step(name, &s["tool_info"]["parameters"])],
        "ERROR" => {
            let msg = s["tool_info"]["error"]["message"].as_str().unwrap_or("工具执行失败");
            vec![AgentEvent::Step {
                kind: StepKind::Tool,
                title: format!("{name} 失败"),
                detail: truncate_chars(msg, 500),
            }]
        }
        _ => vec![],
    }
}

fn tool_step(name: &str, params: &Value) -> AgentEvent {
    if name == "run_command"
        && let Some(cmd) = params["CommandLine"].as_str()
    {
        let (kind, title) = classify_command(cmd);
        return AgentEvent::Step {
            kind,
            title,
            detail: truncate_chars(cmd, 2000),
        };
    }
    let summary = ["Path", "AbsolutePath", "TargetFile", "Url", "Query", "SearchPath", "toolSummary"]
        .iter()
        .find_map(|k| params[*k].as_str())
        .unwrap_or("");
    let title = if summary.is_empty() {
        name.to_string()
    } else {
        format!("{name} {}", truncate_chars(summary, 120))
    };
    AgentEvent::Step {
        kind: StepKind::Tool,
        title,
        detail: truncate_chars(&params.to_string(), 500),
    }
}

/// `result.usage` 是整次会话的累计值（各步 `step_update.usage` 之和），只取这一处，免得重复计。
/// `input_tokens` 本来就不含缓存命中（`total_tokens` = 输入 + 输出）。
fn result_usage(r: &Value) -> Option<RunUsage> {
    let u = &r["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let usage = RunUsage {
        input_tokens: n("input_tokens"),
        output_tokens: n("output_tokens"),
        cache_read_tokens: n("cache_read_tokens"),
        ..Default::default()
    };
    (usage.total() > 0).then_some(usage)
}

fn parse_result(r: &Value) -> Vec<AgentEvent> {
    // 用量排在结果之前（结果 / 错误总是最后一个事件）
    let mut out: Vec<AgentEvent> = result_usage(r).map(AgentEvent::Usage).into_iter().collect();
    out.extend(parse_result_text(r));
    out
}

fn parse_result_text(r: &Value) -> Vec<AgentEvent> {
    let text = r["response"].as_str().unwrap_or("").trim();
    let status = r["status"].as_str().unwrap_or("");
    if status != "SUCCESS" {
        let err = r["error"].as_str().unwrap_or("").trim();
        let msg = if err.is_empty() {
            format!("agy 运行失败（{}）", if status.is_empty() { "未知" } else { status })
        } else {
            err.to_string()
        };
        return vec![AgentEvent::Error(truncate_chars(&msg, 2000))];
    }
    if text.is_empty() {
        return vec![AgentEvent::Error("agy 没有给出最终结果".into())];
    }
    vec![AgentEvent::Final(text.to_string())]
}

#[cfg(test)]
mod tests {
    use super::super::{fixture, parse_all};
    use super::*;
    use std::path::PathBuf;

    fn req(resume: Option<&str>) -> AgentRequest {
        AgentRequest { model: None,
            workspace: PathBuf::from("C:/ws/bot/g"),
            runtime_json: PathBuf::from("C:/ws/bot/g/beetle.runtime.json"),
            prompt: "查一下\n\"引号\"".into(),
            resume_session: resume.map(String::from),
            proxy: None,
            extra_writable_dirs: vec![],
            extra_env: vec![],
        }
    }

    #[test]
    fn agy_launch_args_exact() {
        let spec = Agy.launch(Path::new("agy"), &req(None));
        assert_eq!(
            spec.args,
            ["--input-format", "stream-json", "--output-format", "stream-json", "--settings", UNSANDBOXED_ALLOW, "-p="]
        );
        let s: Value = serde_json::from_str(UNSANDBOXED_ALLOW).unwrap();
        assert_eq!(s["permissions"]["allow"][0], "command(*)", "允许命令在沙箱外运行（禁止清单由钩子先判）");
        assert_eq!(spec.cwd, PathBuf::from("C:/ws/bot/g"));
        assert_eq!(spec.last_message_file, None);
        assert!(spec.env.contains(&("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into())), "机器人运行时不让 agy 自动更新");
        // stdin 是一行 NDJSON，prompt 原样在 message.content 里
        assert!(spec.stdin.ends_with('\n') && spec.stdin.trim_end().lines().count() == 1);
        let v: Value = serde_json::from_str(spec.stdin.trim_end()).unwrap();
        assert_eq!(v["event"], "user");
        assert_eq!(v["message"]["content"], "查一下\n\"引号\"");

        let with = AgentRequest { model: None, extra_writable_dirs: vec![PathBuf::from(r"C:\cache\code")], ..req(Some("cid-1")) };
        let spec = Agy.launch(Path::new("agy"), &with);
        assert_eq!(
            spec.args,
            [
                "--input-format", "stream-json", "--output-format", "stream-json", "--settings", UNSANDBOXED_ALLOW,
                "--add-dir", "C:/cache/code", "--conversation", "cid-1", "-p="
            ]
        );
        assert_eq!(spec.args.last().unwrap(), "-p=", "-p= 必须在最后，否则会吞掉后面的选项");
    }

    #[test]
    fn agy_result_usage_is_cumulative_and_counted_once() {
        let ev = parse_all(&Agy, &fixture("agy-ok.jsonl"));
        let u: Vec<&RunUsage> = ev.iter().filter_map(|e| if let AgentEvent::Usage(u) = e { Some(u) } else { None }).collect();
        assert_eq!(u.len(), 1, "只取 result 里的累计值");
        assert_eq!((u[0].input_tokens, u[0].output_tokens, u[0].cache_read_tokens), (14414, 1665, 157610));
    }

    #[test]
    fn agy_ok_fixture_yields_session_steps_and_final() {
        let ev = parse_all(&Agy, &fixture("agy-ok.jsonl"));
        assert!(matches!(ev.first(), Some(AgentEvent::Session(s)) if s == "726f2c53-9b74-4663-b8f4-1d9dafdcc5ec"));
        let titles: Vec<&str> = ev
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Step { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert!(titles.iter().any(|t| t.starts_with("write_file ") && t.ends_with("b.txt")), "{titles:?}");
        assert!(titles.iter().any(|t| t.starts_with("edit_file ")), "{titles:?}");
        assert!(!titles.iter().any(|t| t.contains("update_steps")), "任务清单不算步骤：{titles:?}");
        // 每个工具只在 ACTIVE 时登记一次
        assert_eq!(titles.iter().filter(|t| t.starts_with("write_file")).count(), 1);
        assert_eq!(ev.iter().filter(|e| matches!(e, AgentEvent::Final(_))).count(), 1);
        assert!(matches!(ev.last(), Some(AgentEvent::Final(t)) if t.contains("PEAR")));
    }

    #[test]
    fn agy_denied_tool_yields_failure_step() {
        let ev = parse_all(&Agy, &fixture("agy-denied.jsonl"));
        assert!(ev.iter().any(|e| matches!(
            e,
            AgentEvent::Step { title, detail, .. } if title == "run_command 失败" && detail.contains("pre-tool hook")
        )), "{ev:?}");
        assert!(matches!(ev.last(), Some(AgentEvent::Final(_))));
    }

    #[test]
    fn agy_error_result_yields_error_not_final() {
        let ev = parse_all(&Agy, &fixture("agy-error.jsonl"));
        assert!(matches!(ev.last(), Some(AgentEvent::Error(m)) if m.contains("missing the \"event\" field")), "{ev:?}");
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_))));
    }

    #[test]
    fn agy_no_result_yields_no_final() {
        let text = fixture("agy-ok.jsonl");
        let cut: String = text.lines().filter(|l| !l.contains("\"event\": \"result\"") && !l.contains("\"event\":\"result\"")).collect::<Vec<_>>().join("\n");
        let ev = parse_all(&Agy, &cut);
        assert!(!ev.is_empty());
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_) | AgentEvent::Error(_))), "{ev:?}");
    }

    #[test]
    fn agy_run_command_is_classified_and_garbage_ignored() {
        let line = br#"{"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"python C:/x/chat-context/scripts/chat_context.py --limit 20"}}}}"#;
        assert!(matches!(&Agy.parse_line(line)[..], [AgentEvent::Step { kind: StepKind::ReadChat, .. }]));
        assert!(Agy.parse_line(b"not json").is_empty());
        assert!(matches!(
            &Agy.parse_line(br#"{"event":"step_update","step_update":{"step_index":3,"step_type":"agent_response","state":"ACTIVE","text_delta":"OK"}}"#)[..],
            [AgentEvent::ResponseDelta { step: 3, text }] if text == "OK"
        ));
    }

    #[test]
    fn agy_last_response_keeps_only_final_step_and_drops_middle_monologue() {
        use super::super::LastResponse;
        let run = |text: &str| {
            let mut last = LastResponse::default();
            let mut final_text = None;
            for ev in parse_all(&Agy, text) {
                match ev {
                    AgentEvent::ResponseDelta { step, text } => last.push(step, &text),
                    AgentEvent::Final(t) => final_text = Some(last.resolve(t)),
                    _ => {}
                }
            }
            final_text
        };
        // 真实 agy-ok fixture 里 step 1/4/7/10/12 都是中间过程话，step 14 才是最终回复
        let ok = run(&fixture("agy-ok.jsonl")).expect("应有最终回复");
        assert!(ok.starts_with("已完成全部操作"), "应从最后一步开始：{ok}");
        assert!(ok.contains("PEAR"), "应包含最终结论：{ok}");
        assert!(!ok.contains("先新建 `b.txt`"), "不应混入第 1 步过渡话：{ok}");
        assert!(!ok.contains("沙盒内读取"), "不应混入第 10 步过渡话：{ok}");

        // 模拟线上思考泄漏：step 12 吐英文独白，step 90 吐正式报告，result.response 拼了两段
        let leaked = [
            r#"{"event":"step_update","step_update":{"step_index":12,"state":"ACTIVE","step_type":"agent_response","text_delta":"Testing in progress... I shouldn't write anything!"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":12,"state":"DONE","step_type":"agent_response","text_delta":"\n"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":90,"state":"ACTIVE","step_type":"agent_response","text_delta":"【结论】\n表单正常"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":90,"state":"DONE","step_type":"agent_response","text_delta":"\n"}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS","response":"Testing in progress... I shouldn't write anything!\n【结论】\n表单正常\n"}}"#,
        ]
        .join("\n");
        assert_eq!(run(&leaked).as_deref(), Some("【结论】\n表单正常"));

        // 只有 result 没有流式片段时回退 result.response
        let only_result = r#"{"event":"result","result":{"status":"SUCCESS","response":"直接结果"}}"#;
        assert_eq!(run(only_result).as_deref(), Some("直接结果"));
    }

    #[test]
    fn agy_model_goes_before_prompt_flag() {
        let spec = Agy.launch(Path::new("agy"), &AgentRequest { model: Some("gemini-4-carbon-low".into()), ..req(Some("cid-1")) });
        let a = &spec.args;
        let i = a.iter().position(|x| x == "--model").expect("有 --model");
        assert_eq!(a[i + 1], "gemini-4-carbon-low");
        assert_eq!(a.last().unwrap(), "-p=");
        assert!(!Agy.launch(Path::new("agy"), &req(None)).args.contains(&"--model".to_string()));
    }
}
