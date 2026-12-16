//! 分身的能力开关：把「能不能写、能不能提交代码」翻译成 Agent 的禁止规则，
//! 并准备 Git 凭据环境变量和写给 Agent 看的输入 JSON。

use crate::store::avatar_config::{AvatarAbilities, AvatarConfig, CredSource, GitCredential, GitPlatform};
use serde_json::{json, Value};

/// lark-cli 的调用写法：直接调、`.cmd` 壳。经 `node …/run.js` 的写法不在这里列：
/// 规则中间夹通配不可靠（codex / agy 也会跳过），改为分身整体禁 `node`（见 `NODE_DENY`）；
/// skill 脚本由 python 子进程调用，不受影响。
const LARK_PREFIXES: [&str; 2] = ["lark-cli", "lark-cli.cmd"];
/// 规则所属的工具名（Bash 与 PowerShell 各一份，与 `skills::BUILTIN_DENY` 一致）。
const TOOLS: [&str; 2] = ["Bash", "PowerShell"];

/// 分身不需要直接跑 node：禁掉可以堵住 `node run.js <写命令>` 的绕过。
const NODE_DENY: &[&str] = &["node"];

/// 始终禁止：自己发消息 / 回复消息（回复由客户端按结论决定发不发）。
/// 来源：`lark-cli im --help`。`BUILTIN_DENY` 已整域封了 `lark-cli im` 和 `lark-cli api`，这里是明确的双保险。
const LARK_SEND: &[&str] = &["im +messages-send", "im +messages-reply", "im +messages-resend"];

/// 关闭「写」时追加：lark-cli 的写类命令。来源：2026-12 对各域跑 `lark-cli <domain> --help` 列出的 +shortcut，
/// 去掉 get / list / search / fetch / download 这类读命令。typed 命令（`lark-cli mail user_mailbox.messages send` 这种）
/// 列不全，由 skill 脚本里的只读环境变量 `BEETLE_READONLY` 兜底。
const LARK_WRITE: &[&str] = &[
    // mail
    "mail +send", "mail +reply", "mail +reply-all", "mail +forward", "mail +draft-create", "mail +draft-edit",
    "mail +draft-send", "mail +message-modify", "mail +message-trash", "mail +thread-modify", "mail +thread-trash",
    "mail +share-to-chat", "mail +send-receipt", "mail +decline-receipt", "mail +rule-create", "mail +rule-delete",
    "mail +rule-update", "mail +template-create", "mail +template-update",
    // drive
    "drive +add-comment", "drive +add-reply", "drive +copy", "drive +create-folder", "drive +create-shortcut",
    "drive +delete", "drive +delete-reply", "drive +import", "drive +member-add", "drive +member-remove",
    "drive +move", "drive +push", "drive +resolve-comment", "drive +restore-comment", "drive +sync",
    "drive +update-reply", "drive +update-title", "drive +upload", "drive +version-delete", "drive +version-revert",
    "drive +secure-label-update", "drive +apply-permission",
    // sheets
    "sheets +batch-update", "sheets +cells-set", "sheets +cells-clear", "sheets +cells-batch-clear",
    "sheets +cells-merge", "sheets +cells-unmerge", "sheets +cells-replace", "sheets +cells-set-image",
    "sheets +cells-set-style", "sheets +cells-batch-set-style", "sheets +csv-put", "sheets +table-put",
    "sheets +styles-put", "sheets +dim-insert", "sheets +dim-delete", "sheets +dim-move", "sheets +range-copy",
    "sheets +range-fill", "sheets +range-move", "sheets +range-sort", "sheets +sheet-copy", "sheets +sheet-create",
    "sheets +sheet-delete", "sheets +sheet-rename", "sheets +sheet-move", "sheets +workbook-create",
    "sheets +workbook-import", "sheets +history-revert",
    // wiki
    "wiki +delete-space", "wiki +member-add", "wiki +member-remove", "wiki +move", "wiki +move-to-drive",
    "wiki +node-copy", "wiki +node-create", "wiki +node-delete", "wiki +space-create",
    // calendar
    "calendar +create", "calendar +update", "calendar +delete", "calendar +rsvp", "calendar +transfer",
    // docs / markdown / slides / whiteboard
    "docs +create", "docs +update", "docs +media-insert", "docs +media-upload", "docs +resource-delete",
    "docs +resource-update", "docs +history-revert", "docs +whiteboard-update", "markdown +create",
    "markdown +overwrite", "markdown +patch", "slides +create", "slides +add-slide", "slides +delete-slide",
    "slides +replace-pages", "slides +replace-slide", "slides +update-slide", "whiteboard +update",
    // base（多维表格）
    "base +record-upsert", "base +record-batch-create", "base +record-batch-update", "base +record-delete",
    "base +record-upload-attachment", "base +record-remove-attachment", "base +table-create", "base +table-update",
    "base +table-delete", "base +table-copy", "base +field-create", "base +field-update", "base +field-delete",
    "base +view-create", "base +view-delete", "base +view-rename", "base +base-create", "base +base-copy",
    "base +form-submit", "base +workflow-create", "base +workflow-update", "base +workflow-enable",
    "base +workflow-disable", "base +role-create", "base +role-update", "base +role-delete",
    "base +dashboard-create", "base +dashboard-update", "base +dashboard-delete",
    // task
    "task +create", "task +update", "task +assign", "task +comment", "task +complete", "task +reopen",
    "task +followers", "task +reminder", "task +set-ancestor", "task +tasklist-create", "task +tasklist-members",
    "task +tasklist-task-add", "task +upload-attachment",
];

