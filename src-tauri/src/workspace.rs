//! 群工作目录准备：每次运行前把模板、技能、禁止规则和运行时配置写进
//! `workspaces_dir()/<bot.id>/<group.slug>/`。
//!
//! 同一个群可以同时有多次运行（并发只受机器人「同时运行数」限制），所以：
//! - 准备过程整体加进程内锁，文件只在内容变化时才写、多余的才删，不会把别的运行正在用的技能目录整个删掉重建；
//! - 运行时配置（带本次触发消息）每次运行单独一份：`.beetle/runtime/<run_id>.json`，运行结束由 runner 删除。
//!
//! Step 0 核实结论（codex-cli 0.167.0，2026-11-19，本机）：
//! - AGENTS.md：Codex 的标准项目说明文件，工作目录下的 `AGENTS.md` 会被读入（官方约定；本机未跑模型实测）。
//! - 项目级 skill 目录：`<项目>/.agents/skills/<name>/SKILL.md`（`~/.agents/skills` 是 Codex / Copilot / Gemini 共用的
//!   跨运行时别名，本机技能文档多处记载）。**未实测 0.167 是否扫描工作目录下的该路径**，所以同时也写 `.claude/skills/`；
//!   Codex 读 AGENTS.md 里的绝对脚本路径同样能跑，技能目录没被扫描也不影响功能。【项目级 skills 目录：未核实】
//! - 禁止规则：`codex execpolicy check --rules <文件> <命令...>` 实测可用，规则语法为
//!   `prefix_rule(pattern=["git","push"], decision="forbidden", justification="...")`，匹配即 `forbidden`。
//!   本模块把 `BUILTIN_DENY` 里的 Bash 规则同源转成 `.codex/rules/beetle.rules`。
//!   【工作目录下的 `.codex/rules` 是否被自动加载：未核实】——Task 9 拉起 Codex 时应显式保证（例如 `-c` 或
//!   用户级 `~/.codex/rules`），并保留 AGENTS.md 里的文字禁令作兜底。
//! - Claude Code：`.claude/settings.json` 的 `permissions.deny` + `additionalDirectories`，规则写法见 `skills::BUILTIN_DENY`。
//! - agy（Antigravity CLI）：读 `AGENTS.md`；禁止清单由 `.agents/hooks.json` 的 `PreToolUse` 钩子调
//!   `beetle --agy-guard .agents/beetle-guard.json` 判定（见 `agy_guard`、`agent::agy`）。
//! - dsh（DeepSeek Harness）：同样读 `AGENTS.md` 和 `.agents/skills`；禁止清单由 `.agents/beetle-dsh-guard.mjs`
//!   插件调同一个 `beetle --agy-guard` 判定，经 `.agents/beetle-dsh.yml` 挂进 dsh（见 `agent::dsh`）。

use crate::platform::paths;
use crate::skills;
use crate::store::config::{AppConfig, Bot, Group};
use crate::templates::{self, TemplateVars};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Interpreters {
    pub python: PathBuf,
    pub node: PathBuf,
}

/// 本次触发的消息信息，写进运行时配置给 p2p_context 等脚本校验用。
#[derive(Debug, Clone)]
pub struct TriggerInfo {
    /// 运行记录 id：运行时配置按它分文件，同群并发的运行互不覆盖。
    pub run_id: String,
    pub message_id: String,
    /// 机器人应用命名空间的 open_id，和 owner_open_id（lark-cli 命名空间）不可比，只作记录。
    pub sender_open_id: String,
    /// 客户端按 union_id 判定的「触发人是机器人主人」。
    pub is_owner: bool,
    /// 触发消息是其他机器人发的（命中群的触发关键词）。
    pub from_bot: bool,
}

#[derive(Debug, Clone)]
pub struct PreparedWorkspace {
    pub dir: PathBuf,
    pub runtime_json: PathBuf,
}

/// 写进文件的路径一律用正斜杠（Python / Node / Agent 都认，避免转义问题）。
fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// 技能文档里的 `{{BEETLE_EXE}}`：客户端自己的可执行文件路径（正斜杠），Agent 用 `<它> --db-query <别名>` 直连查库。
/// 取不到时退回 `beetle`（指望在 PATH 里）。
pub(crate) fn beetle_exe() -> String {
    std::env::current_exe().map(|p| fwd(&p)).unwrap_or_else(|_| "beetle".to_string())
}

/// 运行时配置里的 `dbs`：按别名展开成数组（`DataSource::runtime_value`，不含密码、主机、账号），别名去重、保持首次出现的顺序。
pub(crate) fn runtime_dbs<'a>(cfg: &AppConfig, aliases: impl IntoIterator<Item = &'a String>) -> Vec<Value> {
    let mut seen: Vec<&String> = Vec::new();
    let mut out = Vec::new();
    for alias in aliases {
        if seen.contains(&alias) {
            continue;
        }
        seen.push(alias);
        if let Some(ds) = cfg.dbs.get(alias) {
            out.push(ds.runtime_value(alias));
        }
    }
    out
}

fn check_segment(what: &str, v: &str) -> Result<(), String> {
    if v.is_empty() || v == "." || v == ".." || v.contains(['/', '\\', ':']) {
        return Err(format!("{what}不合法：{v:?}"));
    }
    Ok(())
}

fn io<T>(what: &str, r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{what}失败：{e}"))
}

/// 写文件；内容没变就不动（同群并发时别的运行可能正在读它）。
fn write_file(path: &Path, text: &str) -> Result<(), String> {
    write_bytes(path, text.as_bytes())
}

fn write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
    if std::fs::read(path).is_ok_and(|old| old == data) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        io(&format!("创建目录 {}", dir.display()), std::fs::create_dir_all(dir))?;
    }
    io(&format!("写入 {}", path.display()), std::fs::write(path, data))
}

/// 把 `src` 同步成 `dst`：内容变了的才写，`dst` 里多出来的文件 / 目录删掉（`__pycache__` 留着，Python 自己管）。
fn mirror_dir(src: &Path, dst: &Path) -> Result<(), String> {
    io(&format!("创建目录 {}", dst.display()), std::fs::create_dir_all(dst))?;
    let mut keep = std::collections::HashSet::new();
    for entry in io(&format!("读取目录 {}", src.display()), std::fs::read_dir(src))? {
        let entry = io("读取目录项", entry)?;
        let name = entry.file_name();
        let (from, to) = (entry.path(), dst.join(&name));
        if from.is_dir() {
            if to.is_file() {
                io(&format!("删除 {}", to.display()), std::fs::remove_file(&to))?;
            }
            mirror_dir(&from, &to)?;
        } else {
            if to.is_dir() {
                io(&format!("删除 {}", to.display()), std::fs::remove_dir_all(&to))?;
            }
            write_bytes(&to, &io(&format!("读取 {}", from.display()), std::fs::read(&from))?)?;
        }
        keep.insert(name);
    }
    for entry in io(&format!("读取目录 {}", dst.display()), std::fs::read_dir(dst))? {
        let entry = io("读取目录项", entry)?;
        let name = entry.file_name();
        if keep.contains(&name) || name == "__pycache__" {
            continue;
        }
        let path = entry.path();
        let r = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        io(&format!("删除 {}", path.display()), r)?;
    }
    Ok(())
}

