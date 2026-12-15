//! Claude Code 引擎。
//!
//! 事件流（`claude -p --output-format stream-json --verbose`，Claude Code 2.1.327 实录，见
//! tests/fixtures/agent/claude-*.jsonl）：
//! - `system/init`：带 `session_id`；SessionStart 钩子的 `system/hook_*` 事件很多，全部忽略。
//! - `assistant`：`message.content[]` 里有 `text` / `tool_use`。**文本可能是残缺的**（夹具里第一条就是
//!   一段坏掉的工具调用文本，随后被重试），所以文本只记 Thinking 步骤，绝不当最终答案。
//! - `result`：最终结果。`is_error=false` 且 `result` 非空才是 Final；失败时 `is_error=true`，
//!   文字在 `result`（API 错误）或 `errors[]`（如无效 `--resume` id 的 `error_during_execution`）。
//! - 进程被杀 / 崩溃 = 没有 `result` 行 = 没有 Final（claude-no-result.jsonl）。
//! - 模型取 `system/init` 的 `model`；token 和金额取 `result` 行的 `model_usage_since_last_result`
//!   （旧版叫 `modelUsage`，按模型分开，含子代理用的模型，这里全部加总），都没有时退回 `usage` + `total_cost_usd`。

use super::steps::{classify_command, truncate_chars};
use super::{AgentEngine, AgentEvent, AgentRequest, LaunchSpec, common_env};
use crate::store::config::Engine;
use crate::store::runs::{RunUsage, StepKind};
use serde_json::Value;
use std::path::Path;

pub struct Claude;

/// Claude Code 关闭全部后台任务的环境变量（本机 2.1.x 已确认支持）。
pub const DISABLE_BACKGROUND_ENV: &str = "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS";

impl AgentEngine for Claude {
    fn engine(&self) -> Engine {
        Engine::Claude
    }

    fn launch(&self, program: &Path, req: &AgentRequest) -> LaunchSpec {
        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if let Some(m) = &req.model {
            args.push("--model".into());
            args.push(m.clone());
        }
        if let Some(id) = &req.resume_session {
            args.push("--resume".into());
            args.push(id.clone());
        }
        let mut env = common_env(req);
        // 关掉后台任务（后台子代理、后台命令）：`-p` 模式下主流程不等后台任务就结束，
        // 会把「子任务还在跑」这种中间话当最终回复发进群，后台任务也随进程退出被中止
        env.push((DISABLE_BACKGROUND_ENV.into(), "1".into()));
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
            "system" => {
                if v["subtype"] != "init" {
                    return vec![];
                }
                let mut out = Vec::new();
                if let Some(id) = v["session_id"].as_str() {
                    out.push(AgentEvent::Session(id.to_string()));
                }
                if let Some(m) = v["model"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
                    out.push(AgentEvent::Usage(RunUsage { model: Some(m.to_string()), ..Default::default() }));
                }
                out
            }
            "assistant" => parse_assistant(&v),
            "result" => parse_result(&v),
            _ => vec![],
        }
    }

    fn final_from_files(&self, _spec: &LaunchSpec) -> Option<String> {
        None
    }
}

fn parse_assistant(v: &Value) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    let Some(blocks) = v["message"]["content"].as_array() else {
        return out;
    };
    for b in blocks {
        match b["type"].as_str().unwrap_or("") {
            "text" => {
                let t = b["text"].as_str().unwrap_or("").trim();
                if !t.is_empty() {
                    out.push(AgentEvent::Step {
                        kind: StepKind::Thinking,
                        title: "思考".into(),
                        detail: truncate_chars(t, 200),
                    });
                }
            }
            "tool_use" => out.push(tool_step(
                b["name"].as_str().unwrap_or("工具"),
                &b["input"],
            )),
            _ => {}
        }
    }
    out
}

