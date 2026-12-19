//! 流程模板管理：模板的中文名称和用途说明（`templates/_meta.json`）、新建、删除，以及「用 AI 起草」。
//! 模板正文仍是 `templates/<name>.md`（见 `templates`）；`name` 是机器人配置里引用的键，建好后不改，
//! 界面上显示的是这里的中文名称，所以「改名」只改名称、不动文件名，机器人引用不受影响。

use crate::agent::{self, AgentRequest};
use crate::commands::blocking;
use crate::platform::{paths, proc};
use crate::runner;
use crate::store::config::{self, Engine};
use crate::templates;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TemplateMeta {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
}

/// 内置模板的名称和用途（用户不能改）。
pub fn builtin_meta(name: &str) -> Option<TemplateMeta> {
    let (t, d) = match name {
        "bug-hunt" => ("查 bug", "根据群聊定位线上 bug：同步最新代码、只读查库，给出根因和修复建议，按项目配置记录到文档 / issue / 工单"),
        "qa" => ("需求答疑", "读代码回答群里关于功能、逻辑、需求实现的问题"),
        "code-review" => ("代码审查", "群里贴 Gitee / GitHub 的 PR 链接时自动审查，回复审查结论"),
        _ => return None,
    };
    Some(TemplateMeta { title: t.into(), description: d.into() })
}

fn meta_path() -> PathBuf {
    templates::user_dir().join("_meta.json")
}

/// 读自建模板的名称 / 说明；文件不存在或损坏时当成空（只影响显示，不影响运行）。
pub fn read_meta() -> BTreeMap<String, TemplateMeta> {
    std::fs::read_to_string(meta_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_meta(meta: &BTreeMap<String, TemplateMeta>) -> Result<(), String> {
    let dir = templates::user_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建模板目录失败：{e}"))?;
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("_meta.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("写入模板信息失败：{e}"))?;
    std::fs::rename(&tmp, meta_path()).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存模板信息失败：{e}")
    })
}

/// 导入配置时把模板名称一起写进来（同名覆盖）。
pub fn merge_meta(items: Vec<(String, TemplateMeta)>) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let mut all = read_meta();
    all.extend(items);
    write_meta(&all)
}

fn template_path(name: &str) -> PathBuf {
    templates::user_dir().join(format!("{name}.md"))
}

fn clean_meta(title: &str, description: &str) -> Result<TemplateMeta, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("模板名称不能为空".into());
    }
    if title.chars().count() > 30 {
        return Err("模板名称最多 30 个字".into());
    }
    let description = description.trim();
    if description.chars().count() > 200 {
        return Err("用途说明最多 200 个字".into());
    }
    Ok(TemplateMeta { title: title.into(), description: description.into() })
}