/// 同一进程内同时只准备一个工作目录（同群并发的两次运行不会交错写同一批文件）。
static PREPARE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 每次运行的运行时配置目录。
const RUNTIME_DIR: &str = ".beetle/runtime";
/// 运行时配置超过这么久还在（运行异常中断没删掉）就清理。
const RUNTIME_STALE: std::time::Duration = std::time::Duration::from_secs(2 * 24 * 3600);

/// 运行结束后删掉本次运行的运行时配置（runner 调用；删不掉也不影响结果，下次准备时按时间清理）。
pub fn remove_runtime(runtime_json: &Path) {
    let _ = std::fs::remove_file(runtime_json);
}

fn prune_runtime(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > RUNTIME_STALE);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub(crate) fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    io(&format!("创建目录 {}", dst.display()), std::fs::create_dir_all(dst))?;
    for entry in io(&format!("读取目录 {}", src.display()), std::fs::read_dir(src))? {
        let entry = io("读取目录项", entry)?;
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(&name));
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            io(&format!("复制 {}", from.display()), std::fs::copy(&from, &to))?;
        }
    }
    Ok(())
}

/// 内置禁止清单（去掉 `allow_override` 放开的项）并上机器人追加项，保持顺序、去重。
fn deny_rules(bot: &Bot) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let builtin = skills::BUILTIN_DENY.iter().copied().filter(|r| !bot.allow_override.iter().any(|a| a == r));
    for r in builtin.chain(bot.extra_deny.iter().map(String::as_str)) {
        if !out.iter().any(|x| x == r) {
            out.push(r.to_string());
        }
    }
    out
}

/// 转成 Claude Code 权限规则里的绝对路径写法（2026-11-19 本机实测，claude 2.1.327）：
/// `C:/x/y` → `//c/x/y`（盘符小写、去冒号）有效；`//C:/x/y` 无效（实测未拦截）；POSIX `/a/b` → `//a/b`。
fn claude_abs_path(p: &str) -> String {
    let b = p.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        format!("//{}{}", (b[0] as char).to_ascii_lowercase(), &p[2..])
    } else {
        format!("/{p}")
    }
}

/// 路径限定的写保护：agent 不能改自己的规则 / 说明 / 运行时配置，也不能改代码缓存。
/// 语法（实测）：`/xxx` 相对项目根（工作目录），`//c/...` 为绝对路径。只有 `Edit(...)` 规则有效，
/// Claude Code 会提示 `Write(path)` 规则不被文件权限检查匹配，Edit 规则已覆盖所有文件编辑工具。
fn path_rules(code_cache: &Path) -> Vec<String> {
    let cache = format!("{}/**", claude_abs_path(&fwd(code_cache)));
    [
        "/.claude/**",
        "/.codex/**",
        "/.agents/**",
        "/CLAUDE.md",
        "/AGENTS.md",
        "/beetle.runtime.json",
        "/.beetle/**",
    ]
    .iter()
    .map(|t| format!("Edit({t})"))
    .chain(std::iter::once(format!("Edit({cache})")))
    .collect()
}

/// `Bash(git push:*)` →`["git", "push"]`。只转换 Bash 的前缀规则；带通配符或引号的跳过。
fn bash_prefix(rule: &str) -> Option<Vec<&str>> {
    let inner = rule.strip_prefix("Bash(")?.strip_suffix(":*)")?;
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    if tokens.is_empty() || tokens.iter().any(|t| t.contains(['*', '"', '\\'])) {
        return None;
    }
    Some(tokens)
}

/// Codex execpolicy 规则文件内容（语法已用 `codex execpolicy check` 核对）。
fn codex_rules(deny: &[String]) -> String {
    let mut out = String::from("# Beetle 自动生成，每次运行前覆盖，请勿手改。\n");
    for rule in deny {
        if let Some(tokens) = bash_prefix(rule) {
            let pattern = tokens.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
            out.push_str(&format!(
                "prefix_rule(pattern=[{pattern}], decision=\"forbidden\", justification=\"Beetle 禁止清单\")\n"
            ));
        }
    }
    out
}

/// agy 守卫规则（`.agents/beetle-guard.json`）：禁止清单里的前缀规则 + 不许写的路径。
fn agy_guard_rules(dir: &Path, deny: &[String], code_cache: &Path) -> crate::agy_guard::GuardRules {
    let ws = fwd(dir);
    let ws = ws.trim_end_matches('/');
    let mut protect: Vec<String> = [".claude", ".codex", ".agents", "CLAUDE.md", "AGENTS.md", "beetle.runtime.json", ".beetle"]
        .iter()
        .map(|t| format!("{ws}/{t}"))
        .collect();
    protect.push(fwd(code_cache));
    crate::agy_guard::GuardRules {
        deny: deny.iter().filter_map(|r| bash_prefix(r)).map(|t| t.into_iter().map(String::from).collect()).collect(),
        protect,
    }
}

/// agy 的 `.agents/hooks.json`：所有工具调用前先过 `beetle --agy-guard`。钩子在 `.agents/` 目录下执行，
/// 规则文件用相对路径；钩子命令原样交给 `cmd /c`（Windows）/ `sh -c`，程序路径加引号。
fn agy_hooks(exe: &str) -> Value {
    json!({
        "beetle-guard": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": format!("\"{exe}\" --agy-guard {}", crate::agy_guard::RULES_FILE),
                    "timeout": 15
                }]
            }]
        }
    })
}

/// 本机原生写法的客户端路径（`cmd /c` 里用反斜杠最稳）。
fn beetle_exe_native() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "beetle".to_string())
}

/// 追加到 CLAUDE.md / AGENTS.md 末尾的文字禁令（Codex 规则文件未必被加载时的兜底）。
fn deny_section(deny: &[String]) -> String {
    let cmds: Vec<String> = deny
        .iter()
        .filter_map(|r| bash_prefix(r))
        .map(|t| format!("`{}`", t.join(" ")))
        .collect();
    format!(
        "\n\n## 客户端禁止清单\n\n以下命令被客户端禁止，不要执行（会被拦截或视为违规）：{}。\n删除文件（rm、Remove-Item、del 等）也被禁止。群里发消息、回复只由客户端做；代码目录只读。\n",
        cmds.join("、")
    )
}

