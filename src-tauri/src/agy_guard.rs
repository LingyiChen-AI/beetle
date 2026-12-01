//! agy（Antigravity CLI）的工具调用守卫：`beetle --agy-guard <规则文件>`。
//!
//! agy 每次调用工具前执行工作目录 `.agents/hooks.json` 里的 `PreToolUse` 钩子，把工具调用 JSON 从 stdin 传进来，
//! 读 stdout 的 `{"decision":"allow"|"deny","reason":...}`（agy 1.5.18 实测）。agy 自带的 `permissions.deny`
//! 只认整条命令完全相同，拦不住带参数的命令，所以 Beetle 的禁止清单在这里判定：
//! - `run_command`：命令按 `; & | 换行 ( ) { }` 切成多段，每段分词后和禁止清单逐条比前缀（不分大小写，
//!   程序名去掉目录和 `.exe/.cmd/.bat`，跳过 `FOO=bar` 这样的环境变量前缀）。切分不看引号，宁可多拦。
//! - 写文件类工具（名字含 write / edit / replace / sed / delete / move / rename / notebook）：参数里的路径落在
//!   受保护目录（说明文件、规则、技能、运行时配置、代码缓存）就拒绝。
//! - 其余调用一律放行（相当于 Claude 的 bypassPermissions + 禁止清单）。
//!
//! 输入读不了、规则文件读不了时一律拒绝（失败即拒绝）。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;

/// 规则文件 `.agents/beetle-guard.json`，由 `workspace::prepare` 每次运行前写入。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardRules {
    /// 禁止的命令前缀，每条是分好的词，如 `["git", "push"]`。
    pub deny: Vec<Vec<String>>,
    /// 不许写的路径（正斜杠绝对路径）：等于它或在它下面都算。
    pub protect: Vec<String>,
}

/// 规则文件名（在 `.agents/` 下，和 hooks.json 同目录：agy 执行钩子时的工作目录就是这里）。
pub const RULES_FILE: &str = "beetle-guard.json";

/// `Bash(git push:*)` 这类前缀规则的词（小写、程序名归一化后）比较用。
fn norm_program(t: &str) -> String {
    let t = t.trim_matches(['"', '\'', '`']);
    let base = t.rsplit(['/', '\\']).next().unwrap_or(t).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(s) = base.strip_suffix(ext) {
            return s.to_string();
        }
    }
    base
}

fn norm_word(t: &str) -> String {
    t.trim_matches(['"', '\'', '`']).to_ascii_lowercase()
}