/// 关闭「写」时追加：其它写类命令。
/// - gh：`gh pr/issue` 的写子命令（`gh pr create` 归「提交代码」那组管），以及 `gh api`（可发任意方法，一并禁）。
/// - curl：带 `-X POST/PUT/PATCH/DELETE`（含 `-XPOST` 无空格写法）、`--data` / `-d`。前缀规则只能拦参数紧跟 curl 的写法，
///   `curl URL -X POST` 这类参数后置的拦不住，靠提示词（avatar.md）约束。
/// - meegle：写入经 skill 脚本（`workitem create` / `comment add`），由 `BEETLE_READONLY` 只读环境变量拦截，这里不列。
const OTHER_WRITE: &[&str] = &[
    "gh pr comment", "gh pr review", "gh pr merge", "gh pr close", "gh pr edit",
    "gh issue create", "gh issue comment", "gh issue close", "gh issue reopen", "gh issue edit",
    "gh api",
    "curl -X POST", "curl -X PUT", "curl -X PATCH", "curl -X DELETE", "curl --request POST", "curl --request PUT",
    "curl --request PATCH", "curl --request DELETE", "curl --data", "curl -d", "curl -XPOST", "curl -XPUT",
    "curl -XPATCH", "curl -XDELETE",
];

/// 关闭「提交代码 / 开合并请求」时追加。
const CODE_MR: &[&str] = &["git push", "git commit", "gh pr create"];

/// 开了「提交代码」时从 `skills::BUILTIN_DENY` 里放开的规则（写进 `Bot::allow_override`）：
/// 提交需要 commit / push，以及切分支、拉取最新。
const CODE_MR_ALLOW: &[&str] = &[
    "Bash(git push:*)",
    "Bash(git commit:*)",
    "Bash(git checkout:*)",
    "Bash(git switch:*)",
    "Bash(git fetch:*)",
    "Bash(git pull:*)",
];

/// 只读环境变量名：写操作的 python 入口（skills/_shared/bp_common.py）读到 `1` 就拒绝执行。
/// 注意：这是防误操作，不是防对抗——脚本绕开 bp_common 直接调用的不在拦截范围，deny 规则同理。
pub const READONLY_ENV: &str = "BEETLE_READONLY";

fn rule(tool: &str, cmd: &str) -> String {
    format!("{tool}({cmd}:*)")
}