/// 名称里的英文、数字拿来做文件名前缀，方便在目录里认；全中文时用 custom。再加时间戳保证不重名。
fn new_name(title: &str, now_ms: u128) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let prefix = if slug.is_empty() { "custom" } else { slug };
    let mut n = now_ms;
    let mut tail = Vec::new();
    while n > 0 {
        tail.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    tail.reverse();
    format!("{prefix}-{}", String::from_utf8(tail).unwrap_or_default())
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 新建自建模板：校验正文（未知变量在这里就报错），写正文和名称，返回模板键。
pub fn create_impl(title: &str, description: &str, content: &str) -> Result<String, String> {
    let meta = clean_meta(title, description)?;
    let mut meta_all = read_meta();
    if meta_all.values().any(|m| m.title == meta.title)
        || templates::BUILTIN_NAMES.iter().any(|b| builtin_meta(b).is_some_and(|m| m.title == meta.title))
    {
        return Err(format!("已经有叫「{}」的模板了，换个名称", meta.title));
    }
    let mut name = new_name(&meta.title, now_ms());
    while template_path(&name).exists() {
        name = new_name(&meta.title, now_ms() + 1);
    }
    crate::commands_ext::save_template_impl(&name, content)?;
    meta_all.insert(name.clone(), meta);
    if let Err(e) = write_meta(&meta_all) {
        let _ = std::fs::remove_file(template_path(&name));
        return Err(e);
    }
    Ok(name)
}

/// 改自建模板的名称 / 说明（内置模板的名称固定）。
pub fn update_meta_impl(name: &str, title: &str, description: &str) -> Result<(), String> {
    templates::check_name(name)?;
    if templates::builtin(name).is_some() {
        return Err("内置模板的名称不能改，可以「复制为新模板」后再改".into());
    }
    if !template_path(name).exists() {
        return Err(format!("找不到模板：{name}"));
    }
    let meta = clean_meta(title, description)?;
    let mut all = read_meta();
    if all.iter().any(|(k, m)| k != name && m.title == meta.title)
        || templates::BUILTIN_NAMES.iter().any(|b| builtin_meta(b).is_some_and(|m| m.title == meta.title))
    {
        return Err(format!("已经有叫「{}」的模板了，换个名称", meta.title));
    }
    all.insert(name.into(), meta);
    write_meta(&all)
}

/// 用这份模板的机器人名称。
pub fn used_by(cfg: &config::AppConfig, name: &str) -> Vec<String> {
    cfg.bots.iter().filter(|b| b.template == name).map(|b| b.name.clone()).collect()
}

/// 删除自建模板：内置的不能删；还有机器人在用时不删，提示先给它们换模板。
pub fn delete_impl(cfg: &config::AppConfig, name: &str) -> Result<(), String> {
    templates::check_name(name)?;
    if templates::builtin(name).is_some() {
        return Err("内置模板不能删除".into());
    }
    let users = used_by(cfg, name);
    if !users.is_empty() {
        return Err(format!("还有机器人在用这份模板：{}。先在机器人的「技能与模板」里换成别的模板再删", users.join("、")));
    }
    match std::fs::remove_file(template_path(name)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("删除模板失败：{e}")),
    }
    let mut all = read_meta();
    if all.remove(name).is_some() {
        write_meta(&all)?;
    }
    Ok(())
}

// ───────────── 用 AI 起草 ─────────────

/// 起草最多等这么久（只生成一份文字，正常几十秒）。
const DRAFT_TIMEOUT: Duration = Duration::from_secs(300);

/// 变量说明，给 AI 起草用（和 `templates::VAR_KEYS` 一一对应）。
pub const VAR_DOCS: [(&str, &str); 8] = [
    ("GROUP_NAME", "飞书群名称"),
    ("CHAT_ID", "飞书群 chatId"),
    ("PROJECTS_BLOCK", "本群可查的项目清单（每个项目的说明、仓库、关联数据源、记录方式），客户端按群生成"),
    ("DOC_URL", "本群的记录文档链接"),
    ("SKILLS_DIR", "技能目录（code-sync、db-query、chat-context、feishu-doc-record 等脚本都在这里）"),
    ("PYTHON", "Python 解释器路径"),
    ("NODE", "Node 路径"),
    ("BEETLE_EXE", "Beetle 客户端路径（直连查库用 \"{{BEETLE_EXE}}\" --db-query <别名>）"),
];

pub fn draft_prompt(description: &str) -> String {
    let vars: String = VAR_DOCS.iter().map(|(k, d)| format!("- {{{{{k}}}}}：{d}\n")).collect();
    let example = templates::builtin("qa").unwrap_or_default();
    format!(
        "你在帮用户写一份「流程模板」。流程模板是飞书群机器人的工作说明书：群里有人 @机器人 时，客户端在群工作目录里拉起 Claude Code / Codex，\
这份模板（替换变量后）就是它的 CLAUDE.md / AGENTS.md。\n\n\
用户想要的机器人：\n<<<\n{description}\n>>>\n\n\
要求：\n\
1. 只输出模板正文（Markdown），第一行是「# 名称（{{{{GROUP_NAME}}}}）」，不要任何解释、前言，也不要用 ``` 包起来。\n\
2. 只能用下面这些变量，写成 {{{{变量名}}}}，不要发明别的变量：\n{vars}\
3. 结构参照示例：开头说明身份和触发方式，写明这是无人值守的自动任务（不提问、不等确认）；「输出规则」（只在最后输出一次最终回复，群里看不到 markdown 渲染，用【】分节）；\
「可查的项目」放 {{{{PROJECTS_BLOCK}}}}；「流程」按步骤写，需要读代码时先用 code-sync 同步最新代码，需要查库时先读 {{{{SKILLS_DIR}}}}/db-query/SKILL.md 并只读查询；\
「最终回复」给出纯文本格式；「硬规则」写清不能做的事（默认不改代码、不提交、生产只读、不自己发飞书消息、个人敏感信息不外露）。\n\
4. 用中文写，具体、可执行，按用户描述的场景定制，不要照抄示例的业务内容。\n\
5. 不要调用任何工具、不要读写文件，直接输出正文。\n\n\
示例模板（需求答疑）：\n<<<\n{example}\n>>>\n"
    )
}