/// 运行时配置：技能脚本通过环境变量 `BEETLE_RUNTIME`（兼容旧名 `BUG_PATROL_RUNTIME`）读取。字段见 `_shared/bp_common.py`。
/// `projects` / `dbs` 按本次可查的项目（`Group::scope`）生成：本群常用项目在前，开了「全部项目」时含全部项目；
/// `dbs` 是这些项目关联的数据源（数组，见 `runtime_dbs`），每个项目的 `dbs` 也展开成同样的对象数组。
/// `preferred_projects` 是本群常用项目，`all_projects` 表示由 AI 按问题自行定位项目。
/// `bot_id` / `bot_groups` 给 `beetle --bot-send` 用：只能发到本机器人登记的群（`notify_only` 的群就是专门用来发消息的）。
/// `skill_state_dir` 是本机技能跨运行保存自己状态的地方（每个技能用自己名字的子目录），agy / Codex 已放行。
fn runtime_value(cfg: &AppConfig, bot: &Bot, group: &Group, trigger: &TriggerInfo, reply_files_dir: &Path) -> Value {
    let mut projects = serde_json::Map::new();
    let mut aliases: Vec<&String> = Vec::new();
    let mut preferred: Vec<&String> = Vec::new();
    for (name, p, is_preferred) in group.scope(&cfg.projects) {
        projects.insert(name.clone(), p.runtime_value(&cfg.dbs));
        aliases.extend(p.dbs.iter());
        if is_preferred {
            preferred.push(name);
        }
    }
    let dbs = runtime_dbs(cfg, aliases);
    json!({
        "chat_id": group.chat_id,
        "group_name": group.name,
        "doc_url": group.doc_url,
        "owner_open_id": cfg.owner_open_id,
        "code_root": fwd(&cfg.code_cache_dir()),
        "review_state_dir": fwd(&crate::review_card::state_root()),
        "meegle_index_dir": fwd(&meegle_index_dir()),
        "bitable_index_dir": fwd(&crate::bitable::index_dir()),
        "reply_files_dir": fwd(reply_files_dir),
        "projects": projects,
        "preferred_projects": preferred,
        "all_projects": group.all_projects,
        "dbs": dbs,
        "trigger_message_id": trigger.message_id,
        "trigger_sender_open_id": trigger.sender_open_id,
        "trigger_is_owner": trigger.is_owner,
        "trigger_from_bot": trigger.from_bot,
        "bot_id": bot.id,
        "bot_groups": bot.groups.iter().map(|g| json!({"chat_id": g.chat_id, "name": g.name, "notify_only": g.notify_only})).collect::<Vec<_>>(),
        "skill_state_dir": fwd(&skill_state_dir()),
    })
}

/// 本机技能跨运行保存状态的目录（每个技能用自己名字的子目录）。
pub fn skill_state_dir() -> PathBuf {
    paths::data_dir().join("skill-state")
}

/// 把启用的技能和 `_shared` 复制到 `<root>`，SKILL.md 里的占位符渲染掉。先清空 `<root>`，所以停用的技能会被删掉。
fn install_skills(root: &Path, enabled: &[String], interp: &Interpreters) -> Result<(), String> {
    // 先在临时目录里生成完整内容，再同步过去：只改有变化的文件，正在用这些技能的其它运行不受影响
    let staging = root.with_file_name(format!(
        ".{}.staging-{}",
        root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        uuid::Uuid::new_v4().simple()
    ));
    let built = build_skills(&staging, root, enabled, interp).and_then(|_| mirror_dir(&staging, root));
    let _ = std::fs::remove_dir_all(&staging);
    built
}

/// 在 `staging` 里生成技能目录；SKILL.md 里的 `{{SKILL_DIR}}` 按最终位置 `root` 渲染。
fn build_skills(staging: &Path, root: &Path, enabled: &[String], interp: &Interpreters) -> Result<(), String> {
    io(&format!("创建 {}", staging.display()), std::fs::create_dir_all(staging))?;
    let src_root = skills::builtin_dir();
    copy_dir(&src_root.join("_shared"), &staging.join("_shared"))?;
    for name in enabled {
        let (dst, final_dir) = (staging.join(name), root.join(name));
        copy_dir(&skills::skill_dir(name).ok_or_else(|| format!("找不到技能：{name}"))?, &dst)?;
        let md_path = dst.join("SKILL.md");
        let md = io(&format!("读取 {}", md_path.display()), std::fs::read_to_string(&md_path))?;
        let mut vars = TemplateVars::default();
        vars.0.insert("SKILL_DIR", fwd(&final_dir));
        vars.0.insert("PYTHON", fwd(&interp.python));
        vars.0.insert("NODE", fwd(&interp.node));
        vars.0.insert("BEETLE_EXE", beetle_exe());
        let md = templates::render(&md, &vars).map_err(|e| format!("技能 {name} 的 SKILL.md：{e}"))?;
        write_file(&md_path, &md)?;
    }
    Ok(())
}

pub fn prepare(
    cfg: &AppConfig,
    bot: &Bot,
    group: &Group,
    interp: &Interpreters,
    trigger: &TriggerInfo,
) -> Result<PreparedWorkspace, String> {
    check_segment("机器人 id", &bot.id)?;
    check_segment("群标识 slug", &group.slug)?;
    let available = skills::list_all();
    for name in &bot.skills {
        if !available.iter().any(|s| &s.name == name) {
            return Err(format!("找不到内置技能：{name}"));
        }
    }

    let _guard = PREPARE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = paths::workspaces_dir().join(&bot.id).join(&group.slug);
    io("创建工作目录", std::fs::create_dir_all(dir.join("reports")))?;

    let claude_skills = dir.join(".claude").join("skills");
    install_skills(&claude_skills, &bot.skills, interp)?;
    install_skills(&dir.join(".agents").join("skills"), &bot.skills, interp)?;

    let deny = deny_rules(bot);
    let mut vars = TemplateVars::default();
    vars.0.insert("GROUP_NAME", group.name.clone());
    vars.0.insert("CHAT_ID", group.chat_id.clone());
    vars.0.insert("PROJECTS_BLOCK", templates::projects_block(group, &cfg.projects));
    vars.0.insert("DOC_URL", group.doc_url.clone().unwrap_or_else(|| "未配置".to_string()));
    vars.0.insert("SKILLS_DIR", fwd(&claude_skills));
    vars.0.insert("PYTHON", fwd(&interp.python));
    vars.0.insert("NODE", fwd(&interp.node));
    vars.0.insert("BEETLE_EXE", beetle_exe());
    let mut text = templates::render(&templates::load(&bot.template)?, &vars)?;
    text.push_str(&deny_section(&deny));
    write_file(&dir.join("CLAUDE.md"), &text)?;
    write_file(&dir.join("AGENTS.md"), &text)?;

    let mut claude_deny = deny.clone();
    claude_deny.extend(path_rules(&cfg.code_cache_dir()));
    let settings = json!({
        "permissions": {
            "deny": claude_deny,
            "additionalDirectories": [fwd(&cfg.code_cache_dir())],
        }
    });
    write_file(
        &dir.join(".claude").join("settings.json"),
        &serde_json::to_string_pretty(&settings).map_err(|e| format!("序列化 settings.json 失败：{e}"))?,
    )?;
    write_file(&dir.join(".codex").join("rules").join("beetle.rules"), &codex_rules(&deny))?;
    let agents = dir.join(".agents");
    write_file(
        &agents.join(crate::agy_guard::RULES_FILE),
        &serde_json::to_string_pretty(&agy_guard_rules(&dir, &deny, &cfg.code_cache_dir()))
            .map_err(|e| format!("序列化 agy 守卫规则失败：{e}"))?,
    )?;
    write_file(
        &agents.join("hooks.json"),
        &serde_json::to_string_pretty(&agy_hooks(&beetle_exe_native())).map_err(|e| format!("序列化 hooks.json 失败：{e}"))?,
    )?;
    // dsh：守卫插件 + 挂插件的 patch（规则同上一份 beetle-guard.json），指定模型用的 patch
    {
        use crate::agent::dsh;
        write_file(&agents.join(dsh::GUARD_PLUGIN), dsh::GUARD_PLUGIN_SRC)?;
        let rules = fwd(&agents.join(crate::agy_guard::RULES_FILE));
        write_file(&agents.join(dsh::GUARD_PATCH), &dsh::guard_patch(&beetle_exe_native(), &rules, &fwd(&dir)))?;
        write_file(&agents.join(dsh::MODEL_PATCH), dsh::MODEL_PATCH_SRC)?;
    }
    // 改名前生成的同名文件留在旧工作区里：删掉，免得 Codex 同时加载两份规则、Agent 读到过期配置
    let _ = std::fs::remove_file(dir.join(".codex").join("rules").join("bug-patrol.rules"));
    let _ = std::fs::remove_file(dir.join("bug-patrol.runtime.json"));

    // 旧版本每群共用一份运行时配置，现在按运行分文件；留着的旧文件删掉，免得 Agent 读到过期内容
    let _ = std::fs::remove_file(dir.join("beetle.runtime.json"));
    let runtime_dir = dir.join(RUNTIME_DIR);
    prune_runtime(&runtime_dir);
    check_segment("运行 id", &trigger.run_id)?;
    let runtime_json = runtime_dir.join(format!("{}.json", trigger.run_id));
    let files_dir = reply_files_dir(&runtime_json);
    write_file(
        &runtime_json,
        &serde_json::to_string_pretty(&runtime_value(cfg, bot, group, trigger, &files_dir))
            .map_err(|e| format!("序列化运行时配置失败：{e}"))?,
    )?;
    Ok(PreparedWorkspace { dir, runtime_json })
}