/// 按能力开关生成禁止规则（Claude Code 权限规则写法），已去重。要和 `skills::BUILTIN_DENY` 一起用。
pub fn deny_rules(a: &AvatarAbilities) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for tool in TOOLS {
        for cmd in NODE_DENY {
            push(rule(tool, cmd));
        }
        for prefix in LARK_PREFIXES {
            for cmd in LARK_SEND {
                push(rule(tool, &format!("{prefix} {cmd}")));
            }
        }
    }
    if !a.write {
        for tool in TOOLS {
            for prefix in LARK_PREFIXES {
                for cmd in LARK_WRITE {
                    push(rule(tool, &format!("{prefix} {cmd}")));
                }
            }
            for cmd in OTHER_WRITE {
                push(rule(tool, cmd));
            }
        }
    }
    if !a.code_mr {
        for tool in TOOLS {
            for cmd in CODE_MR {
                push(rule(tool, cmd));
            }
        }
    }
    out
}

/// 开了「提交代码」时，要从内置禁止清单里放开的规则；否则为空。
pub fn allow_override(a: &AvatarAbilities) -> Vec<String> {
    if a.code_mr {
        CODE_MR_ALLOW.iter().map(|s| s.to_string()).collect()
    } else {
        Vec::new()
    }
}

/// 关闭「写」时注入给 Agent 的环境变量，让 skill 脚本拒绝写操作。
pub fn readonly_env(a: &AvatarAbilities) -> Vec<(String, String)> {
    if a.write {
        Vec::new()
    } else {
        vec![(READONLY_ENV.to_string(), "1".to_string())]
    }
}

fn env_name(p: GitPlatform) -> &'static str {
    match p {
        GitPlatform::Gitee => "GITEE_TOKEN",
        GitPlatform::GitHub => "GITHUB_TOKEN",
        GitPlatform::GitLab => "GITLAB_TOKEN",
    }
}

fn platform_label(p: GitPlatform) -> &'static str {
    match p {
        GitPlatform::Gitee => "Gitee",
        GitPlatform::GitHub => "GitHub",
        GitPlatform::GitLab => "GitLab",
    }
}

fn platform_key(p: GitPlatform) -> &'static str {
    match p {
        GitPlatform::Gitee => "gitee",
        GitPlatform::GitHub => "github",
        GitPlatform::GitLab => "gitlab",
    }
}

/// keyring 里保存分身 Git 凭据的键。
pub fn keyring_key(c: &GitCredential) -> String {
    format!("avatar-git-{}-{}", platform_key(c.platform), c.host)
}

/// 读一条凭据：Ok(值) 或 Err(问题描述)。
fn read_cred(c: &GitCredential, read_keyring: &impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let label = platform_label(c.platform);
    match &c.source {
        CredSource::Env(var) => match std::env::var(var) {
            Ok(v) if !v.is_empty() => Ok(v),
            _ => Err(format!("{label} 凭据：环境变量 {var} 不存在")),
        },
        CredSource::Keyring => read_keyring(&keyring_key(c))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{label} 凭据：系统钥匙串里没有 {}", keyring_key(c))),
    }
}

/// 把 Git 凭据变成注入给 Agent 的环境变量；读不到的写进问题列表。
/// 同一平台配了多条时，取第一条读得到的；有一条读得到，这个平台就不报问题。
pub fn cred_env(
    creds: &[GitCredential],
    read_keyring: impl Fn(&str) -> Option<String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut envs: Vec<(String, String)> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut done: Vec<GitPlatform> = Vec::new();
    for c in creds {
        if done.contains(&c.platform) {
            continue;
        }
        done.push(c.platform);
        let mut errs: Vec<String> = Vec::new();
        let mut found = None;
        for x in creds.iter().filter(|x| x.platform == c.platform) {
            match read_cred(x, &read_keyring) {
                Ok(v) => {
                    found = Some(v);
                    break;
                }
                Err(e) => errs.push(e),
            }
        }
        match found {
            Some(v) => envs.push((env_name(c.platform).to_string(), v)),
            None => problems.extend(errs),
        }
    }
    (envs, problems)
}

/// 能力说明，中文一句话。
fn abilities_text(a: &AvatarAbilities) -> String {
    let write = if a.write {
        "可以写文档、建单等写操作（做过的都要列进 writes）"
    } else {
        "不能做任何写操作（不能写文档、建单、改状态），需要写的事写进结论当建议"
    };
    let code = if a.code_mr {
        "可以提交代码、推送并开合并请求"
    } else {
        "不能提交或推送代码、不能开合并请求"
    };
    format!("{write}；{code}；任何情况下都不能自己发消息。")
}