/// 去掉 AI 可能加的 ``` 包裹和前后空白。
pub fn clean_draft(text: &str) -> String {
    let t = text.trim();
    let t = match t.strip_prefix("```") {
        Some(rest) => {
            let body = rest.split_once('\n').map(|(_, b)| b).unwrap_or("");
            body.trim_end().strip_suffix("```").unwrap_or(body)
        }
        None => t,
    };
    format!("{}\n", t.trim())
}

/// 用本机引擎起草（优先 Claude Code，其次 Codex、agy、dsh），在临时目录里跑一次，只取最终结果。
pub async fn draft_impl(description: String) -> Result<String, String> {
    let description = description.trim().to_string();
    if description.is_empty() {
        return Err("先用一两句话描述想让机器人做什么".into());
    }
    if description.chars().count() > 2000 {
        return Err("描述太长了，控制在 2000 字以内".into());
    }
    let cfg = blocking(config::load).await?;
    let found = blocking(|| {
        Ok([Engine::Claude, Engine::Codex, Engine::Agy, Engine::Dsh]
            .into_iter()
            .find_map(|e| runner::find_engine(e).map(|p| (e, p))))
    })
    .await?;
    let Some((engine_kind, program)) = found else {
        return Err("本机没找到 Claude Code / Codex / agy / dsh，先到「环境检查」里装好再用 AI 起草".into());
    };
    let dir = paths::data_dir().join("template-drafts").join(format!("d{}", now_ms()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let _cleanup = RemoveDir(dir.clone());
    let runtime_json = dir.join("runtime.json");
    let _ = std::fs::write(&runtime_json, "{}");

    let engine = agent::engine_for(engine_kind);
    let req = AgentRequest {
        workspace: dir.clone(),
        runtime_json,
        prompt: draft_prompt(&description),
        resume_session: None,
        proxy: if engine_kind == Engine::Agy {
            crate::platform::sysproxy::agy_proxy(cfg.proxy.clone())
        } else {
            cfg.proxy.clone()
        },
        extra_writable_dirs: vec![],
        model: None,
        extra_env: vec![],
    };
    let spec = engine.launch(&program, &req);
    agent::clear_stale_outputs(&spec);
    let mut child = proc::spawn(&spec)?;
    let mut lines = child.lines();
    let mut last_resp = agent::LastResponse::default();
    let mut final_text: Option<String> = None;
    let mut error: Option<String> = None;
    let read = async {
        while let Some(line) = lines.recv().await {
            for ev in engine.parse_line(&line) {
                match ev {
                    agent::AgentEvent::ResponseDelta { step, text } => last_resp.push(step, &text),
                    agent::AgentEvent::Final(t) => final_text = Some(last_resp.resolve(t)),
                    agent::AgentEvent::Error(e) => error = Some(e),
                    _ => {}
                }
            }
        }
    };
    if tokio::time::timeout(DRAFT_TIMEOUT, read).await.is_err() {
        child.kill_tree();
        return Err("AI 起草超过 5 分钟没完成，已停止。可以把描述写短一点再试".into());
    }
    let info = match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
        Ok(info) => info,
        Err(_) => return Err("AI 起草进程没有正常退出".into()),
    };
    if let Some(e) = error {
        return Err(format!("AI 起草失败：{e}"));
    }
    if info.code != Some(0) {
        let t = info.stderr_tail.trim();
        let n = t.chars().count();
        let tail: String = t.chars().skip(n.saturating_sub(300)).collect();
        return Err(format!("AI 起草失败（{} 退出码 {:?}）：{tail}", runner::program_name(engine_kind), info.code));
    }
    match engine.final_from_files(&spec).or(final_text) {
        Some(t) if !t.trim().is_empty() => Ok(clean_draft(&t)),
        _ => Err("AI 没有生成内容，换个说法再试".into()),
    }
}

struct RemoveDir(PathBuf);
impl Drop for RemoveDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ───────────── 命令 ─────────────

#[tauri::command]
pub async fn create_template(title: String, description: String, content: String) -> Result<String, String> {
    blocking(move || create_impl(&title, &description, &content)).await
}

#[tauri::command]
pub async fn update_template_meta(name: String, title: String, description: String) -> Result<(), String> {
    blocking(move || update_meta_impl(&name, &title, &description)).await
}

#[tauri::command]
pub async fn delete_template(name: String) -> Result<(), String> {
    blocking(move || delete_impl(&config::load()?, &name)).await
}

#[tauri::command]
pub async fn draft_template(description: String) -> Result<String, String> {
    draft_impl(description).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_name_is_valid_and_readable() {
        let n = new_name("福灵助手", 1_700_000_000_000);
        assert!(n.starts_with("custom-"), "{n}");
        assert!(templates::check_name(&n).is_ok());
        let n = new_name("FreeLink 小助理 v2", 1);
        assert_eq!(n, "freelink-v2-1");
    }

    #[test]
    fn meta_is_checked() {
        assert!(clean_meta("  ", "").is_err());
        assert!(clean_meta(&"字".repeat(31), "").is_err());
        assert_eq!(clean_meta(" 助手 ", " 说明 ").unwrap(), TemplateMeta { title: "助手".into(), description: "说明".into() });
    }

    #[test]
    fn draft_is_unwrapped() {
        assert_eq!(clean_draft("```markdown\n# 助手\n正文\n```"), "# 助手\n正文\n");
        assert_eq!(clean_draft("\n# 助手\n"), "# 助手\n");
    }

    #[test]
    fn draft_prompt_lists_every_var_and_renders() {
        let p = draft_prompt("查订单");
        for k in templates::VAR_KEYS {
            assert!(p.contains(&format!("{{{{{k}}}}}")), "缺变量说明 {k}");
        }
        assert_eq!(VAR_DOCS.len(), templates::VAR_KEYS.len());
        assert!(p.contains("查订单"));
    }

    #[test]
    fn create_rename_delete_custom_template() {
        let _home = crate::test_support::test_home();
        assert!(create_impl("助手", "", "用了不存在的 {{NOPE}}").unwrap_err().contains("NOPE"), "未知变量建不了");
        assert!(create_impl("查 bug", "", "x {{GROUP_NAME}}").is_err(), "不能和内置模板同名");

        let name = create_impl("福灵助手", "业务咨询", "# 福灵助手（{{GROUP_NAME}}）").unwrap();
        assert_eq!(templates::load(&name).unwrap(), "# 福灵助手（{{GROUP_NAME}}）");
        let info = crate::commands_ext::list_templates_impl().unwrap();
        let t = info.iter().find(|t| t.name == name).unwrap();
        assert_eq!((t.title.as_str(), t.description.as_str(), t.builtin), ("福灵助手", "业务咨询", false));
        assert!(create_impl("福灵助手", "", "x").is_err(), "名称不能重复");

        update_meta_impl(&name, "福灵小助理", "改过").unwrap();
        assert_eq!(read_meta()[&name].title, "福灵小助理");
        assert!(update_meta_impl("qa", "别的", "").is_err(), "内置模板不能改名");

        // 有机器人在用时不删
        let mut cfg = config::AppConfig::default();
        let mut b = config::Bot::new_default("b1", "小助理", "cli_x");
        b.template = name.clone();
        cfg.bots.push(b);
        assert!(delete_impl(&cfg, &name).unwrap_err().contains("小助理"));
        assert!(delete_impl(&config::AppConfig::default(), "qa").is_err(), "内置模板不能删");

        delete_impl(&config::AppConfig::default(), &name).unwrap();
        assert!(!template_path(&name).exists());
        assert!(!read_meta().contains_key(&name));
        assert!(crate::commands_ext::list_templates_impl().unwrap().iter().all(|t| t.name != name));
    }

    /// 真机验证：用本机引擎起草一份，能通过保存校验。手动跑：cargo test --lib draft_with_real_engine -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn draft_with_real_engine() {
        let text = draft_impl("群里有人问某个店铺的订单为什么没同步时，读代码查同步逻辑、只读查库，给出原因".into()).await.unwrap();
        println!("{text}");
        crate::commands_ext::validate_template("draft", &text).unwrap();
        assert!(text.starts_with('#'), "第一行应是标题");
    }

    #[test]
    fn builtin_titles_exist() {
        for b in templates::BUILTIN_NAMES {
            assert!(builtin_meta(b).is_some(), "{b}");
        }
    }
}
