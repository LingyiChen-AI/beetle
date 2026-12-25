//! 飞书项目（meegle CLI）：项目页「建飞书项目工单」的配置来源。
//!
//! 用户在环境检测 / 项目页登录 meegle 后，这里用 CLI 拉空间、工单类型、建单必填字段（含下拉选项）、角色和人员，
//! 让用户选好存进项目配置（`Project.meegle`）。真正建单在机器人技能 `issue-record/scripts/create_work_item.py`。
//!
//! Windows 上 `meegle` 是 npm 的 `.cmd` 壳，带中文 / JSON 的参数经它转发不可靠，所以和 lark-cli 一样
//! 直接 `node <包>/bin/meegle.js` 调用；其它平台直接运行 `meegle`。

use crate::platform::{locate, proc};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
/// 默认处理人放进哪个角色：按角色名猜（缺陷处理 / 解决 / 经办 / 开发），用户可改。
const ASSIGNEE_ROLE_HINTS: [&str; 5] = ["缺陷处理", "解决", "经办", "开发", "处理"];

/// `meegle` 可执行文件（或 `.cmd` 壳）所在目录推出 `meegle.js`：`<npm 全局目录>/node_modules/@lark-project/meegle/bin/meegle.js`。
pub fn script_path(bin: &Path) -> PathBuf {
    bin.parent()
        .unwrap_or(Path::new("."))
        .join("node_modules")
        .join("@lark-project")
        .join("meegle")
        .join("bin")
        .join("meegle.js")
}

fn command() -> Result<Command, String> {
    let bin = locate::find("meegle").ok_or("没有找到飞书项目 CLI（meegle），请先在「环境检测」里安装")?;
    command_for(&bin)
}

/// 调用 meegle 的唯一方式（项目页、环境检测、建单都走这里）：Windows 上绕过 `meegle.cmd` 批处理外壳，
/// 直接用 node 跑入口脚本——经 `.cmd` 调用时进程退出了管道也不关，会一直等到超时。
pub fn command_for(bin: &std::path::Path) -> Result<Command, String> {
    let script = script_path(bin);
    if cfg!(windows) && script.is_file() {
        let node = locate::find("node").ok_or("没有找到 Node.js")?;
        let mut c = Command::new(node);
        c.arg(script);
        Ok(c)
    } else {
        Ok(Command::new(bin))
    }
}

/// 从 CLI 输出里取 JSON（前面可能有更新提示之类的文字）。
pub fn parse_output(out: &str) -> Option<Value> {
    let i = out.find(['{', '['])?;
    serde_json::from_str(out[i..].trim()).ok()
}

/// 错误输出 → 给用户看的一句话；看起来是没登录就直接提示去登录。
pub fn error_text(code: i32, stdout: &str, stderr: &str) -> String {
    let raw = if stderr.trim().is_empty() { stdout } else { stderr };
    let low = raw.to_lowercase();
    if low.contains("not logged") || low.contains("unauthenticated") || low.contains("auth login") || low.contains("token expired") {
        return "飞书项目 CLI 未登录或登录已过期，请先登录".to_string();
    }
    let msg: String = raw.trim().chars().take(300).collect();
    if msg.is_empty() { format!("飞书项目 CLI 执行失败（退出码 {code}）") } else { format!("飞书项目 CLI 执行失败：{msg}") }
}

fn run_json(args: &[&str]) -> Result<Value, String> {
    let mut cmd = command()?;
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = proc::spawn_hidden(&mut cmd).map_err(|e| format!("无法运行飞书项目 CLI：{e}"))?;
    let out = proc::wait_output_timeout(child, TIMEOUT)?;
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let code = out.status.code().unwrap_or(-1);
    if code != 0 {
        return Err(error_text(code, &stdout, &stderr));
    }
    parse_output(&stdout).ok_or_else(|| error_text(code, &stdout, &stderr))
}