/// 写给 Agent 的输入：`<workspace>/.beetle/avatar-input.json`。
pub fn avatar_input_json(cfg: &AvatarConfig) -> Value {
    let categories: Vec<Value> = cfg
        .categories
        .iter()
        .map(|c| json!({ "key": c.key, "name": c.name, "desc": c.desc }))
        .collect();
    json!({
        "main_skill": cfg.main_skill,
        "categories": categories,
        "abilities": abilities_text(&cfg.abilities),
        "output_contract": "回复最后输出一个 json 代码块，字段：category（类型 key）、confidence（0 到 1 的置信度）、conclusion（给主人看的结论）、reply（准备回给对方的话，不该回时为空字符串）、writes（做过的每一个写操作，一句话说明，没有就是空数组）、pr_request（对方是不是在请主人审核 / 合并 PR）。",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::Bot;

    fn abilities(write: bool, code_mr: bool) -> AvatarAbilities {
        AvatarAbilities { write, code_mr, git_credentials: Vec::new() }
    }

    fn has(rules: &[String], s: &str) -> bool {
        rules.iter().any(|r| r == s)
    }

    /// 分身实际生效的规则：内置清单 + 能力规则。
    fn merged(a: &AvatarAbilities) -> Vec<String> {
        let mut v: Vec<String> = crate::skills::BUILTIN_DENY.iter().map(|s| s.to_string()).collect();
        v.extend(deny_rules(a));
        v
    }

    #[test]
    fn deny_always_blocks_send_and_node() {
        for (w, c) in [(false, false), (true, true)] {
            let r = merged(&abilities(w, c));
            assert!(has(&r, "Bash(lark-cli im +messages-send:*)"));
            assert!(has(&r, "Bash(lark-cli im +messages-reply:*)"));
            assert!(has(&r, "Bash(lark-cli.cmd im +messages-send:*)"));
            assert!(has(&r, "PowerShell(lark-cli im +messages-reply:*)"));
            // 整域封 im（来自 BUILTIN_DENY）
            assert!(has(&r, "Bash(lark-cli im:*)"));
            assert!(has(&r, "Bash(lark-cli api:*)"));
            // node 整个禁掉，不再写中间带通配的 run.js 规则
            assert!(has(&r, "Bash(node:*)"));
            assert!(has(&r, "PowerShell(node:*)"));
            assert!(!r.iter().any(|x| x.contains("run.js")));
        }
    }

    #[test]
    fn deny_readonly_blocks_writes_and_push() {
        let r = merged(&abilities(false, false));
        assert!(has(&r, "Bash(git push:*)"));
        assert!(has(&r, "Bash(git commit:*)"));
        assert!(has(&r, "Bash(gh pr create:*)"));
        for c in ["docs +update", "docs +create", "mail +send", "drive +upload", "sheets +cells-set", "calendar +create",
                  "wiki +node-create", "base +record-upsert", "task +create"] {
            assert!(has(&r, &format!("Bash(lark-cli {c}:*)")), "{c}");
        }
        for c in ["gh issue create", "gh pr comment", "gh pr merge", "gh api", "curl -X POST", "curl -d"] {
            assert!(has(&r, &format!("Bash({c}:*)")), "{c}");
        }
        let own = deny_rules(&abilities(false, false));
        let mut sorted = own.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), own.len(), "规则不能重复");
    }

    #[test]
    fn deny_write_on_allows_docs() {
        let r = deny_rules(&abilities(true, false));
        assert!(!r.iter().any(|x| x.contains("docs +update") || x.contains("docs +create")));
        assert!(!has(&r, "Bash(gh issue create:*)"));
        assert!(has(&r, "Bash(git push:*)"));
        let r2 = deny_rules(&abilities(false, true));
        assert!(!has(&r2, "Bash(git push:*)"));
        assert!(has(&r2, "Bash(lark-cli docs +update:*)"));
    }

    #[test]
    fn allow_override_and_readonly_env_follow_abilities() {
        assert!(allow_override(&abilities(true, false)).is_empty());
        let o = allow_override(&abilities(false, true));
        assert_eq!(o.len(), 6);
        assert!(o.contains(&"Bash(git push:*)".to_string()));
        // 放开的每一项都必须是内置清单里真实存在的规则
        for r in &o {
            assert!(crate::skills::BUILTIN_DENY.contains(&r.as_str()), "{r}");
        }
        assert_eq!(readonly_env(&abilities(false, false)), vec![("BEETLE_READONLY".to_string(), "1".to_string())]);
        assert!(readonly_env(&abilities(true, false)).is_empty());
    }

    #[test]
    fn cred_env_reads_env_and_reports_missing() {
        let creds = vec![
            GitCredential { platform: GitPlatform::Gitee, host: "gitee.com".into(), source: CredSource::Env("PATH".into()) },
            GitCredential {
                platform: GitPlatform::GitHub,
                host: "github.com".into(),
                source: CredSource::Env("BEETLE_TEST_NO_SUCH_VAR_XYZ".into()),
            },
            GitCredential { platform: GitPlatform::GitLab, host: "gitlab.x.com".into(), source: CredSource::Keyring },
        ];
        let (envs, problems) = cred_env(&creds, |k| {
            assert_eq!(k, "avatar-git-gitlab-gitlab.x.com");
            Some("glpat-1".to_string())
        });
        assert!(envs.iter().any(|(k, v)| k == "GITEE_TOKEN" && !v.is_empty()));
        assert!(envs.contains(&("GITLAB_TOKEN".to_string(), "glpat-1".to_string())));
        assert!(!envs.iter().any(|(k, _)| k == "GITHUB_TOKEN"));
        assert_eq!(problems, vec!["GitHub 凭据：环境变量 BEETLE_TEST_NO_SUCH_VAR_XYZ 不存在".to_string()]);
        // 同平台第一条读不到、后面读得到：不报问题
        let two = vec![
            GitCredential { platform: GitPlatform::GitHub, host: "a".into(), source: CredSource::Env("BEETLE_TEST_NO_SUCH_VAR_XYZ".into()) },
            GitCredential { platform: GitPlatform::GitHub, host: "b".into(), source: CredSource::Keyring },
        ];
        let (e2, p3) = cred_env(&two, |_| Some("ghp".to_string()));
        assert_eq!(e2, vec![("GITHUB_TOKEN".to_string(), "ghp".to_string())]);
        assert!(p3.is_empty(), "{p3:?}");
        // 钥匙串里没有
        let (_, p2) = cred_env(&creds[2..], |_| None);
        assert_eq!(p2.len(), 1);
        assert!(p2[0].starts_with("GitLab 凭据："));
    }

    #[test]
    fn avatar_input_json_shape() {
        let mut cfg = AvatarConfig::new(Bot::new_default("avatar", "分身", "cli_x"), "my-skill".into());
        let v = avatar_input_json(&cfg);
        assert_eq!(v["main_skill"], "my-skill");
        assert_eq!(v["categories"].as_array().unwrap().len(), 6);
        assert_eq!(v["categories"][0]["key"], "prog");
        assert!(v["abilities"].as_str().unwrap().contains("不能做任何写操作"));
        assert!(v["output_contract"].as_str().unwrap().contains("writes"));
        cfg.abilities.write = true;
        assert!(avatar_input_json(&cfg)["abilities"].as_str().unwrap().contains("可以写文档"));
    }

    #[test]
    fn builtin_avatar_template_renders() {
        let t = crate::templates::builtin("avatar").unwrap();
        assert!(!t.contains("{{AVATAR_"));
        let mut m = std::collections::BTreeMap::new();
        for k in crate::templates::VAR_KEYS {
            m.insert(k, "x".to_string());
        }
        let out = crate::templates::render(t, &crate::templates::TemplateVars(m)).unwrap();
        assert!(!out.contains("{{"));
        assert!(out.contains(".beetle/avatar-input.json"));
    }
}
