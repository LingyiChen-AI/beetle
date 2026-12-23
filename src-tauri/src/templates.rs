//! 流程模板：Agent 的工作说明书，渲染后写进群工作目录的 CLAUDE.md / AGENTS.md。
//! 先找用户自定义版本 `<config_dir>/templates/<name>.md`，没有再用内置版本。

use crate::platform::paths;
use crate::store::config::{Group, Project};
use std::collections::BTreeMap;

/// 模板变量。键：GROUP_NAME, CHAT_ID, PROJECTS_BLOCK, DOC_URL, SKILLS_DIR, PYTHON, NODE, BEETLE_EXE。
#[derive(Debug, Clone, Default)]
pub struct TemplateVars(pub BTreeMap<&'static str, String>);

/// 替换 `{{KEY}}`。单遍扫描模板，替换进去的值不会被再次扫描；
/// 模板里出现 vars 没有的 `{{KEY}}`（KEY 为大写字母和下划线）返回错误。
pub fn render(template: &str, vars: &TemplateVars) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end)
                if end > 0
                    && after[..end].bytes().all(|b| b.is_ascii_uppercase() || b == b'_') =>
            {
                let key = &after[..end];
                match vars.0.get(key) {
                    Some(v) => out.push_str(v),
                    None => return Err(format!("模板里有未替换的变量：{{{{{key}}}}}")),
                }
                rest = &after[end + 2..];
            }
            _ => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

pub fn builtin(name: &str) -> Option<&'static str> {
    match name {
        "bug-hunt" => Some(include_str!("../resources/templates/bug-hunt.md")),
        "qa" => Some(include_str!("../resources/templates/qa.md")),
        "code-review" => Some(include_str!("../resources/templates/code-review.md")),
        "avatar" => Some(include_str!("../resources/templates/avatar.md")),
        _ => None,
    }
}

/// 内置模板名。
pub const BUILTIN_NAMES: [&str; 3] = ["bug-hunt", "qa", "code-review"];

/// 内部模板：只给分身用，不出现在模板列表里，也不允许用户保存 / 重置。
pub const INTERNAL_NAMES: [&str; 1] = ["avatar"];

/// 内部模板不允许改。
pub fn check_not_internal(name: &str) -> Result<(), String> {
    if INTERNAL_NAMES.contains(&name) {
        return Err(format!("{name} 是内部模板，不能修改"));
    }
    Ok(())
}

/// 渲染工作说明书时提供的全部变量名（保存模板前用它做校验）。
pub const VAR_KEYS: [&str; 8] =
    ["GROUP_NAME", "CHAT_ID", "PROJECTS_BLOCK", "DOC_URL", "SKILLS_DIR", "PYTHON", "NODE", "BEETLE_EXE"];

/// 用户自定义 / 修改过的模板所在目录。
pub fn user_dir() -> std::path::PathBuf {
    paths::config_dir().join("templates")
}

/// 模板名只允许字母、数字、`-`、`_`（同时防路径穿越）。
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("模板名不合法：{name}（只能用字母、数字、- 和 _）"));
    }
    Ok(())
}

/// 先找用户版本 `<config_dir>/templates/<name>.md`，没有再用内置。
pub fn load(name: &str) -> Result<String, String> {
    check_name(name)?;
    // 内部模板不读用户目录（用户不能改）
    if !INTERNAL_NAMES.contains(&name) {
        let path = paths::config_dir().join("templates").join(format!("{name}.md"));
        match std::fs::read_to_string(&path) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("读取模板 {} 失败：{e}", path.display())),
        }
    }
    builtin(name)
        .map(String::from)
        .ok_or_else(|| format!("找不到模板：{name}"))
}