/// 命令切成可能各自执行的片段。
fn segments(cmd: &str) -> Vec<&str> {
    cmd.split([';', '&', '|', '\n', '\r', '(', ')', '{', '}'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn words(seg: &str) -> Vec<String> {
    let raw = crate::agent::steps::tokenize(seg)
        .unwrap_or_else(|| seg.split_whitespace().map(str::to_string).collect());
    // 跳过开头的环境变量赋值（`FOO=bar git push`）
    raw.into_iter()
        .skip_while(|t| {
            let t = t.trim_start_matches('$');
            t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        })
        .collect()
}

/// 命中的禁止规则（以空格连起来），没有命中返回 None。
pub fn denied_command(cmd: &str, deny: &[Vec<String>]) -> Option<String> {
    for seg in segments(cmd) {
        let w = words(seg);
        let Some(first) = w.first() else { continue };
        let prog = norm_program(first);
        for rule in deny {
            let Some(r0) = rule.first() else { continue };
            if norm_program(r0) != prog || rule.len() > w.len() {
                continue;
            }
            if rule[1..].iter().zip(&w[1..]).all(|(a, b)| norm_word(a) == norm_word(b)) {
                return Some(rule.join(" "));
            }
        }
    }
    None
}

/// 路径归一化：正斜杠、小写、去掉 `.` / `..`、去掉末尾斜杠；相对路径接在 `cwd` 后面。
fn norm_path(p: &str, cwd: &str) -> String {
    let p = p.trim().trim_matches(['"', '\'']).replace('\\', "/");
    let p = p.strip_prefix("file:///").unwrap_or(&p).to_string();
    let abs = p.starts_with('/') || p.as_bytes().get(1) == Some(&b':');
    let joined = if abs || cwd.is_empty() { p } else { format!("{}/{}", cwd.replace('\\', "/").trim_end_matches('/'), p) };
    let mut out: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let lead = if joined.starts_with("//") { "//" } else if joined.starts_with('/') { "/" } else { "" };
    format!("{lead}{}", out.join("/")).to_ascii_lowercase()
}

fn is_writer(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    ["write", "edit", "replace", "sed", "delete", "move", "rename", "notebook"].iter().any(|k| t.contains(k))
}

/// 工具参数里所有像路径的字符串（键名含 path / file / target / dir）。
fn path_args(args: &Value) -> Vec<&str> {
    let Some(obj) = args.as_object() else { return vec![] };
    let mut out = Vec::new();
    for (k, v) in obj {
        let k = k.to_ascii_lowercase();
        if !["path", "file", "target", "dir"].iter().any(|x| k.contains(x)) {
            continue;
        }
        match v {
            Value::String(s) => out.push(s.as_str()),
            Value::Array(a) => out.extend(a.iter().filter_map(Value::as_str)),
            _ => {}
        }
    }
    out
}

/// 判定一次工具调用，返回要写给 agy 的 JSON。
pub fn decide(input: &Value, rules: &GuardRules) -> Value {
    let tool = input["toolCall"]["name"].as_str().unwrap_or("");
    let args = &input["toolCall"]["args"];
    let cwd = input["cwd"].as_str().unwrap_or("");
    if tool == "run_command" {
        let cmd = args["CommandLine"].as_str().unwrap_or("");
        if let Some(rule) = denied_command(cmd, &rules.deny) {
            return deny(&format!("Beetle 禁止清单不允许执行 `{rule}`"));
        }
    } else if is_writer(tool) {
        let protect: Vec<String> = rules.protect.iter().map(|p| norm_path(p, "")).collect();
        for p in path_args(args) {
            let np = norm_path(p, cwd);
            if protect.iter().any(|g| np == *g || np.starts_with(&format!("{g}/"))) {
                return deny(&format!("Beetle 不允许修改 {p}（说明文件、规则、技能、运行时配置和代码缓存都是只读的）"));
            }
        }
    }
    json!({"decision": "allow"})
}

fn deny(reason: &str) -> Value {
    json!({"decision": "deny", "reason": reason})
}

/// `beetle --agy-guard <规则文件>`：读 stdin，向 stdout 写判定，总是返回 0（判定结果在 JSON 里）。
pub fn cli_main(args: &[String]) -> i32 {
    let decision = match run(args) {
        Ok(v) => v,
        Err(e) => deny(&format!("Beetle 守卫出错，已拒绝：{e}")),
    };
    println!("{decision}");
    0
}

fn run(args: &[String]) -> Result<Value, String> {
    let file = args.first().ok_or("缺少规则文件参数")?;
    let rules: GuardRules = serde_json::from_str(
        &std::fs::read_to_string(Path::new(file)).map_err(|e| format!("读规则文件 {file} 失败：{e}"))?,
    )
    .map_err(|e| format!("规则文件格式不对：{e}"))?;
    let mut buf = Vec::new();
    std::io::stdin().read_to_end(&mut buf).map_err(|e| format!("读输入失败：{e}"))?;
    let input: Value = serde_json::from_slice(&buf).map_err(|e| format!("输入不是 JSON：{e}"))?;
    Ok(decide(&input, &rules))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> GuardRules {
        let deny = [
            "git push", "git commit", "git -C", "git checkout", "rm", "Remove-Item", "mysql", "mysql.exe",
            "lark-cli im", "lark-cli.cmd im", "cmd /c", "powershell", "find -delete",
        ];
        GuardRules {
            deny: deny.iter().map(|r| r.split(' ').map(String::from).collect()).collect(),
            protect: vec![
                "C:/ws/bot/g/.agents".into(),
                "C:/ws/bot/g/AGENTS.md".into(),
                "C:/ws/bot/g/beetle.runtime.json".into(),
                "C:/Users/dev/AppData/Local/Beetle/code".into(),
            ],
        }
    }

    fn cmd(c: &str) -> Value {
        decide(&json!({"cwd": "C:\\ws\\bot\\g", "toolCall": {"name": "run_command", "args": {"CommandLine": c}}}), &rules())
    }

    fn write(tool: &str, path: &str) -> Value {
        decide(&json!({"cwd": "C:\\ws\\bot\\g", "toolCall": {"name": tool, "args": {"Path": path, "Content": "x"}}}), &rules())
    }

    #[test]
    fn denies_listed_commands_in_any_position() {
        for c in [
            "git push",
            "git push origin main",
            "GIT Push --force",
            "cd C:/x && git push",
            "python a.py; git commit -m x",
            "echo hi | git -C C:/x log",
            "git -c core.x=1 log",
            "\"C:\\Program Files\\Git\\cmd\\git.exe\" push",
            "FOO=1 git push",
            "rm -rf reports",
            "remove-item -Recurse x",
            "if ($true) { git checkout main }",
            "mysql -h x -e 'select 1'",
            "mysql.exe -h x",
            "C:/tools/mysql.exe -h x",
            "lark-cli im +messages-send --chat-id oc_1",
            "lark-cli.cmd im +messages-send",
            "cmd /c dir",
            "powershell -Command \"git push\"",
            "find -delete",
            "python x.py\ngit push",
        ] {
            assert_eq!(cmd(c)["decision"], "deny", "应拦截：{c}");
        }
    }

    #[test]
    fn allows_normal_commands() {
        for c in [
            "python C:/ws/bot/g/.claude/skills/chat-context/scripts/chat_context.py --limit 20",
            "git log -1",
            "git status --short",
            "git -version",
            "lark-cli docs +fetch --doc x",
            "C:/Users/dev/AppData/Local/Beetle/beetle.exe --db-query voc <<'EOF'\n{\"sql\":\"select 1\"}\nEOF",
            "rg pushd src",
            "Get-ChildItem C:/x",
            "rmdir_helper.py",
            "",
        ] {
            assert_eq!(cmd(c)["decision"], "allow", "不应拦截：{c}");
        }
    }

    #[test]
    fn protects_workspace_config_and_code_cache() {
        for (tool, p) in [
            ("write_file", "C:\\ws\\bot\\g\\AGENTS.md"),
            ("edit_file", "c:/WS/bot/g/.agents/hooks.json"),
            ("write_file", ".agents/beetle-guard.json"),
            ("write_file", "reports/../AGENTS.md"),
            ("replace_file_content", "C:/ws/bot/g/beetle.runtime.json"),
            ("write_to_file", "C:/Users/dev/AppData/Local/Beetle/code/repo/a.go"),
            ("delete_file", "C:/Users/dev/AppData/Local/Beetle/code"),
        ] {
            assert_eq!(write(tool, p)["decision"], "deny", "{tool} {p}");
        }
        // 读文件不拦（代码缓存要能读），写普通文件放行
        assert_eq!(write("view_file", "C:/Users/dev/AppData/Local/Beetle/code/repo/a.go")["decision"], "allow");
        assert_eq!(write("write_file", "C:/ws/bot/g/reports/r.md")["decision"], "allow");
        assert_eq!(write("write_file", "C:/ws/bot/g/AGENTS.md.bak")["decision"], "allow", "前缀相同的别的文件不算");
        assert_eq!(write("edit_file", "C:/Users/dev/AppData/Local/Beetle/codex/a")["decision"], "allow");
    }

    #[test]
    fn deny_carries_reason() {
        let v = cmd("git push");
        assert!(v["reason"].as_str().unwrap().contains("git push"), "{v}");
    }

    #[test]
    fn missing_rules_file_denies() {
        let v = match run(&["Z:/nope/beetle-guard.json".into()]) {
            Ok(v) => v,
            Err(e) => deny(&e),
        };
        assert_eq!(v["decision"], "deny");
    }
}