/// 单次运行最多自动回复的附件数。
pub const MAX_REPLY_FILES: usize = 5;
/// 单个附件的安全上限（200 MB）：防止异常大文件整份读进内存拖垮客户端。飞书实际能收多大以接口返回为准。
pub const MAX_REPLY_FILE_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyFile {
    pub name: String,
    pub bytes: Vec<u8>,
    /// mp4 的封面（同名 .png / .jpg / .jpeg，名字和内容）；有封面的视频以视频消息发，封面本身不再单独发。
    pub cover: Option<(String, Vec<u8>)>,
}

/// 本次运行的待发附件目录：与 `<run_id>.json` 同级，同群并发互不干扰。
pub fn reply_files_dir(runtime_json: &Path) -> PathBuf {
    runtime_json.with_extension("files")
}

/// 按 bot_id / group_slug / run_id 定位本次运行的待发附件目录。
pub fn reply_files_dir_for(bot_id: &str, group_slug: &str, run_id: &str) -> PathBuf {
    paths::workspaces_dir()
        .join(bot_id)
        .join(group_slug)
        .join(RUNTIME_DIR)
        .join(format!("{run_id}.files"))
}

/// Agent 写「请用户点选」的文件（见 `choice`），和待发附件目录同级。
pub fn choice_file_for(bot_id: &str, group_slug: &str, run_id: &str) -> PathBuf {
    reply_files_dir_for(bot_id, group_slug, run_id).with_extension("choice.json")
}

/// 本次运行收到的素材目录。
pub fn materials_dir_for(bot_id: &str, group_slug: &str, run_id: &str) -> PathBuf {
    paths::workspaces_dir().join(bot_id).join(group_slug).join("materials").join(run_id)
}

fn split_ext(name: &str) -> (&str, String) {
    match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, ext.to_ascii_lowercase()),
        None => (name, String::new()),
    }
}

/// 取出本次运行写入的待发附件并清理目录；同时返回被跳过文件的提示（如为空或超数量）。
/// 超过 `MAX_REPLY_FILE_BYTES` 的跳过并提示（飞书拒收时由发送方报原因）；mp4 配上同名图片做封面（.png 优先，其次 .jpg / .jpeg）。
pub fn take_reply_files(dir: &Path) -> (Vec<ReplyFile>, Vec<String>) {
    take_reply_files_limited(dir, MAX_REPLY_FILE_BYTES)
}

fn take_reply_files_limited(dir: &Path, max: u64) -> (Vec<ReplyFile>, Vec<String>) {
    let mut files = Vec::new();
    let mut notes = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (files, notes);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    let mut names: Vec<(String, PathBuf)> = Vec::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|s| s.to_str()).map(String::from) else {
            continue;
        };
        if name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() == 0 {
            notes.push(format!("附件「{name}」为空，已跳过"));
            continue;
        }
        if meta.len() > max {
            notes.push(format!("附件「{name}」超过 {} MB 的安全上限，已跳过", max / (1024 * 1024)));
            continue;
        }
        names.push((name, path));
    }
    // 给每个 mp4 找封面，被选作封面的图片不再作为普通附件
    let mut covers: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, (name, _)) in names.iter().enumerate() {
        let (stem, ext) = split_ext(name);
        if ext != "mp4" {
            continue;
        }
        let pick = ["png", "jpg", "jpeg"].iter().find_map(|want| {
            names.iter().position(|(n, _)| {
                let (s, e) = split_ext(n);
                s == stem && e == *want && !covers.values().any(|&c| names[c].0 == *n)
            })
        });
        if let Some(c) = pick {
            covers.insert(names[i].0.clone(), c);
        }
    }
    let cover_names: std::collections::HashSet<&str> = covers.values().map(|&c| names[c].0.as_str()).collect();
    for (name, path) in &names {
        if cover_names.contains(name.as_str()) {
            continue;
        }
        if files.len() >= MAX_REPLY_FILES {
            notes.push(format!("单次最多发送 {MAX_REPLY_FILES} 个附件，「{name}」已跳过"));
            continue;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                notes.push(format!("读取附件「{name}」失败：{e}"));
                continue;
            }
        };
        let cover = covers.get(name).and_then(|&c| std::fs::read(&names[c].1).ok().map(|b| (names[c].0.clone(), b)));
        files.push(ReplyFile { name: name.clone(), bytes, cover });
    }
    cleanup_reply_files(dir);
    (files, notes)
}