/// 可查的项目清单（见 `Group::scope`），每个项目三行（说明与仓库、关联数据源、记录方式）；群里登记了但配置里没有的项目跳过。
pub fn projects_block(group: &Group, projects: &BTreeMap<String, Project>) -> String {
    let scope = group.scope(projects);
    if scope.is_empty() {
        return "（还没有可查的项目：请在客户端「项目」页添加项目，或在群设置里关联项目）".to_string();
    }
    let list = scope
        .into_iter()
        .map(|(name, p, preferred)| {
            let tag = if group.all_projects && preferred { "【本群常用】" } else { "" };
            let dbs = if p.dbs.is_empty() {
                "无".to_string()
            } else {
                p.dbs
                    .iter()
                    .map(|d| format!("`{d}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let ticket = p
                .ticket_format
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| {
                    let body = t.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n");
                    format!("\n  缺陷单写法（本项目建缺陷单 / issue / 任务时，正文按下面写，代替默认结构；第一行仍是 `## 标题`）：\n{body}")
                })
                .unwrap_or_default();
            let hints = field_hints(p);
            format!(
                "- `{name}`{tag}：{}（仓库 {}，分支 `{}` 取最新）
  数据源：{dbs}
  记录方式：{}{ticket}{hints}",
                p.description,
                p.repo,
                p.branch_glob,
                record_desc(p)
            )
        })
        .collect::<Vec<_>>()
        .join("
");
    if group.all_projects {
        format!("{AUTO_LOCATE_HINT}\n\n{list}")
    } else {
        list
    }
}

/// 开了「全部项目」（含私聊）时写在项目清单前面：让 AI 自己定位项目。
pub const AUTO_LOCATE_HINT: &str = "下面是机器人可查的全部项目，标【本群常用】的优先考虑。\
先根据问题里的项目名、产品 / 功能名、页面、接口、表名、报错等线索判断属于哪个项目（一个问题可能涉及多个项目）；\
线索不够时选最可能的项目去查，并在回复里写明「按 X 项目查的」。不要因为某个项目不在本群常用里就拒绝或让人去改配置；\
只有清单里完全没有相关项目时，才说明需要在客户端添加哪个项目。查库、建 issue / 工单 / 任务、写文档都按定位到的项目的配置做。";

/// 建飞书项目工单时 AI 判断的字段里写了「填写说明」的：按字段列出，缩进放进该项目条目；都没写就是空串。
fn field_hints(p: &Project) -> String {
    let Some(m) = p.meegle.as_ref().filter(|_| p.record.meegle) else {
        return String::new();
    };
    let items: Vec<String> = m
        .ai_fields
        .iter()
        .filter(|f| f.pick.is_empty() && !f.hint.trim().is_empty())
        .map(|f| {
            let name = if f.field_name.is_empty() { &f.field_key } else { &f.field_name };
            let body = f.hint.trim().lines().map(|l| format!("      {}", l.trim_end())).collect::<Vec<_>>().join("\n");
            format!("    - {name}：\n{body}")
        })
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!("\n  工单字段填写说明（建飞书项目工单时 --field 按下面选，选项名照抄可选项）：\n{}", items.join("\n"))
}

fn one_line(s: &str) -> String {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 优先级交给 AI 判断时，才把优先级规则写给 Agent。
/// 关联工作项类字段（如「工单发现版本」）：值是另一个工作项的 id，可选项要建单时现查（见 bp_meegle.py `is_related`）。
pub fn is_related_field(ty: &str) -> bool {
    let t = ty.to_ascii_lowercase();
    t.contains("related") && (t.contains("work_item") || t.contains("workitem"))
}

fn judge_priority(m: &crate::store::config::MeegleTarget) -> bool {
    m.ai_fields.iter().any(|f| f.field_key == "priority" || f.field_name.contains("优先级"))
}

/// 项目的记录方式（建 issue / 写飞书文档，可同时选），写进项目清单给 Agent 看。
pub fn record_desc(p: &Project) -> String {
    let mut v: Vec<String> = Vec::new();
    if p.record.issue {
        v.push(match crate::issue::target(p) {
            Some(t) => format!("建 issue（{} · {}）", t.platform.label(), t.full()),
            None => "建 issue（但仓库不是 gitee.com / github.com，无法建）".to_string(),
        });
    }
    if p.record.meegle {
        v.push(match &p.meegle {
            Some(m) => {
                let judge: Vec<String> = m
                    .ai_fields
                    .iter()
                    // 自动选的关联字段（最小 / 最新版本）由建单脚本现查决定，不让 AI 判断
                    .filter(|f| f.pick.is_empty())
                    .map(|f| {
                        let base = if f.field_name.is_empty() { &f.field_key } else { &f.field_name };
                        let name = if f.optional { format!("{base}[选填]") } else { base.clone() };
                        if is_related_field(&f.field_type) {
                            format!("{name}（关联工作项，先 --plan 看可选名称再填）")
                        } else if f.options.is_empty() {
                            format!("{name}（填文字）")
                        } else {
                            format!("{name}（{}）", f.options.iter().map(|o| o.name.as_str()).collect::<Vec<_>>().join("/"))
                        }
                    })
                    .collect();
                let mut extra = String::new();
                if !judge.is_empty() {
                    extra += &format!("；建单时按问题判断：{}", judge.join("、"));
                }
                let auto: Vec<String> = m
                    .ai_fields
                    .iter()
                    .filter(|f| !f.pick.is_empty())
                    .map(|f| {
                        let base = if f.field_name.is_empty() { &f.field_key } else { &f.field_name };
                        format!("{base}（{}）", if f.pick == "min" { "最小版本" } else { "最新版本" })
                    })
                    .collect();
                if !auto.is_empty() {
                    extra += &format!("；自动填、不用传：{}", auto.join("、"));
                }
                if !m.title_format.trim().is_empty() {
                    extra += &format!(
                        "；工单标题会按「{}」自动生成，报告的 ## 标题只写缺陷简要说明，不要自己加【】前缀",
                        one_line(m.title_format.trim())
                    );
                }
                if judge_priority(m) {
                    extra += &format!("；优先级规则：{}", one_line(m.priority_rule_or_default()));
                }
                let cands = m.candidates();
                if !cands.is_empty() {
                    let names: Vec<String> = cands
                        .iter()
                        .enumerate()
                        .map(|(i, u)| if i == 0 && m.assignee.is_some() { format!("{}（默认）", u.name) } else { u.name.clone() })
                        .collect();
                    extra += &format!("；候选处理人：{}", names.join("、"));
                    let rule = m.assign_rule.trim();
                    extra += &if rule.is_empty() { "；都派给默认处理人".to_string() } else { format!("；分派规则：{}", one_line(rule)) };
                }
                format!(
                    "建飞书项目工单（{} · {}{}）",
                    if m.space_name.is_empty() { &m.project_key } else { &m.space_name },
                    if m.work_item_type_name.is_empty() { &m.work_item_type } else { &m.work_item_type_name },
                    extra
                )
            }
            None => "建飞书项目工单（但还没选空间，无法建）".to_string(),
        });
    }
    if p.record.feishu_task {
        let t = p.feishu_task.clone().unwrap_or_default();
        let mut extra: Vec<String> = Vec::new();
        if !t.tasklist_name.is_empty() {
            extra.push(format!("清单 {}", t.tasklist_name));
        }
        if !t.assignee_name.is_empty() {
            extra.push(format!("负责人 {}", t.assignee_name));
        }
        v.push(if extra.is_empty() { "建飞书任务".to_string() } else { format!("建飞书任务（{}）", extra.join("，")) });
    }
    if p.record.bitable {
        v.push(match p.bitable.as_ref().filter(|b| !b.columns.is_empty()) {
            Some(b) => {
                let judge: Vec<String> = b
                    .columns
                    .iter()
                    .filter(|c| c.source == "ai")
                    .map(|c| {
                        let mut s = c.field_name.clone();
                        if !c.options.is_empty() {
                            s += &format!("（{}{}）", c.options.join("/"), if c.multiple { "，可多选" } else { "" });
                        } else if !c.users.is_empty() {
                            s += &format!("（候选：{}）", c.users.iter().map(|u| u.name.as_str()).collect::<Vec<_>>().join("、"));
                        }
                        if !c.hint.trim().is_empty() {
                            s += &format!("[{}]", one_line(c.hint.trim()));
                        }
                        s
                    })
                    .collect();
                let name = if b.table_name.is_empty() { "第一次记录时自动建表" } else { &b.table_name };
                let mut extra = String::new();
                if !judge.is_empty() {
                    extra += &format!("；写入时按问题判断：{}", judge.join("、"));
                }
                let linked: Vec<&str> = b.columns.iter().filter(|c| c.source.starts_with("meegle.")).map(|c| c.field_name.as_str()).collect();
                if !linked.is_empty() {
                    extra += &format!("；{} 同飞书项目工单（不用判断，先建工单再写表）", linked.join("、"));
                }
                format!("写飞书多维表格（{name}{extra}）")
            }
            None => "写飞书多维表格（但还没配字段，无法写）".to_string(),
        });
    }
    if p.record.feishu_doc {
        v.push("写飞书文档".to_string());
    }
    let base = if v.is_empty() { "不记录".to_string() } else { v.join(" + ") };
    match p.record_rule.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(rule) if !v.is_empty() => format!("{base}；记录规则：{}", rule.replace('\n', " ")),
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::Trigger;
    use crate::test_support::test_home;

    fn full_vars() -> TemplateVars {
        let mut m = BTreeMap::new();
        for (k, v) in [
            ("GROUP_NAME", "测试群"),
            ("CHAT_ID", "oc_abc"),
            ("PROJECTS_BLOCK", "- `demo`：示例服务"),
            ("DOC_URL", "https://x.feishu.cn/docx/abc"),
            ("SKILLS_DIR", "C:/skills"),
            ("PYTHON", "python"),
            ("NODE", "node"),
            ("BEETLE_EXE", "C:/Beetle/beetle.exe"),
        ] {
            m.insert(k, v.to_string());
        }
        TemplateVars(m)
    }

    fn group(projects: &[&str]) -> Group {
        Group {
            chat_id: "oc_abc".into(),
            name: "测试群".into(),
            slug: "test".into(),
            projects: projects.iter().map(|s| s.to_string()).collect(),
            doc_url: None,
            trigger: Trigger::Owner,
            all_projects: false,
            bot_trigger_keywords: Vec::new(),
            notify_only: false,
        }
    }

    fn project(desc: &str, dbs: &[&str]) -> Project {
        Project::new("git@x:a/b.git", "release/*", "AGENTS.md", desc, dbs.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn render_replaces_all_vars() {
        let out = render("{{GROUP_NAME}}/{{CHAT_ID}}/{{GROUP_NAME}}", &full_vars()).unwrap();
        assert_eq!(out, "测试群/oc_abc/测试群");
    }

    #[test]
    fn render_errors_on_leftover_var() {
        let err = render("x {{NOPE}}", &full_vars()).unwrap_err();
        assert!(err.contains("{{NOPE}}"));
        assert!(err.starts_with("模板里有未替换的变量："));
    }

    #[test]
    fn render_does_not_rescan_substituted_values() {
        let mut v = full_vars();
        v.0.insert("PROJECTS_BLOCK", "示例 {{FOO}} 文本".into());
        assert_eq!(render("{{PROJECTS_BLOCK}}", &v).unwrap(), "示例 {{FOO}} 文本");
    }

    #[test]
    fn builtin_bug_hunt_has_no_silence_rule() {
        let t = builtin("bug-hunt").unwrap();
        assert!(!t.contains("整个过程中不要输出任何文字"));
        // 群回复给一线 / 产品看：结论、影响、现在怎么做、进度；研发小节只在缺陷单（reports 文件）里
        for s in ["### 结论", "### 影响", "### 现在可以怎么做", "### 进度"] {
            assert!(t.contains(s), "群回复缺小节 {s}");
        }
        assert!(!t.contains("### 修复建议") && !t.contains("### 复现步骤"), "群回复不再套研发模板");
        for s in ["**问题描述**", "**复现前提**", "**复现步骤**", "**预期结果**", "**实际结果**", "**验收标准**", "**修复建议**", "**数据依据**"] {
            assert!(t.contains(s), "缺陷单结构缺 {s}");
        }
        assert!(t.contains("禁止出现") && t.contains("order_sub_status=10"), "群回复要有技术字段禁用清单");
        assert!(!t.contains("【记录】"), "群回复的「记录」一节已改名「进度」");
        assert!(!t.contains("群主"));
        assert!(!t.contains("{{SCRIPTS}}"));
    }

    #[test]
    fn builtin_qa_has_answer_sections() {
        let t = builtin("qa").unwrap();
        assert!(t.contains("### 回答") && t.contains("### 依据"));
        assert!(builtin("nope").is_none());
    }

    #[test]
    fn builtin_templates_render_with_full_vars() {
        for name in BUILTIN_NAMES {
            let out = render(builtin(name).unwrap(), &full_vars()).unwrap();
            assert!(out.contains("测试群"), "{name}");
            assert!(!out.contains("{{"), "{name}");
        }
    }

    #[test]
    fn builtin_code_review_outputs_json_and_forbids_writes() {
        let t = builtin("code-review").unwrap();
        for must in ["pr_fetch.py", "pr_review_state.py", "sync_code.py", "--pr", "\"findings\"", "\"severity\"", "carried", "resolved", "不改代码", "不推送"] {
            assert!(t.contains(must), "code-review 模板缺少 {must}");
        }
        assert!(!t.contains("{{SCRIPTS}}"));
    }

    #[test]
    fn user_template_overrides_builtin() {
        let home = test_home();
        assert_eq!(load("bug-hunt").unwrap(), builtin("bug-hunt").unwrap());
        let dir = paths::config_dir().join("templates");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bug-hunt.md"), "自定义 {{GROUP_NAME}}").unwrap();
        assert_eq!(load("bug-hunt").unwrap(), "自定义 {{GROUP_NAME}}");
        drop(home);
    }

    #[test]
    fn internal_template_loads_but_is_not_listed_or_editable() {
        assert!(!BUILTIN_NAMES.contains(&"avatar"));
        assert!(builtin("avatar").is_some());
        assert_eq!(check_not_internal("avatar").unwrap_err(), "avatar 是内部模板，不能修改");
        assert!(check_not_internal("qa").is_ok());
    }

    #[test]
    fn internal_template_ignores_user_dir() {
        let _home = test_home();
        let dir = paths::config_dir().join("templates");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("avatar.md"), "被篡改").unwrap();
        assert_eq!(load("avatar").unwrap(), builtin("avatar").unwrap());
    }

    #[test]
    fn load_unknown_template_errors() {
        let _home = test_home();
        assert!(load("nope").unwrap_err().contains("nope"));
    }

    #[test]
    fn load_rejects_path_traversal() {
        let _home = test_home();
        assert!(load("../config").is_err());
    }

    #[test]
    fn projects_block_format() {
        let mut projects = BTreeMap::new();
        projects.insert("demo".to_string(), project("示例服务", &["demo_config", "demo_test"]));
        projects.insert("rpa".to_string(), project("自动化", &["demo_test", "demo_worker"]));
        let g = group(&["demo", "rpa"]);
        let block = projects_block(&g, &projects);
        assert_eq!(
            block,
            "- `demo`：示例服务（仓库 git@x:a/b.git，分支 `release/*` 取最新）\n  数据源：`demo_config`, `demo_test`\n  记录方式：写飞书文档\n\
             - `rpa`：自动化（仓库 git@x:a/b.git，分支 `release/*` 取最新）\n  数据源：`demo_test`, `demo_worker`\n  记录方式：写飞书文档"
        );
    }

    /// 配了「缺陷单写法」的项目：写法原文缩进放进该项目条目；没配的项目不出现这一段。
    #[test]
    fn projects_block_includes_ticket_format_only_when_set() {
        let mut projects = BTreeMap::new();
        let mut wo = project("工单", &[]);
        wo.ticket_format = Some("【前置条件】\n【操作步骤】\n".into());
        projects.insert("wo".to_string(), wo);
        projects.insert("rpa".to_string(), project("自动化", &[]));
        let block = projects_block(&group(&["wo", "rpa"]), &projects);
        assert!(block.contains("缺陷单写法（本项目建缺陷单"), "{block}");
        assert!(block.contains("\n    【前置条件】\n    【操作步骤】"), "{block}");
        assert_eq!(block.matches("缺陷单写法").count(), 1, "没配的项目不出现：{block}");
    }

    /// 字段写了填写说明：按字段缩进列在项目条目里；没写的字段、自动选的关联字段、没勾建工单的项目都不出现。
    #[test]
    fn projects_block_lists_field_hints() {
        use crate::store::config::{MeegleAiField, MeegleTarget};
        let field = |name: &str, hint: &str, pick: &str| MeegleAiField {
            field_key: format!("k_{name}"),
            field_name: name.into(),
            field_type: "select".into(),
            hint: hint.into(),
            pick: pick.into(),
            ..Default::default()
        };
        let mut rpa = project("自动化", &[]);
        rpa.record.meegle = true;
        rpa.meegle = Some(MeegleTarget {
            project_key: "pk".into(),
            ai_fields: vec![
                field("RPA缺陷性质", "代码写错选程序功能/逻辑缺陷\n平台改版选平台与三方黑盒适配", ""),
                field("RPA平台", "", ""),
                field("发现版本", "不该出现", "min"),
            ],
            ..Default::default()
        });
        let mut projects = BTreeMap::new();
        projects.insert("rpa".to_string(), rpa.clone());
        let block = projects_block(&group(&["rpa"]), &projects);
        assert!(block.contains("工单字段填写说明"), "{block}");
        assert!(block.contains("    - RPA缺陷性质：\n      代码写错选程序功能/逻辑缺陷\n      平台改版选平台与三方黑盒适配"), "{block}");
        assert!(!block.contains("- RPA平台：") && !block.contains("不该出现"), "{block}");
        rpa.record.meegle = false;
        projects.insert("rpa".to_string(), rpa);
        assert!(!projects_block(&group(&["rpa"]), &projects).contains("工单字段填写说明"));
    }

    #[test]
    fn projects_block_all_projects_puts_preferred_first_with_hint() {
        let mut projects = BTreeMap::new();
        projects.insert("demo".to_string(), project("示例服务", &["demo_config"]));
        projects.insert("rpa".to_string(), project("自动化", &["demo_worker"]));
        projects.insert("web".to_string(), project("官网", &[]));
        let mut g = group(&["rpa", "gone"]);
        g.all_projects = true;
        let block = projects_block(&g, &projects);
        assert!(block.starts_with(AUTO_LOCATE_HINT), "开了全部项目时先写定位说明");
        let rpa = block.find("- `rpa`【本群常用】：自动化").expect("常用项目带标记");
        let demo = block.find("- `demo`：示例服务").expect("其余项目也列出来，不带标记");
        let web = block.find("- `web`：官网").unwrap();
        assert!(rpa < demo && demo < web, "常用项目在前，其余按名称");
        assert!(!block.contains("gone"), "配置里已删除的项目跳过");
    }

    #[test]
    fn projects_block_empty_scope_says_so() {
        let block = projects_block(&group(&[]), &BTreeMap::new());
        assert!(block.contains("还没有可查的项目"));
    }

    #[test]
    fn record_desc_lists_selected_methods() {
        let mut p = Project::new("git@gitee.com:team/demo.git", "release/*", "AGENTS.md", "x", vec![]);
        assert_eq!(record_desc(&p), "建 issue（Gitee · team/demo） + 写飞书文档");
        p.record.feishu_doc = false;
        assert_eq!(record_desc(&p), "建 issue（Gitee · team/demo）");
        p.record.issue = false;
        assert_eq!(record_desc(&p), "不记录");
        p.record.meegle = true;
        assert!(record_desc(&p).contains("还没选空间"));
        p.meegle = Some(crate::store::config::MeegleTarget {
            project_key: "pk".into(),
            space_name: "AI 客服".into(),
            work_item_type: "issue".into(),
            work_item_type_name: "缺陷".into(),
            ..Default::default()
        });
        assert_eq!(record_desc(&p), "建飞书项目工单（AI 客服 · 缺陷）");
        p.meegle.as_mut().unwrap().ai_fields = vec![crate::store::config::MeegleAiField {
            field_key: "priority".into(),
            field_name: "优先级".into(),
            options: vec![
                crate::store::config::MeegleOption { id: "0".into(), name: "P0".into() },
                crate::store::config::MeegleOption { id: "1".into(), name: "P1".into() },
            ],
            ..Default::default()
        }];
        let desc = record_desc(&p);
        assert!(desc.starts_with("建飞书项目工单（AI 客服 · 缺陷；建单时按问题判断：优先级（P0/P1）；优先级规则：P0："), "{desc}");
        assert!(!desc.contains('\n'), "规则压成一行");
        // 关联工作项字段：没有下拉选项，也不能当文字填，提示先 --plan 看可选名称
        p.meegle.as_mut().unwrap().ai_fields.push(crate::store::config::MeegleAiField {
            field_key: "field_3d90a0".into(),
            field_name: "工单发现版本".into(),
            field_type: "work_item_related_select".into(),
            ..Default::default()
        });
        assert!(record_desc(&p).contains("工单发现版本（关联工作项，先 --plan 看可选名称再填）"));
        assert!(is_related_field("workitem_related_multi_select") && !is_related_field("select"));
        p.meegle.as_mut().unwrap().ai_fields.last_mut().unwrap().optional = true;
        assert!(record_desc(&p).contains("工单发现版本[选填]（关联工作项"));
        // 自动选最小版本：不让 AI 判断，只告诉它会自动填；标题格式写明由脚本生成
        {
            let m = p.meegle.as_mut().unwrap();
            let f = m.ai_fields.last_mut().unwrap();
            f.optional = false;
            f.pick = "min".into();
            m.title_format = "【用户反馈缺陷】【{工单发现版本}】【{平台}】{标题}".into();
        }
        let desc = record_desc(&p);
        assert!(!desc.contains("工单发现版本（关联工作项"), "{desc}");
        assert!(desc.contains("自动填、不用传：工单发现版本（最小版本）"), "{desc}");
        assert!(desc.contains("工单标题会按「【用户反馈缺陷】【{工单发现版本}】【{平台}】{标题}」自动生成"), "{desc}");
        p.meegle.as_mut().unwrap().title_format.clear();
        p.meegle.as_mut().unwrap().ai_fields.pop();
        {
            let m = p.meegle.as_mut().unwrap();
            m.priority_rule = "P0：全挂\nP1：部分挂".into();
            m.assignee = Some(crate::store::config::MeegleUser { user_key: "u1".into(), name: "张三".into() });
            m.assignees = vec![
                crate::store::config::MeegleUser { user_key: "u1".into(), name: "张三".into() },
                crate::store::config::MeegleUser { user_key: "u2".into(), name: "李四".into() },
            ];
        }
        assert!(record_desc(&p).ends_with("优先级规则：P0：全挂 P1：部分挂；候选处理人：张三（默认）、李四；都派给默认处理人）"), "{}", record_desc(&p));
        p.meegle.as_mut().unwrap().assign_rule = "前端给张三\nRPA 给李四".into();
        assert!(record_desc(&p).ends_with("分派规则：前端给张三 RPA 给李四）"), "{}", record_desc(&p));
        p.meegle.as_mut().unwrap().assign_rule = String::new();
        p.record.meegle = false;
        p.record.feishu_task = true;
        p.feishu_task = Some(crate::store::config::FeishuTaskTarget { assignee_name: "张三".into(), ..Default::default() });
        assert_eq!(record_desc(&p), "建飞书任务（负责人 张三）");
        p.record_rule = Some("调研类建飞书任务\nbug 建 issue".into());
        assert_eq!(record_desc(&p), "建飞书任务（负责人 张三）；记录规则：调研类建飞书任务 bug 建 issue");
        p.record.feishu_task = false;
        assert_eq!(record_desc(&p), "不记录", "没勾任何方式时规则不生效");
        p.record_rule = None;
        let mut q = Project::new("git@x:a/b.git", "release/*", "AGENTS.md", "x", vec![]);
        q.record.issue = true;
        assert!(record_desc(&q).contains("无法建"));
    }

    #[test]
    fn record_desc_bitable_lists_ai_columns() {
        use crate::store::config::{BitableColumn, BitableTarget, BitableUser};
        let mut p = Project::new("git@x:a/b.git", "release/*", "AGENTS.md", "x", vec![]);
        p.record = crate::store::config::RecordOpts { issue: false, feishu_doc: false, meegle: false, feishu_task: false, bitable: true };
        assert_eq!(record_desc(&p), "写飞书多维表格（但还没配字段，无法写）");
        p.bitable = Some(BitableTarget {
            table_name: "缺陷记录".into(),
            columns: vec![
                BitableColumn { field_name: "标题".into(), source: "report.title".into(), ..Default::default() },
                BitableColumn { field_name: "优先级".into(), source: "ai".into(), options: vec!["P0".into(), "P1".into()], hint: "按影响面".into(), ..Default::default() },
                BitableColumn {
                    field_name: "处理人".into(),
                    source: "ai".into(),
                    users: vec![BitableUser { open_id: "ou_1".into(), name: "张三".into() }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert_eq!(record_desc(&p), "写飞书多维表格（缺陷记录；写入时按问题判断：优先级（P0/P1）[按影响面]、处理人（候选：张三））");
        p.bitable.as_mut().unwrap().columns[1].source = "meegle.field:优先级".into();
        assert_eq!(record_desc(&p), "写飞书多维表格（缺陷记录；写入时按问题判断：处理人（候选：张三）；优先级 同飞书项目工单（不用判断，先建工单再写表））");
    }

    #[test]
    fn empty_dbs_and_unknown_project() {
        let mut projects = BTreeMap::new();
        projects.insert("demo".to_string(), project("示例服务", &[]));
        let g = group(&["demo", "ghost"]);
        assert!(projects_block(&g, &projects).contains("数据源：无"));
        assert!(!projects_block(&g, &projects).contains("ghost"));
    }
}