// ───────────────────────── 返回给界面的结构 ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeegleStatus {
    pub installed: bool,
    pub logged_in: bool,
    /// 登录的域名，如 project.feishu.cn
    pub host: Option<String>,
    /// 当前登录用户（姓名）
    pub user: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Space {
    pub project_key: String,
    pub simple_name: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkItemType {
    pub type_key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Opt {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormField {
    pub field_key: String,
    pub field_name: String,
    pub field_type: String,
    /// 下拉选项；空 = 文本类字段，用户直接填
    pub options: Vec<Opt>,
    /// 空间配置的默认选项 id
    pub default: Option<String>,
    /// 建单时自动填、不用选的说明（如「名称」取 bug 标题）；Some 时界面只展示不让选
    pub auto: Option<String>,
    /// 关联工作项字段（如「工单发现版本」）关联到的空间 + 类型；可选的工作项用 `meegle_related` 现查
    pub related: Vec<RelRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelRef {
    pub project_key: String,
    pub work_item_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Role {
    pub role_id: String,
    pub role_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeegleForm {
    /// 建单必填字段
    pub fields: Vec<FormField>,
    /// 非必填、可以手动加进来配置的字段（下拉 / 单选 / 文字 / 数字 / 关联工作项）
    pub optional: Vec<FormField>,
    pub roles: Vec<Role>,
    /// 猜的「处理人」角色 id
    pub suggested_role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeegleUserHit {
    pub user_key: String,
    pub name: String,
    pub email: String,
}

// ───────────────────────── 解析（纯函数，单测覆盖） ─────────────────────────

fn s(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(x) => x.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn list<'a>(v: &'a Value, keys: &[&str]) -> Vec<&'a Value> {
    if let Some(a) = v.as_array() {
        return a.iter().collect();
    }
    keys.iter().find_map(|k| v[*k].as_array()).map(|a| a.iter().collect()).unwrap_or_default()
}

pub fn parse_status(v: &Value) -> (bool, Option<String>) {
    let host = v["host"].as_str().filter(|h| !h.is_empty()).map(String::from);
    (v["authenticated"].as_bool().unwrap_or(false), host)
}

pub fn parse_spaces(v: &Value) -> Vec<Space> {
    list(v, &["projects", "list"])
        .into_iter()
        .map(|p| Space { project_key: s(p, "project_key"), simple_name: s(p, "simple_name"), name: s(p, "name") })
        .filter(|p| !p.project_key.is_empty())
        .collect()
}

/// 工单类型：去掉停用的（is_disable = 1）和图表这类不能建单的。
pub fn parse_types(v: &Value) -> Vec<WorkItemType> {
    list(v, &["list"])
        .into_iter()
        .filter(|t| t["is_disable"].as_i64() != Some(1))
        .map(|t| WorkItemType { type_key: s(t, "type_key"), name: s(t, "name") })
        .filter(|t| !t.type_key.is_empty() && t.type_key != "chart")
        .collect()
}

/// 默认值是 base64 的 `{"label","value"}`，取 value（选项 id）。
pub fn decode_default(v: &Value) -> Option<String> {
    use base64::Engine;
    let raw = v["value"].as_str().filter(|x| !x.is_empty())?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
    let j: Value = serde_json::from_slice(&bytes).ok()?;
    match &j["value"] {
        Value::String(x) if !x.is_empty() => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn auto_note(key: &str, ty: &str) -> Option<String> {
    match key {
        "name" => Some("自动填：bug 标题".into()),
        "description" => Some("自动填：bug 分析报告".into()),
        _ if ty == "user" || ty == "multi_user" => Some("自动填：当前登录的飞书项目用户".into()),
        _ => None,
    }
}

/// `meta-create-fields`（必填字段）+ `meta-fields`（选项）+ `meta-roles` → 表单。
/// 字段类型统一成下划线写法：`meta-fields` 返回 `multi-select`，`meta-create-fields` 返回 `multi_select`。
pub fn norm_type(ty: &str) -> String {
    ty.replace('-', "_")
}

/// 能手动加进来配置的类型：下拉、单选、树形（级联）选择、文字、数字、关联工作项；人员、日期、附件、系统字段等不行。
fn addable(key: &str, ty: &str) -> bool {
    const SYSTEM: [&str; 8] = ["name", "description", "template", "work_item_type_key", "current_status_operator_role", "work_item_id", "auto_number", "template_version"];
    if SYSTEM.contains(&key) {
        return false;
    }
    matches!(ty, "select" | "multi_select" | "radio" | "tree_select" | "tree_multi_select" | "text" | "multi_text" | "number")
        || crate::templates::is_related_field(ty)
}

/// 要从选项里选的类型（没有任何选项时加进来也填不了）。
fn is_choice(ty: &str) -> bool {
    matches!(ty, "select" | "multi_select" | "radio" | "tree_select" | "tree_multi_select")
}

/// 树形（级联）选项展开时父子之间的分隔，前端按它分组显示（`TREE_SEP`），建单脚本按它匹配末级名字。
pub const TREE_SEP: &str = " › ";

/// 选项列表。树形选项（带 `children`）展开成末级叶子，名字写成「父级 › 子级」，id 是叶子的 option_id
/// （飞书项目要求级联字段选到末级）。停用的选项（含停用的父级下的整枝）不要。
fn options_of(meta: Option<&&Value>) -> Vec<Opt> {
    fn walk(nodes: Vec<&Value>, prefix: &str, out: &mut Vec<Opt>) {
        for o in nodes {
            if o["disabled"].as_bool().unwrap_or(false) {
                continue;
            }
            let name = s(o, "option_name");
            let full = if prefix.is_empty() { name.clone() } else { format!("{prefix}{TREE_SEP}{name}") };
            let children = list(&o["children"], &[]);
            if children.is_empty() {
                let id = s(o, "option_id");
                if !id.is_empty() {
                    out.push(Opt { id, name: full });
                }
            } else {
                walk(children, &full, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(meta.map(|f| list(f, &["option"])).unwrap_or_default(), "", &mut out);
    out
}

fn related_of(meta: Option<&&Value>, pk: &str) -> Vec<RelRef> {
    meta.map(|f| list(&f["related_work_item_info"], &[]))
        .unwrap_or_default()
        .into_iter()
        .map(|r| RelRef { project_key: Some(s(r, "project_key")).filter(|x| !x.is_empty()).unwrap_or_else(|| pk.to_string()), work_item_type: s(r, "work_item_type") })
        .filter(|r| !r.work_item_type.is_empty())
        .collect()
}

/// `meta-create-fields`（必填字段）+ `meta-fields`（全部字段和选项）+ `meta-roles` → 表单。
/// `pk` 是当前空间，关联工作项没写空间时用它。
pub fn build_form(required: &Value, fields: &Value, roles: &Value, pk: &str) -> MeegleForm {
    let all = list(fields, &["list", "fields"]);
    let form_fields: Vec<FormField> = list(required, &["FieldConfList", "list"])
        .into_iter()
        .map(|rf| {
            let key = s(rf, "field_key");
            let ty = norm_type(&s(rf, "field_type_key"));
            let meta = all.iter().find(|f| f["field_key"].as_str() == Some(key.as_str()));
            FormField {
                auto: auto_note(&key, &ty),
                default: decode_default(&rf["default_value"]),
                field_name: s(rf, "field_name"),
                field_type: if ty.is_empty() { meta.map(|f| norm_type(&s(f, "field_type"))).unwrap_or_default() } else { ty },
                options: options_of(meta),
                related: related_of(meta, pk),
                field_key: key,
            }
        })
        .filter(|f| !f.field_key.is_empty())
        .collect();
    let optional = all
        .iter()
        .filter_map(|f| {
            let key = s(f, "field_key");
            let ty = norm_type(&s(f, "field_type"));
            if key.is_empty() || !addable(&key, &ty) || form_fields.iter().any(|x| x.field_key == key) {
                return None;
            }
            let related = related_of(Some(f), pk);
            if crate::templates::is_related_field(&ty) && related.is_empty() {
                return None;
            }
            let options = options_of(Some(f));
            if is_choice(&ty) && options.is_empty() {
                return None; // 飞书项目里没给任何选项（如选项由别处动态生成），加进来 AI 也填不了
            }
            Some(FormField { field_name: s(f, "field_name"), options, default: None, auto: None, related, field_type: ty, field_key: key })
        })
        .collect();
    let roles: Vec<Role> = list(roles, &["list"])
        .into_iter()
        .map(|r| Role { role_id: s(r, "role_id"), role_name: s(r, "role_name") })
        .filter(|r| !r.role_id.is_empty())
        .collect();
    let suggested_role = ASSIGNEE_ROLE_HINTS
        .iter()
        .find_map(|h| roles.iter().find(|r| r.role_name.contains(h)))
        .map(|r| r.role_id.clone());
    MeegleForm { fields: form_fields, optional, roles, suggested_role }
}

/// 名称里的数字依次比（2.4.10 > 2.4.9），数字一样按 id。
fn version_key(o: &Opt) -> (Vec<u64>, u64) {
    let nums = o.name.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
    (nums, o.id.parse().unwrap_or(0))
}

/// MQL 查出来的关联工作项 → 选项（id = 工作项 id），按版本号从新到旧。
/// 关联工作项（版本）的状态是否已结束：和建单脚本 bp_meegle._closed 保持一致。
fn closed_status(s: &Value) -> bool {
    let key = s["key"].as_str().unwrap_or_default().trim().to_lowercase();
    let label = s["label"].as_str().unwrap_or_default().trim();
    matches!(key.as_str(), "finished" | "closed" | "done" | "terminated" | "archived")
        || matches!(label, "已结束" | "已关闭" | "已完成" | "已终止" | "已归档")
}

/// 可选的关联工作项：去掉已结束的（全部已结束时保留全部），按版本号从新到旧。
pub fn parse_related(v: &Value) -> Vec<Opt> {
    let mut all: Vec<(Opt, bool)> = Vec::new();
    if let Some(groups) = v["data"].as_object() {
        for rows in groups.values() {
            for row in rows.as_array().into_iter().flatten() {
                let (mut id, mut name, mut closed) = (String::new(), String::new(), false);
                for f in row["moql_field_list"].as_array().into_iter().flatten() {
                    match f["key"].as_str() {
                        Some("work_item_id") => id = f["value"]["long_value"].as_i64().map(|x| x.to_string()).or_else(|| f["value"]["long_value"].as_str().map(String::from)).unwrap_or_default(),
                        Some("name") => name = f["value"]["string_value"].as_str().unwrap_or_default().to_string(),
                        Some("work_item_status") => closed = f["value"]["key_label_value_list"].as_array().into_iter().flatten().any(closed_status),
                        _ => {}
                    }
                }
                if !id.is_empty() && !name.is_empty() && !all.iter().any(|(o, _)| o.id == id) {
                    all.push((Opt { id, name }, closed));
                }
            }
        }
    }
    let any_open = all.iter().any(|(_, c)| !c);
    let mut out: Vec<Opt> = all.into_iter().filter(|(_, c)| !any_open || !c).map(|(o, _)| o).collect();
    out.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    out
}

pub fn parse_users(v: &Value) -> Vec<MeegleUserHit> {
    list(v, &["list", "users", "data"])
        .into_iter()
        .map(|u| {
            let name = Some(s(u, "name_cn")).filter(|x| !x.is_empty()).unwrap_or_else(|| s(u, "name"));
            MeegleUserHit { user_key: s(u, "user_key"), name, email: s(u, "email") }
        })
        .filter(|u| !u.user_key.is_empty())
        .collect()
}

// ───────────────────────── 命令 ─────────────────────────

fn status_now() -> MeegleStatus {
    let mut st = MeegleStatus { installed: locate::find("meegle").is_some(), logged_in: false, host: None, user: None, error: None };
    if !st.installed {
        st.error = Some("没有找到飞书项目 CLI（meegle）".into());
        return st;
    }
    match run_json(&["auth", "status"]) {
        Ok(v) => {
            let (ok, host) = parse_status(&v);
            st.logged_in = ok;
            st.host = host;
        }
        Err(e) => st.error = Some(e),
    }
    if st.logged_in {
        match run_json(&["user", "me"]) {
            Ok(u) => st.user = Some(s(&u, "name_cn")).filter(|x| !x.is_empty()),
            Err(e) => st.error = Some(e),
        }
    } else if st.error.is_none() {
        st.error = Some("还没有登录飞书项目 CLI".into());
    }
    st
}

#[tauri::command]
pub async fn meegle_status() -> Result<MeegleStatus, String> {
    crate::commands::blocking(|| Ok(status_now())).await
}

#[tauri::command]
pub async fn meegle_spaces() -> Result<Vec<Space>, String> {
    crate::commands::blocking(|| Ok(parse_spaces(&run_json(&["project", "search"])?))).await
}

#[tauri::command]
pub async fn meegle_types(project_key: String) -> Result<Vec<WorkItemType>, String> {
    crate::commands::blocking(move || Ok(parse_types(&run_json(&["workitem", "meta-types", "--project-key", &project_key])?))).await
}

#[tauri::command]
pub async fn meegle_form(project_key: String, work_item_type: String) -> Result<MeegleForm, String> {
    crate::commands::blocking(move || {
        let base = ["--project-key", project_key.as_str(), "--work-item-type", work_item_type.as_str()];
        let with = |cmd: &str, extra: &[&str]| {
            let mut a = vec!["workitem", cmd];
            a.extend_from_slice(&base);
            a.extend_from_slice(extra);
            run_json(&a)
        };
        let required = with("meta-create-fields", &[])?;
        let fields = with("meta-fields", &["--auto-paginate"])?;
        let roles = with("meta-roles", &[])?;
        Ok(build_form(&required, &fields, &roles, &project_key))
    })
    .await
}

/// 关联工作项字段当前能选的工作项（如版本列表），按版本号从新到旧；每次建单脚本也会现查，这里只给界面选。
#[tauri::command]
pub async fn meegle_related(project_key: String, work_item_type: String) -> Result<Vec<Opt>, String> {
    crate::commands::blocking(move || {
        let ok = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ok(&project_key) || !ok(&work_item_type) {
            return Err("关联工作项的空间或类型不对".into());
        }
        // 带上状态，已结束的版本飞书界面里选不到，这里也不列；没有状态字段的类型退回只查名称
        let with_status = format!("SELECT `工作项id`, `名称`, `状态` FROM `{project_key}`.`{work_item_type}` LIMIT 200");
        let plain = format!("SELECT `工作项id`, `名称` FROM `{project_key}`.`{work_item_type}` LIMIT 200");
        let v = run_json(&["workitem", "query", "--project-key", &project_key, "--mql", &with_status])
            .or_else(|_| run_json(&["workitem", "query", "--project-key", &project_key, "--mql", &plain]))?;
        Ok(parse_related(&v))
    })
    .await
}

/// 按姓名 / 邮箱找飞书项目用户（选默认处理人）。
#[tauri::command]
pub async fn meegle_users(query: String) -> Result<Vec<MeegleUserHit>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(vec![]);
    }
    crate::commands::blocking(move || Ok(parse_users(&run_json(&["user", "search", "--user-keys", &q])?))).await
}

// ───────────────────────── 飞书任务（lark-cli）的配置来源 ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tasklist {
    pub guid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LarkUserHit {
    pub open_id: String,
    pub name: String,
    pub department: String,
    /// 企业邮箱（没有时为个人邮箱 / 空）；私聊白名单按它换出机器人应用下的用户 ID
    pub email: String,
}

#[tauri::command]
pub async fn lark_tasklists() -> Result<Vec<Tasklist>, String> {
    crate::commands::blocking(|| {
        let cli = crate::feishu::lark_cli::LarkCli::detect()?;
        Ok(cli.tasklists()?.into_iter().map(|(guid, name)| Tasklist { guid, name }).collect())
    })
    .await
}

#[tauri::command]
pub async fn lark_users(query: String) -> Result<Vec<LarkUserHit>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(vec![]);
    }
    crate::commands::blocking(move || {
        let cli = crate::feishu::lark_cli::LarkCli::detect()?;
        Ok(cli
            .search_users(&q)?
            .into_iter()
            .map(|(open_id, name, department, email)| LarkUserHit { open_id, name, department, email })
            .collect())
    })
    .await
}

/// 建单查重用的本机未关闭工单清单（技能脚本 bp_meegle.py 的 `Ledger` 写）。查重范围相同的项目共用一份，
/// `<meegle-index>/projects.json` 记「项目名 → 清单文件名」；还没记过的项目返回 None。
pub fn ledger_path_in(dir: &Path, project: &str) -> Option<PathBuf> {
    let map: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("projects.json")).ok()?).ok()?;
    let name = map.get(project)?.as_str()?;
    // 只认本目录下的普通文件名，防止配置被改成别的路径
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))).then(|| dir.join(name))
}

pub fn ledger_path(project: &str) -> Option<PathBuf> {
    ledger_path_in(&crate::workspace::meegle_index_dir(), project)
}

#[derive(Debug, Serialize, PartialEq)]
pub struct LedgerItem {
    pub id: String,
    pub name: String,
    /// 机器人建单 / 追加时记下的根因位置（文件:行号）
    #[serde(rename = "where")]
    pub where_: Vec<String>,
    /// 最近一次建单或追加评论的时间
    pub seen: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct LedgerView {
    pub path: String,
    pub exists: bool,
    /// 上次联网同步的时间（秒级时间戳），没同步过为 None
    pub synced_at: Option<f64>,
    /// 查重范围说明，如「缺陷类型=用户反馈缺陷、业务线=FreeClaw」
    pub scope: String,
    /// 共用这份清单的项目（同一个产品拆成几个仓库登记时会有多个）
    pub projects: Vec<String>,
    pub items: Vec<LedgerItem>,
}

pub fn parse_ledger(path: &Path) -> LedgerView {
    let v: Option<Value> = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let v = v.unwrap_or(Value::Null);
    let items = v["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|i| {
                    let id = match &i["id"] {
                        Value::String(x) => x.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => return None,
                    };
                    Some(LedgerItem {
                        id,
                        name: s(i, "name"),
                        where_: i["where"].as_array().map(|w| w.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                        seen: i["seen"].as_str().map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    LedgerView {
        path: path.to_string_lossy().into_owned(),
        exists: path.is_file(),
        synced_at: v["synced_at"].as_f64().filter(|t| *t > 0.0),
        scope: s(&v, "scope"),
        projects: v["projects"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        items,
    }
}

/// 项目页「查重清单」：读本机清单。还没建过单 / 没查过重时 `exists` 为 false、列表为空。
#[tauri::command]
pub async fn meegle_ledger(project: String) -> Result<LedgerView, String> {
    crate::commands::blocking(move || {
        Ok(match ledger_path(&project) {
            Some(p) => parse_ledger(&p),
            None => LedgerView { path: String::new(), exists: false, synced_at: None, scope: String::new(), projects: vec![], items: vec![] },
        })
    })
    .await
}

/// 用系统默认程序打开清单文件。
#[tauri::command]
pub async fn open_meegle_ledger(app: tauri::AppHandle, project: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = ledger_path(&project).filter(|p| p.is_file());
    let Some(path) = path else {
        return Err("这个项目还没有查重清单：机器人第一次给它建飞书项目工单时会自动生成".into());
    };
    app.opener().open_path(path.to_string_lossy(), None::<&str>).map_err(|e| format!("打开清单文件失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ledger_path_from_project_map() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(ledger_path_in(dir.path(), "woadmin"), None, "还没有 projects.json");
        std::fs::write(dir.path().join("projects.json"), r#"{"woadmin":"pk__issue__ab12.json","wobackend":"pk__issue__ab12.json","bad":"../x.json"}"#).unwrap();
        assert_eq!(ledger_path_in(dir.path(), "woadmin"), Some(dir.path().join("pk__issue__ab12.json")));
        assert_eq!(ledger_path_in(dir.path(), "wobackend"), ledger_path_in(dir.path(), "woadmin"));
        assert_eq!(ledger_path_in(dir.path(), "bad"), None, "不认带路径的文件名");
        assert_eq!(ledger_path_in(dir.path(), "nope"), None);
    }

    #[test]
    fn parse_ledger_reads_items_and_tolerates_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("demo.json");
        let v = parse_ledger(&p);
        assert!(!v.exists && v.items.is_empty() && v.synced_at.is_none());
        std::fs::write(
            &p,
            r#"{"scope":"业务线=FreeClaw","projects":["woadmin","wobackend"],"synced_at":1764812345.5,"items":[{"id":"7200","name":"翻页漏单","where":["a.py:1"],"seen":"2026-12-04 10:00"},{"id":7300,"name":"别人建的"},{"name":"没 id"}]}"#,
        )
        .unwrap();
        let v = parse_ledger(&p);
        assert!(v.exists);
        assert_eq!((v.scope.as_str(), v.synced_at), ("业务线=FreeClaw", Some(1764812345.5)));
        assert_eq!(v.projects, ["woadmin", "wobackend"]);
        assert_eq!(v.items.len(), 2);
        assert_eq!(v.items[0], LedgerItem { id: "7200".into(), name: "翻页漏单".into(), where_: vec!["a.py:1".into()], seen: Some("2026-12-04 10:00".into()) });
        assert_eq!((v.items[1].id.as_str(), v.items[1].seen.as_deref()), ("7300", None));
    }

    #[test]
    fn script_path_next_to_npm_shim() {
        let p = script_path(Path::new("/npm/meegle.cmd"));
        assert!(p.ends_with("node_modules/@lark-project/meegle/bin/meegle.js"), "{}", p.display());
    }

    #[test]
    fn parse_output_skips_leading_text() {
        assert_eq!(parse_output("有新版本\n{\"a\":1}\n"), Some(json!({"a": 1})));
        assert_eq!(parse_output("[1]"), Some(json!([1])));
        assert_eq!(parse_output("nothing"), None);
    }

    #[test]
    fn login_errors_are_friendly() {
        assert_eq!(error_text(1, "", "Error: not logged in, run meegle auth login"), "飞书项目 CLI 未登录或登录已过期，请先登录");
        assert!(error_text(2, "", "boom").contains("boom"));
        assert!(error_text(3, "", " ").contains("退出码 3"));
    }

    #[test]
    fn parses_status_spaces_types_users() {
        assert_eq!(parse_status(&json!({"authenticated": true, "host": "project.feishu.cn"})), (true, Some("project.feishu.cn".into())));
        assert_eq!(parse_status(&json!({})), (false, None));
        let sp = parse_spaces(&json!({"projects": [{"name": "AI 客服", "project_key": "pk1", "simple_name": "bot"}, {"name": "无 key"}]}));
        assert_eq!(sp, vec![Space { project_key: "pk1".into(), simple_name: "bot".into(), name: "AI 客服".into() }]);
        let ty = parse_types(&json!({"list": [
            {"type_key": "story", "name": "需求", "is_disable": 2},
            {"type_key": "issue", "name": "缺陷", "is_disable": 2},
            {"type_key": "chart", "name": "图表", "is_disable": 2},
            {"type_key": "old", "name": "停用", "is_disable": 1}
        ]}));
        assert_eq!(ty.iter().map(|t| t.type_key.as_str()).collect::<Vec<_>>(), ["story", "issue"]);
        let us = parse_users(&json!([{"user_key": "u1", "name_cn": "李四", "email": ""}, {"name_cn": "无 key"}]));
        assert_eq!(us, vec![MeegleUserHit { user_key: "u1".into(), name: "李四".into(), email: String::new() }]);
    }

    #[test]
    fn form_merges_required_fields_options_and_roles() {
        // P3 的默认值：base64({"label":"P3","value":"drr8b74tf"})
        let required = json!({"FieldConfList": [
            {"field_key": "name", "field_name": "名称", "field_type_key": "text"},
            {"field_key": "description", "field_name": "缺陷描述", "field_type_key": "multi_text"},
            {"field_key": "priority", "field_name": "优先级", "field_type_key": "select",
             "default_value": {"value": "eyJsYWJlbCI6IlAzIiwidmFsdWUiOiJkcnI4Yjc0dGYifQ=="}},
            {"field_key": "issue_reporter", "field_name": "报告人", "field_type_key": "multi_user"},
            {"field_key": "bug_classification", "field_name": "涉及端", "field_type_key": "select"}
        ]});
        let fields = json!({"list": [
            {"field_key": "priority", "option": [{"option_id": "0", "option_name": "P0"}, {"option_id": "drr8b74tf", "option_name": "P3"}]},
            {"field_key": "bug_classification", "option": [{"option_id": "c1", "option_name": "客户端"}, {"option_id": "x", "option_name": "停用", "disabled": true}]},
            {"field_key": "severity", "field_name": "严重程度", "field_type": "select", "option": [{"option_id": "s1", "option_name": "致命"}]},
            {"field_key": "tags", "field_name": "标签", "field_type": "multi-select"},
            {"field_key": "nature", "field_name": "缺陷性质", "field_type": "tree-select", "option": [
                {"option_id": "p1", "option_name": "程序缺陷", "children": [
                    {"option_id": "c1a", "option_name": "逻辑错误"}, {"option_id": "c1b", "option_name": "停用的", "disabled": true}]},
                {"option_id": "p2", "option_name": "停用的父级", "disabled": true, "children": [{"option_id": "c2a", "option_name": "不要"}]},
                {"option_id": "leaf", "option_name": "非有效缺陷"}]},
            {"field_key": "watchers", "field_name": "关注人", "field_type": "multi-user"},
            {"field_key": "work_item_type_key", "field_name": "工作项类型", "field_type": "select"},
            {"field_key": "discovery_version", "field_name": "发现版本", "field_type": "workitem_related_multi_select",
             "related_work_item_info": [{"work_item_type": "version"}]},
            {"field_key": "broken", "field_name": "没关联", "field_type": "workitem_related_select"}
        ]});
        let roles = json!({"list": [{"role_id": "reporter", "role_name": "报告人"}, {"role_id": "r5", "role_name": "缺陷开发解决人员"}]});
        let f = build_form(&required, &fields, &roles, "pk1");
        let by = |k: &str| f.fields.iter().find(|x| x.field_key == k).unwrap();
        assert_eq!(by("name").auto.as_deref(), Some("自动填：bug 标题"));
        assert!(by("issue_reporter").auto.is_some());
        assert_eq!(by("priority").default.as_deref(), Some("drr8b74tf"));
        assert_eq!(by("priority").options.len(), 2);
        assert!(by("priority").auto.is_none());
        assert_eq!(by("bug_classification").options, vec![Opt { id: "c1".into(), name: "客户端".into() }]);
        assert_eq!(f.suggested_role.as_deref(), Some("r5"));
        assert_eq!(f.roles.len(), 2);
        // 非必填、能配置的字段：类型统一成下划线；人员、系统字段、没关联目标的关联字段、一个选项都没有的选择字段不列
        let opt: Vec<_> = f.optional.iter().map(|x| (x.field_key.as_str(), x.field_type.as_str())).collect();
        assert_eq!(opt, [("severity", "select"), ("nature", "tree_select"), ("discovery_version", "workitem_related_multi_select")]);
        assert_eq!(f.optional[2].related, vec![RelRef { project_key: "pk1".into(), work_item_type: "version".into() }]);
        // 树形选项展开到末级叶子，名字带父级；停用的叶子、停用父级下的整枝都不要
        assert_eq!(
            f.optional[1].options,
            vec![Opt { id: "c1a".into(), name: format!("程序缺陷{TREE_SEP}逻辑错误") }, Opt { id: "leaf".into(), name: "非有效缺陷".into() }]
        );
    }

    #[test]
    fn related_items_sorted_newest_first() {
        let row = |id: i64, name: &str| json!({"moql_field_list": [
            {"key": "work_item_id", "value": {"long_value": id}},
            {"key": "name", "value": {"string_value": name}}
        ]});
        let v = json!({"data": {"1": [row(1, "2.4.9"), row(2, "2.4.10"), row(3, "v2.3")], "2": [row(2, "2.4.10")]}});
        let names: Vec<_> = parse_related(&v).into_iter().map(|o| o.name).collect();
        assert_eq!(names, ["2.4.10", "2.4.9", "v2.3"]);
    }

    #[test]
    fn related_items_skip_finished_versions() {
        let row = |id: i64, name: &str, key: &str, label: &str| json!({"moql_field_list": [
            {"key": "work_item_id", "value": {"long_value": id}},
            {"key": "name", "value": {"string_value": name}},
            {"key": "work_item_status", "value": {"key_label_value_list": [{"key": key, "label": label}]}}
        ]});
        let v = json!({"data": {"1": [
            row(1, "2.4.3", "Not started", "未开始"), row(2, "2.4.2", "Not started", "未开始"),
            row(3, "2.4.1", "Finished", "已结束"), row(4, "2.0", "Finished", "已结束")
        ]}});
        let names: Vec<_> = parse_related(&v).into_iter().map(|o| o.name).collect();
        assert_eq!(names, ["2.4.3", "2.4.2"]);
        // 全部已结束：保留全部，免得没得选
        let v = json!({"data": {"1": [row(3, "2.4.1", "Finished", "已结束"), row(4, "2.0", "Finished", "已结束")]}});
        assert_eq!(parse_related(&v).len(), 2);
    }
}