pub fn cleanup_reply_files(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}
/// 飞书项目未关闭工单清单的目录（建单脚本 bp_meegle.py 的 `Ledger` 用来查重，一个空间 + 类型一份）。
pub fn meegle_index_dir() -> PathBuf {
    paths::data_dir().join("meegle-index")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::BUILTIN_DENY;
    use crate::store::config::{Project, Trigger};
    use crate::store::datasource::{Access, DataSource, DbKind, DirectConn, SkillRef};
    use crate::test_support::test_home;

    fn fixture() -> (AppConfig, Bot, Group, Interpreters, TriggerInfo) {
        let mut cfg = AppConfig::default();
        cfg.owner_open_id = Some("ou_owner".into());
        cfg.projects.insert(
            "demo".into(),
            Project::new("git@gitee.com:a/demo.git", "release/*", "AGENTS.md", "示例服务", vec!["demo_config".into()]),
        );
        cfg.projects.insert(
            "other".into(),
            Project::new("git@x:a/other.git", "release/*", "AGENTS.md", "不相关项目", vec!["other_db".into()]),
        );
        cfg.dbs.insert("demo_config".into(), direct_ds("demo_config"));
        cfg.dbs.insert(
            "other_db".into(),
            DataSource {
                kind: DbKind::Mysql,
                description: "不相关的库".into(),
                access: Access::Skill(SkillRef { skill: "my-sql-skill".into(), database: "other_db".into(), note: String::new() }),
            },
        );
        let group = Group {
            chat_id: "oc_abc".into(),
            name: "测试群".into(),
            slug: "test-group".into(),
            projects: vec!["demo".into()],
            doc_url: Some("https://x.feishu.cn/docx/abc".into()),
            trigger: Trigger::Owner,
            all_projects: false,
            bot_trigger_keywords: Vec::new(),
            notify_only: false,
        };
        let mut bot = Bot::new_default("b1", "机器人", "cli_x");
        bot.groups.push(group.clone());
        let interp = Interpreters { python: PathBuf::from("C:\\Py\\python.exe"), node: PathBuf::from("node") };
        let trig = TriggerInfo { run_id: "run_1".into(), message_id: "om_1".into(), sender_open_id: "ou_bot_ns".into(), is_owner: true, from_bot: false };
        (cfg, bot, group, interp, trig)
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    /// 直连数据源（主机、账号只在配置里，运行时配置里不能出现）。
    fn direct_ds(db: &str) -> DataSource {
        DataSource {
            kind: DbKind::Mysql,
            description: "示例配置库".into(),
            access: Access::Direct(DirectConn {
                host: "db-host.example".into(),
                port: 3306,
                user: "demo_reader".into(),
                database: db.into(),
                ssh: None,
                timeout_secs: 5,
                max_rows: 200,
            }),
        }
    }

    #[test]
    fn concurrent_runs_in_same_group_get_own_runtime_and_keep_files() {
        // 同一个群两次运行：运行时配置各一份（带各自的触发消息），第二次准备不会删掉第一次正在用的技能文件
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.skills = vec!["issue-record".into()];
        let a = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let skill_md = a.dir.join(".claude/skills/issue-record/SKILL.md");
        let before = std::fs::metadata(&skill_md).unwrap().modified().unwrap();
        // 第一个运行期间 Python 生成的缓存和 Agent 写的报告都不能被清掉
        std::fs::create_dir_all(a.dir.join(".claude/skills/_shared/__pycache__")).unwrap();
        std::fs::write(a.dir.join(".claude/skills/_shared/__pycache__/x.pyc"), "c").unwrap();
        std::fs::write(a.dir.join("reports/r1.md"), "报告").unwrap();
        // 技能目录里多出来的旧文件要删
        std::fs::write(a.dir.join(".claude/skills/issue-record/stale.txt"), "旧").unwrap();

        let mut trig2 = trig.clone();
        trig2.run_id = "run_2".into();
        trig2.message_id = "om_2".into();
        let b = prepare(&cfg, &bot, &group, &interp, &trig2).unwrap();
        assert_eq!(a.dir, b.dir, "同群共用工作目录");
        assert_ne!(a.runtime_json, b.runtime_json);
        assert!(a.runtime_json.ends_with(".beetle/runtime/run_1.json"), "{:?}", a.runtime_json);
        let ra: Value = serde_json::from_str(&read(&a.runtime_json)).unwrap();
        let rb: Value = serde_json::from_str(&read(&b.runtime_json)).unwrap();
        assert_eq!((ra["trigger_message_id"].as_str(), rb["trigger_message_id"].as_str()), (Some("om_1"), Some("om_2")));
        assert_eq!(std::fs::metadata(&skill_md).unwrap().modified().unwrap(), before, "内容没变的文件不重写");
        assert!(a.dir.join(".claude/skills/_shared/__pycache__/x.pyc").exists());
        assert!(a.dir.join("reports/r1.md").exists());
        assert!(!a.dir.join(".claude/skills/issue-record/stale.txt").exists(), "多余文件被清理");
        assert!(!a.dir.join("beetle.runtime.json").exists(), "不再写共用的运行时配置");
        let staging_left = std::fs::read_dir(a.dir.join(".claude")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("staging"));
        assert!(!staging_left, "临时目录要删掉");
        // 运行结束删自己的那份，不影响另一份
        remove_runtime(&a.runtime_json);
        assert!(!a.runtime_json.exists() && b.runtime_json.exists());
    }

    #[test]
    fn prepare_writes_both_instruction_files_identical() {
        let _h = test_home();
        let (cfg, bot, group, interp, trig) = fixture();
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        assert_eq!(ws.dir, paths::workspaces_dir().join("b1").join("test-group"));
        let claude = read(&ws.dir.join("CLAUDE.md"));
        assert_eq!(claude, read(&ws.dir.join("AGENTS.md")));
        assert!(claude.contains("测试群") && claude.contains("oc_abc"));
        assert!(claude.contains("https://x.feishu.cn/docx/abc"));
        assert!(!claude.contains("{{"));
        assert!(!claude.contains('\\'), "模板里的路径应全是正斜杠");
        assert!(claude.contains("C:/Py/python.exe"));
        assert!(ws.dir.join("reports").is_dir());
    }

    #[test]
    fn missing_doc_url_renders_placeholder_and_null() {
        let _h = test_home();
        let (cfg, bot, mut group, interp, trig) = fixture();
        group.doc_url = None;
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        assert!(read(&ws.dir.join("CLAUDE.md")).contains("未配置"));
        let rt: Value = serde_json::from_str(&read(&ws.runtime_json)).unwrap();
        assert!(rt["doc_url"].is_null());
    }

    #[test]
    fn prepare_copies_only_enabled_skills_and_renders_placeholders() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.skills = vec!["code-sync".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        for root in [".claude/skills", ".agents/skills"] {
            let base = ws.dir.join(root);
            let md = read(&base.join("code-sync/SKILL.md"));
            assert!(!md.contains("{{"), "{root}");
            assert!(md.contains("C:/Py/python.exe"), "{root}");
            assert!(md.contains(&format!("{}/code-sync/scripts/sync_code.py", base.to_string_lossy().replace('\\', "/"))), "{root}");
            assert!(base.join("code-sync/scripts/sync_code.py").is_file());
            assert!(!base.join("chat-context").exists(), "{root}");
            assert!(base.join("_shared/bp_common.py").is_file(), "{root}");
            assert!(!base.join("_tests").exists(), "{root}");
        }
    }

    #[test]
    fn unknown_skill_is_an_error() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.skills = vec!["../evil".into()];
        assert!(prepare(&cfg, &bot, &group, &interp, &trig).is_err());
        bot.skills = vec!["nope".into()];
        assert!(prepare(&cfg, &bot, &group, &interp, &trig).unwrap_err().contains("nope"));
    }

    #[test]
    fn allow_override_removes_builtin_rules_only() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.allow_override = vec!["Bash(git push:*)".into(), "Bash(git commit:*)".into()];
        bot.extra_deny = vec!["Bash(git commit:*)".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let s: Value = serde_json::from_str(&read(&ws.dir.join(".claude/settings.json"))).unwrap();
        let deny: Vec<&str> = s["permissions"]["deny"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert!(!deny.contains(&"Bash(git push:*)"), "放开的内置规则不再出现");
        assert!(deny.contains(&"Bash(git commit:*)"), "extra_deny 里的仍然加上");
        assert!(deny.contains(&"Bash(git reset:*)"), "没放开的内置规则保留");
    }

    #[test]
    fn deny_rules_include_all_builtin_plus_extra() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.extra_deny = vec!["Bash(curl:*)".into(), "Bash(git push:*)".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let s: Value = serde_json::from_str(&read(&ws.dir.join(".claude/settings.json"))).unwrap();
        let deny: Vec<&str> = s["permissions"]["deny"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        for r in BUILTIN_DENY {
            assert!(deny.contains(r), "缺少 {r}");
        }
        assert!(deny.contains(&"Bash(curl:*)"));
        assert_eq!(deny.len(), BUILTIN_DENY.len() + 1 + path_rules(&paths::code_cache_dir()).len(), "重复的追加项应去重");
        let cache = paths::code_cache_dir().to_string_lossy().replace('\\', "/");
        for t in ["/.claude/**", "/.codex/**", "/.agents/**", "/CLAUDE.md", "/AGENTS.md", "/beetle.runtime.json"] {
            let r = format!("Edit({t})");
            assert!(deny.contains(&r.as_str()), "缺少 {r}");
        }
        let cache_rule = format!("Edit({}/**)", claude_abs_path(&cache));
        assert!(deny.contains(&cache_rule.as_str()), "缺少 {cache_rule}");
        assert!(!cache_rule.contains('\\'));
        assert!(deny.iter().all(|r| !r.starts_with("Write(")), "Write(path) 规则无效，不应出现");
        let dirs = s["permissions"]["additionalDirectories"].as_array().unwrap();
        assert!(dirs.iter().any(|d| d.as_str().unwrap() == paths::code_cache_dir().to_string_lossy().replace('\\', "/")));
    }

    #[test]
    fn agy_hooks_and_guard_rules_are_written() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.extra_deny = vec!["Bash(curl:*)".into(), "Bash(weird*:*)".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let hooks: Value = serde_json::from_str(&read(&ws.dir.join(".agents/hooks.json"))).unwrap();
        let h = &hooks["beetle-guard"]["PreToolUse"][0];
        assert_eq!(h["matcher"], "*");
        let cmd = h["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd.starts_with('"') && cmd.ends_with("\" --agy-guard beetle-guard.json"), "{cmd}");

        let rules: crate::agy_guard::GuardRules =
            serde_json::from_str(&read(&ws.dir.join(".agents/beetle-guard.json"))).unwrap();
        assert!(rules.deny.contains(&vec!["git".to_string(), "push".to_string()]));
        assert!(rules.deny.contains(&vec!["curl".to_string()]));
        assert!(rules.deny.iter().all(|r| r.iter().all(|t| !t.contains('*'))), "带通配符的规则跳过");
        let wsd = ws.dir.to_string_lossy().replace('\\', "/");
        for t in [".agents", "AGENTS.md", "CLAUDE.md", "beetle.runtime.json", ".claude", ".codex"] {
            assert!(rules.protect.contains(&format!("{wsd}/{t}")), "缺少 {t}：{:?}", rules.protect);
        }
        assert!(rules.protect.contains(&paths::code_cache_dir().to_string_lossy().replace('\\', "/")));
        // 用生成的规则实际判一次
        let v = crate::agy_guard::decide(
            &json!({"cwd": wsd, "toolCall": {"name": "run_command", "args": {"CommandLine": "cd x && git push"}}}),
            &rules,
        );
        assert_eq!(v["decision"], "deny");
        let v = crate::agy_guard::decide(
            &json!({"cwd": wsd, "toolCall": {"name": "write_file", "args": {"Path": "AGENTS.md"}}}),
            &rules,
        );
        assert_eq!(v["decision"], "deny");

        // dsh：插件、守卫 patch（指向同一份规则）、模型 patch 都写好；apply_patch 翻译成的 Paths 数组同样受保护
        use crate::agent::dsh;
        assert_eq!(read(&ws.dir.join(".agents").join(dsh::GUARD_PLUGIN)), dsh::GUARD_PLUGIN_SRC);
        assert_eq!(read(&ws.dir.join(".agents").join(dsh::MODEL_PATCH)), dsh::MODEL_PATCH_SRC);
        let patch = read(&ws.dir.join(".agents").join(dsh::GUARD_PATCH));
        assert!(patch.contains(&format!("rules: \"{wsd}/.agents/beetle-guard.json\"")), "{patch}");
        assert!(patch.contains(&format!("cwd: \"{wsd}\"")), "{patch}");
        let v = crate::agy_guard::decide(
            &json!({"cwd": wsd, "toolCall": {"name": "write_file", "args": {"Paths": ["reports/a.md", ".agents/beetle-dsh.yml"]}}}),
            &rules,
        );
        assert_eq!(v["decision"], "deny");
    }

    #[test]
    fn claude_abs_path_converts_drive_and_posix_paths() {
        assert_eq!(claude_abs_path("C:/Users/A/code"), "//c/Users/A/code");
        assert_eq!(claude_abs_path("d:/x"), "//d/x");
        assert_eq!(claude_abs_path("/home/a/code"), "//home/a/code");
    }

    #[test]
    fn codex_rules_file_forbids_builtin_bash_prefixes() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        bot.extra_deny = vec!["Bash(curl:*)".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let rules = read(&ws.dir.join(".codex/rules/beetle.rules"));
        assert!(rules.contains(r#"pattern=["git", "push"]"#));
        assert!(rules.contains(r#"pattern=["lark-cli", "im"]"#));
        assert!(rules.contains(r#"pattern=["mysql"]"#));
        assert!(rules.contains(r#"pattern=["curl"]"#));
        assert!(rules.contains(r#"decision="forbidden""#));
        assert!(!rules.contains("PowerShell"));
        // AGENTS.md 兜底：文字禁令
        assert!(read(&ws.dir.join("AGENTS.md")).contains("git push"));
    }

    #[test]
    fn runtime_json_contains_group_projects_and_no_secrets() {
        let _h = test_home();
        let (cfg, bot, group, interp, trig) = fixture();
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let text = read(&ws.runtime_json);
        assert!(!text.to_lowercase().contains("secret"));
        assert!(!text.contains('\\'), "运行时配置里的路径应全是正斜杠");
        let rt: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(rt["chat_id"], "oc_abc");
        assert_eq!(rt["group_name"], "测试群");
        assert_eq!(rt["doc_url"], "https://x.feishu.cn/docx/abc");
        assert_eq!(rt["owner_open_id"], "ou_owner");
        assert_eq!(rt["trigger_message_id"], "om_1");
        assert_eq!(rt["trigger_sender_open_id"], "ou_bot_ns");
        assert_eq!(rt["trigger_is_owner"], true);
        assert_eq!(rt["trigger_from_bot"], false);
        assert_eq!(rt["bot_id"], bot.id.as_str(), "--bot-send 靠它找到当前机器人");
        assert_eq!(rt["bot_groups"][0]["chat_id"], bot.groups[0].chat_id.as_str());
        assert_eq!(rt["bot_groups"][0]["notify_only"], false);
        assert_eq!(rt["skill_state_dir"], skill_state_dir().to_string_lossy().replace('\\', "/"));
        assert_eq!(rt["code_root"], paths::code_cache_dir().to_string_lossy().replace('\\', "/"));
        assert!(rt.get("requests_dir").is_none() && rt.get("sql_window").is_none(), "sql-window 相关字段已移除");
        assert_eq!(rt["review_state_dir"], paths::data_dir().join("pr-reviews").to_string_lossy().replace('\\', "/"));
        assert_eq!(rt["meegle_index_dir"], paths::data_dir().join("meegle-index").to_string_lossy().replace('\\', "/"));
        assert_eq!(rt["bitable_index_dir"], paths::data_dir().join("bitable-index").to_string_lossy().replace('\\', "/"));
        let projects = rt["projects"].as_object().unwrap();
        assert_eq!(projects.keys().collect::<Vec<_>>(), ["demo"]);
        assert_eq!(projects["demo"]["repo"], "git@gitee.com:a/demo.git");
        // 记录方式：gitee 仓库默认建 issue + 写飞书文档；issue 仓库与 token 变量名未改时为 null（脚本按默认推断）
        assert_eq!(projects["demo"]["record"], json!({"issue": true, "feishu_doc": true, "meegle": false, "feishu_task": false, "bitable": false}));
        assert!(projects["demo"]["issue_repo"].is_null() && projects["demo"]["token_env"].is_null());
        assert_eq!(projects["demo"]["rules_file"], "AGENTS.md");
        let dbs = rt["dbs"].as_array().unwrap();
        assert_eq!(dbs.len(), 1, "只含本群项目关联的数据源");
        assert_eq!(dbs[0]["alias"], "demo_config");
        assert_eq!(dbs[0]["kind"], "mysql");
        assert_eq!(dbs[0]["access"], "direct");
        assert_eq!(dbs[0]["database"], "demo_config");
        assert_eq!(projects["demo"]["dbs"], json!([dbs[0].clone()]), "项目的 dbs 展开成同样的对象");
        // 不泄露密码和连接信息
        assert!(!text.contains("\"password\""));
        assert!(!text.contains("\"host\""));
        assert!(!text.contains("db-host.example") && !text.contains("demo_reader"));
    }

    /// 技能方式的数据源：运行时写明用哪个技能查、库名和补充说明；一个库被多个项目关联时只出现一次。
    #[test]
    fn runtime_dbs_skill_access_and_dedup() {
        let _h = test_home();
        let (mut cfg, bot, mut group, interp, trig) = fixture();
        cfg.projects.get_mut("other").unwrap().dbs = vec!["other_db".into(), "demo_config".into()];
        group.projects = vec!["demo".into(), "other".into()];
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let rt: Value = serde_json::from_str(&read(&ws.runtime_json)).unwrap();
        let dbs = rt["dbs"].as_array().unwrap();
        let aliases: Vec<&str> = dbs.iter().map(|d| d["alias"].as_str().unwrap()).collect();
        assert_eq!(aliases, ["demo_config", "other_db"]);
        assert_eq!(dbs[1]["access"], "skill");
        assert_eq!(dbs[1]["skill"], "my-sql-skill");
        assert_eq!(dbs[1]["database"], "other_db");
    }

    /// 开了「全部项目」：运行时含全部项目和它们的库，常用项目列在 preferred_projects；CLAUDE.md 带定位说明。
    #[test]
    fn all_projects_scope_in_runtime_and_rules() {
        let _h = test_home();
        let (cfg, bot, mut group, interp, trig) = fixture();
        let rt_of = |g: &Group| -> Value {
            let ws = prepare(&cfg, &bot, g, &interp, &trig).unwrap();
            serde_json::from_str(&read(&ws.runtime_json)).unwrap()
        };
        let rt = rt_of(&group);
        assert_eq!(rt["projects"].as_object().unwrap().keys().collect::<Vec<_>>(), ["demo"]);
        assert_eq!((rt["all_projects"].clone(), rt["preferred_projects"].clone()), (json!(false), json!(["demo"])));

        group.all_projects = true;
        let rt = rt_of(&group);
        assert_eq!(rt["projects"].as_object().unwrap().keys().collect::<Vec<_>>(), ["demo", "other"]);
        let aliases: Vec<&str> = rt["dbs"].as_array().unwrap().iter().map(|d| d["alias"].as_str().unwrap()).collect();
        assert_eq!(aliases, ["demo_config", "other_db"]);
        assert_eq!((rt["all_projects"].clone(), rt["preferred_projects"].clone()), (json!(true), json!(["demo"])));
        let _guard = PREPARE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = paths::workspaces_dir().join(&bot.id).join(&group.slug);
        let md = read(&dir.join("CLAUDE.md"));
        assert!(md.contains(crate::templates::AUTO_LOCATE_HINT) && md.contains("`demo`【本群常用】") && md.contains("`other`："));
    }

    /// 技能文档里的 `{{BEETLE_EXE}}` 渲染成客户端可执行文件的绝对路径（正斜杠）。
    #[test]
    fn beetle_exe_placeholder_is_forward_slash_path() {
        let exe = beetle_exe();
        assert!(!exe.contains('\\'));
        assert_eq!(exe, std::env::current_exe().unwrap().to_string_lossy().replace('\\', "/"));
        let mut vars = TemplateVars::default();
        vars.0.insert("BEETLE_EXE", exe.clone());
        assert_eq!(templates::render("{{BEETLE_EXE}} --db-query demo", &vars).unwrap(), format!("{exe} --db-query demo"));
    }

    /// 设置页改了代码缓存目录：运行时 code_root、写保护规则、additionalDirectories 都跟着改。
    #[test]
    fn custom_code_cache_dir_is_used_everywhere() {
        let h = test_home();
        let (mut cfg, bot, group, interp, trig) = fixture();
        let custom = h.path().join("my-cache");
        cfg.code_cache_dir = Some(custom.to_string_lossy().into_owned());
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let want = custom.to_string_lossy().replace('\\', "/");
        let rt: Value = serde_json::from_str(&read(&ws.runtime_json)).unwrap();
        assert_eq!(rt["code_root"], want.as_str());
        let s: Value = serde_json::from_str(&read(&ws.dir.join(".claude/settings.json"))).unwrap();
        assert_eq!(s["permissions"]["additionalDirectories"][0], want.as_str());
        let rule = format!("Edit({}/**)", claude_abs_path(&want));
        assert!(s["permissions"]["deny"].as_array().unwrap().iter().any(|r| r == rule.as_str()), "缺少 {rule}");
    }

    /// 记录方式多选：项目里改过的 record / issue_repo / token_env 原样进运行时配置；默认技能带上 issue-record。
    #[test]
    fn runtime_json_contains_record_config_and_issue_skill() {
        let _h = test_home();
        let (mut cfg, bot, group, interp, trig) = fixture();
        let p = cfg.projects.get_mut("demo").unwrap();
        p.record = crate::store::config::RecordOpts { issue: true, feishu_doc: false, meegle: false, feishu_task: false, bitable: false };
        p.issue_repo = Some("team/issues".into());
        p.token_env = Some("MY_GITEE_TOKEN".into());
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let rt: Value = serde_json::from_str(&read(&ws.runtime_json)).unwrap();
        let demo = &rt["projects"]["demo"];
        assert_eq!(demo["record"], json!({"issue": true, "feishu_doc": false, "meegle": false, "feishu_task": false, "bitable": false}));
        assert!(demo["meegle"].is_null() && demo["feishu_task"].is_null() && demo["record_rule"].is_null());
        assert_eq!(demo["issue_repo"], "team/issues");
        assert_eq!(demo["token_env"], "MY_GITEE_TOKEN");
        for root in [".claude/skills", ".agents/skills"] {
            let base = ws.dir.join(root);
            assert!(base.join("issue-record/scripts/create_issue.py").is_file(), "{root}");
            for f in ["issue-record/scripts/create_work_item.py", "issue-record/scripts/create_task.py", "_shared/bp_meegle.py", "_shared/bp_task.py"] {
                assert!(base.join(f).is_file(), "{root} 缺少 {f}");
            }
            assert!(base.join("_shared/bp_issue.py").is_file(), "{root}");
            assert!(!read(&base.join("issue-record/SKILL.md")).contains("{{"), "{root}");
        }
        let md = read(&ws.dir.join("CLAUDE.md"));
        assert!(md.contains("issue-record/scripts/create_issue.py --project"), "模板第 5 步要调建 issue 脚本");
        assert!(md.contains("记录方式：建 issue（Gitee · team/issues）"), "项目清单里写明记录方式");
    }

    /// 旧配置里留着的 sql-window 设置不再写进运行时配置。
    #[test]
    fn runtime_ignores_legacy_sql_window_settings() {
        let _h = test_home();
        let (mut cfg, bot, group, interp, trig) = fixture();
        cfg.skill_settings.insert("sql-window".into(), json!({"chatId": "oc_demo", "status": "verified"}));
        cfg.owner_open_id = None;
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        let text = read(&ws.runtime_json);
        let rt: Value = serde_json::from_str(&text).unwrap();
        assert!(rt.get("sql_window").is_none() && !text.contains("oc_demo"));
        assert!(rt["owner_open_id"].is_null());
    }

    #[test]
    fn prepare_is_idempotent_and_removes_disabled_skills() {
        let _h = test_home();
        let (cfg, mut bot, group, interp, trig) = fixture();
        let ws1 = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        assert!(ws1.dir.join(".claude/skills/chat-context/SKILL.md").is_file());
        let first = read(&ws1.dir.join("CLAUDE.md"));
        bot.skills.retain(|s| s != "chat-context");
        let ws2 = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        assert_eq!(ws1.dir, ws2.dir);
        assert_eq!(first, read(&ws2.dir.join("CLAUDE.md")));
        for root in [".claude/skills", ".agents/skills"] {
            assert!(!ws2.dir.join(root).join("chat-context").exists(), "{root}");
            assert!(ws2.dir.join(root).join("code-sync/SKILL.md").is_file(), "{root}");
        }
    }

    #[test]
    fn reports_dir_keeps_existing_files() {
        let _h = test_home();
        let (cfg, bot, group, interp, trig) = fixture();
        let ws = prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        std::fs::write(ws.dir.join("reports/a.md"), "keep").unwrap();
        prepare(&cfg, &bot, &group, &interp, &trig).unwrap();
        assert_eq!(read(&ws.dir.join("reports/a.md")), "keep");
    }

    #[test]
    fn unsafe_group_slug_is_rejected() {
        let _h = test_home();
        let (cfg, bot, mut group, interp, trig) = fixture();
        group.slug = "../x".into();
        assert!(prepare(&cfg, &bot, &group, &interp, &trig).is_err());
    }

    fn reply_dir(files: &[(&str, usize)]) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("r.files");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, len) in files {
            std::fs::write(dir.join(name), vec![b'x'; *len]).unwrap();
        }
        (tmp, dir)
    }

    #[test]
    fn oversized_file_skipped_with_note() {
        let (_t, dir) = reply_dir(&[("huge.mp4", 11), ("ok.srt", 3)]);
        let (files, notes) = take_reply_files_limited(&dir, 10);
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["ok.srt"]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("huge.mp4"), "{notes:?}");
    }

    #[test]
    fn large_file_not_skipped() {
        let (_t, dir) = reply_dir(&[("big.mp4", 25 * 1024 * 1024)]);
        let (files, notes) = take_reply_files(&dir);
        assert_eq!(files.len(), 1);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn mp4_takes_same_name_cover() {
        let (_t, dir) = reply_dir(&[("a.mp4", 3), ("a.png", 2), ("a.srt", 1)]);
        let (files, notes) = take_reply_files(&dir);
        assert!(notes.is_empty());
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["a.mp4", "a.srt"]);
        assert_eq!(files[0].cover.as_ref().map(|c| c.0.as_str()), Some("a.png"));
        assert!(files[1].cover.is_none());
    }

    #[test]
    fn cover_without_video_is_plain_file() {
        let (_t, dir) = reply_dir(&[("b.png", 2)]);
        let (files, _) = take_reply_files(&dir);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "b.png");
        assert!(files[0].cover.is_none());
    }

    #[test]
    fn png_cover_preferred_over_jpg() {
        let (_t, dir) = reply_dir(&[("c.MP4", 3), ("c.png", 2), ("c.jpg", 2)]);
        let (files, _) = take_reply_files(&dir);
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["c.MP4", "c.jpg"]);
        assert_eq!(files[0].cover.as_ref().map(|c| c.0.as_str()), Some("c.png"));
    }
}