fn tool_step(name: &str, input: &Value) -> AgentEvent {
    if matches!(name, "Bash" | "PowerShell")
        && let Some(cmd) = input["command"].as_str()
    {
        let (kind, title) = classify_command(cmd);
        return AgentEvent::Step {
            kind,
            title,
            detail: truncate_chars(cmd, 2000),
        };
    }
    let summary = ["file_path", "pattern", "path", "url", "query", "description"]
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

/// `result` 行里的用量；全是 0 时返回 None（失败的 result 常常没有用量）。
fn result_usage(v: &Value) -> Option<RunUsage> {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let mut u = RunUsage::default();
    let per_model = [&v["model_usage_since_last_result"], &v["modelUsage"]].into_iter().find_map(|m| m.as_object().filter(|o| !o.is_empty()));
    if let Some(models) = per_model {
        for m in models.values() {
            u.input_tokens += n(&m["inputTokens"]);
            u.output_tokens += n(&m["outputTokens"]);
            u.cache_read_tokens += n(&m["cacheReadInputTokens"]);
            u.cache_write_tokens += n(&m["cacheCreationInputTokens"]);
            if let Some(c) = m["costUSD"].as_f64() {
                u.cost_usd = Some(u.cost_usd.unwrap_or(0.0) + c);
            }
        }
    } else {
        let x = &v["usage"];
        u.input_tokens = n(&x["input_tokens"]);
        u.output_tokens = n(&x["output_tokens"]);
        u.cache_read_tokens = n(&x["cache_read_input_tokens"]);
        u.cache_write_tokens = n(&x["cache_creation_input_tokens"]);
    }
    if u.cost_usd.is_none() {
        u.cost_usd = v["total_cost_usd"].as_f64().filter(|c| *c > 0.0);
    }
    (u.total() > 0 || u.cost_usd.is_some()).then_some(u)
}

fn parse_result(v: &Value) -> Vec<AgentEvent> {
    // 用量排在结果之前（结果 / 错误总是最后一个事件）
    let mut out: Vec<AgentEvent> = result_usage(v).map(AgentEvent::Usage).into_iter().collect();
    out.extend(parse_result_text(v));
    out
}

fn parse_result_text(v: &Value) -> Vec<AgentEvent> {
    let text = v["result"].as_str().unwrap_or("").trim();
    if v["is_error"].as_bool().unwrap_or(false) {
        let errors = v["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str())
                    .collect::<Vec<_>>()
                    .join("；")
            })
            .unwrap_or_default();
        let msg = if !text.is_empty() {
            text.to_string()
        } else if !errors.is_empty() {
            errors
        } else {
            format!("Claude 运行失败（{}）", v["subtype"].as_str().unwrap_or("未知"))
        };
        return vec![AgentEvent::Error(truncate_chars(&msg, 2000))];
    }
    if text.is_empty() {
        return vec![AgentEvent::Error("Claude 没有给出最终结果".into())];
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
            prompt: "查一下".into(),
            resume_session: resume.map(String::from),
            proxy: None,
            extra_writable_dirs: vec![],
            extra_env: vec![],
        }
    }

    #[test]
    fn claude_ok_fixture_yields_session_steps_and_final() {
        let ev = parse_all(&Claude, &fixture("claude-ok.jsonl"));
        assert!(matches!(ev.first(), Some(AgentEvent::Session(s)) if s == "5acf6c3a-0918-4494-aa50-2422a8eefbdd"));
        assert!(ev.iter().any(|e| matches!(
            e,
            AgentEvent::Step { kind: StepKind::Tool | StepKind::ReadChat, title, .. } if title == "ls"
        )));
        assert!(matches!(ev.last(), Some(AgentEvent::Final(t)) if t.contains("OK")));
        // 只有一个 Final，且助手文本（含坏掉的那段）没有变成 Final
        assert_eq!(ev.iter().filter(|e| matches!(e, AgentEvent::Final(_))).count(), 1);
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Step { kind: StepKind::Thinking, .. })));
    }

    #[test]
    fn claude_ok_fixture_reports_model_and_usage() {
        let mut u = RunUsage::default();
        for e in parse_all(&Claude, &fixture("claude-ok.jsonl")) {
            if let AgentEvent::Usage(x) = e {
                u.add(&x);
            }
        }
        assert_eq!(u.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens), (6, 159, 85179, 66708));
        assert!((u.cost_usd.unwrap() - 0.5539038).abs() < 1e-9);
    }

    #[test]
    fn result_without_per_model_usage_falls_back_to_usage_field() {
        let line = br#"{"type":"result","is_error":false,"result":"OK","total_cost_usd":0.12,"usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":5,"cache_creation_input_tokens":6}}"#;
        let ev = Claude.parse_line(line);
        assert!(matches!(&ev[..], [AgentEvent::Usage(u), AgentEvent::Final(_)] if u.total() == 18 && u.cost_usd == Some(0.12)), "{ev:?}");
    }

    #[test]
    fn claude_error_result_yields_error_not_final() {
        let ev = parse_all(&Claude, &fixture("claude-error.jsonl"));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Error(m) if m.contains("bogus-model-x"))));
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_))), "{ev:?}");
    }

    #[test]
    fn claude_resume_error_reads_errors_array() {
        let ev = parse_all(&Claude, &fixture("claude-error-resume.jsonl"));
        assert!(matches!(&ev[..], [AgentEvent::Error(m)] if m.contains("No conversation found")), "{ev:?}");
    }

    #[test]
    fn claude_no_result_yields_no_final() {
        let ev = parse_all(&Claude, &fixture("claude-no-result.jsonl"));
        assert!(!ev.is_empty());
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Final(_) | AgentEvent::Error(_))), "{ev:?}");
    }

    #[test]
    fn claude_bash_tool_use_is_classified() {
        let line = br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"python C:/x/chat-context/scripts/chat_context.py --limit 20"}},{"type":"tool_use","name":"Read","input":{"file_path":"C:/ws/a.txt"}}]}}"#;
        let ev = Claude.parse_line(line);
        assert!(matches!(&ev[0], AgentEvent::Step { kind: StepKind::ReadChat, .. }));
        assert!(matches!(&ev[1], AgentEvent::Step { kind: StepKind::Tool, title, .. } if title == "Read C:/ws/a.txt"));
    }

    #[test]
    fn claude_garbage_line_is_ignored() {
        assert!(Claude.parse_line(b"not json").is_empty());
        assert!(Claude.parse_line(b"").is_empty());
    }

    #[test]
    fn claude_launch_args_exact() {
        let spec = Claude.launch(Path::new("claude"), &req(None));
        assert_eq!(
            spec.args,
            ["-p", "--output-format", "stream-json", "--verbose", "--permission-mode", "bypassPermissions"]
        );
        assert_eq!(spec.cwd, PathBuf::from("C:/ws/bot/g"));
        assert_eq!(spec.stdin, "查一下");
        assert_eq!(spec.last_message_file, None);
        assert!(spec.env.contains(&(DISABLE_BACKGROUND_ENV.to_string(), "1".to_string())), "不许后台任务");
        assert_eq!(spec.program, PathBuf::from("claude"));

        let with_dirs = AgentRequest { model: None, extra_writable_dirs: vec![PathBuf::from("C:/x")], ..req(None) };
        assert_eq!(Claude.launch(Path::new("claude"), &with_dirs).args, spec.args, "Claude 忽略 extra_writable_dirs");

        let spec = Claude.launch(Path::new("claude"), &req(Some("sid-1")));
        assert_eq!(&spec.args[spec.args.len() - 2..], ["--resume", "sid-1"]);
        assert_eq!(spec.args.len(), 8);
    }

    #[test]
    fn claude_model_flag() {
        let spec = Claude.launch(Path::new("claude"), &AgentRequest { model: Some("opus".into()), ..req(Some("sid-1")) });
        let i = spec.args.iter().position(|x| x == "--model").expect("有 --model");
        assert_eq!(spec.args[i + 1], "opus");
        assert_eq!(&spec.args[spec.args.len() - 2..], ["--resume", "sid-1"]);
    }

    #[test]
    fn extra_env_reaches_launch_spec() {
        let spec = Claude.launch(
            Path::new("claude"),
            &AgentRequest { extra_env: vec![("GITEE_TOKEN".into(), "x".into())], ..req(None) },
        );
        assert!(spec.env.contains(&("GITEE_TOKEN".to_string(), "x".to_string())));
    }
}
