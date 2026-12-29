//! 应用配置：`<config_dir>/config.json`。不含任何密钥（密钥见 `secrets`）。

use crate::platform::paths;
use crate::store::datasource::DataSource;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Claude,
    Codex,
    /// Antigravity CLI（命令 `agy`）
    Agy,
    /// DeepSeek Harness（命令 `dsh`）
    Dsh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    Owner,
    All,
}

/// 机器人在群里怎样被触发：`mention` = @ 机器人（默认，旧配置没有这个字段时也是它）；
/// `pr_link` = 群里任何消息带 Gitee / GitHub 的 PR 链接就触发，不用 @；`both` = 两种都行。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    #[default]
    Mention,
    PrLink,
    Both,
}

impl TriggerMode {
    pub fn accepts_mention(self) -> bool {
        matches!(self, TriggerMode::Mention | TriggerMode::Both)
    }

    pub fn accepts_pr_link(self) -> bool {
        matches!(self, TriggerMode::PrLink | TriggerMode::Both)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub chat_id: String,
    pub name: String,
    pub slug: String,
    /// 本群常用项目；开了 `all_projects` 时只是优先参考。
    pub projects: Vec<String>,
    pub doc_url: Option<String>,
    pub trigger: Trigger,
    /// 全部项目都可查，由 AI 按问题自行定位项目（`projects` 排在前面优先考虑）。私聊固定开启。
    #[serde(default)]
    pub all_projects: bool,
    /// 其他机器人在本群发的消息包含任一关键词就触发（不用 @）；空 = 本群不因机器人消息触发。
    /// 只在机器人开了 `accept_bot_messages` 时生效。旧配置没有这个字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_trigger_keywords: Vec<String>,
    /// 只用来发消息：机器人在本群不响应任何消息（@、PR 链接、机器人消息都不理），只作为 `--bot-send` 的目标群。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notify_only: bool,
}

impl Group {
    /// 机器人消息的文字是否命中本群的触发关键词（去掉空白后包含即可；关键词为空不算）。
    pub fn bot_keyword_hit(&self, text: &str) -> bool {
        self.bot_trigger_keywords.iter().map(|k| k.trim()).any(|k| !k.is_empty() && text.contains(k))
    }

    /// 本次运行可见的项目：`(项目名, 项目, 是否本群常用)`。常用项目按勾选顺序在前；
    /// 开了 `all_projects` 时再按名称补上其余项目。配置里已不存在的项目名跳过。
    pub fn scope<'a>(&'a self, all: &'a BTreeMap<String, Project>) -> Vec<(&'a String, &'a Project, bool)> {
        let mut out: Vec<(&String, &Project, bool)> = Vec::new();
        for name in &self.projects {
            if let Some((k, p)) = all.get_key_value(name) {
                if !out.iter().any(|(n, _, _)| *n == k) {
                    out.push((k, p, true));
                }
            }
        }
        if self.all_projects {
            for (k, p) in all {
                if !out.iter().any(|(n, _, _)| *n == k) {
                    out.push((k, p, false));
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bot {
    pub id: String,
    pub name: String,
    pub app_id: String,
    pub engine: Engine,
    pub start_with_client: bool,
    pub timeout_minutes: u32,
    pub concurrency: u32,
    pub template: String,
    pub skills: Vec<String>,
    pub extra_deny: Vec<String>,
    pub auto_onboard: bool,
    pub groups: Vec<Group>,
    /// 触发方式；旧配置没有这个字段 = 只认 @。
    #[serde(default)]
    pub trigger_mode: TriggerMode,
    /// 指定模型（传给引擎的 `--model` / `-m`）；空 = 用引擎自己的默认模型。旧配置没有这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 群里回复用飞书卡片（Card 2.0 Markdown）；默认 false = 普通消息气泡。旧配置没有这个字段。
    #[serde(default)]
    pub reply_card: bool,
    /// 从内置禁止清单里放开的规则（精确匹配 `skills::BUILTIN_DENY` 的项）。分身开了「提交代码」时用；
    /// `extra_deny` 里的规则不受影响。旧配置没有这个字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_override: Vec<String>,
    /// 接收其他机器人在群里发的消息（总开关，默认关）；哪些消息触发看各群的 `bot_trigger_keywords`。
    /// 飞书应用需开通 `im:message.group_msg.include_bot:read`。旧配置没有这个字段。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accept_bot_messages: bool,
    /// 排队 / 开始制作时在群里提示（默认关）：排队时告诉对方前面还有几个，轮到时说一声。出视频这类慢、并发低的机器人打开。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue_notice: bool,
    /// 接收 @ 时附带的图片和视频（默认关）：下载到工作目录给 Agent 当素材，见 `materials`。
    /// 飞书应用需开通 `im:message:readonly`；要收「先发图、再 @」的，还需 `im:message.group_msg`。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accept_media: bool,
    /// 私聊白名单：除了主人，这些人私聊机器人也照常运行（和主人私聊自测一样）。在配置页从「最近被拒的私聊」里添加。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_allow: Vec<P2pUser>,
}

/// 私聊白名单里的一个人。认人优先用 union_id（跨应用一致），没有时用 open_id。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct P2pUser {
    #[serde(default)]
    pub union_id: String,
    #[serde(default)]
    pub open_id: String,
    /// 显示用的名字（取不到时为空）
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub added_at: i64,
}

impl P2pUser {
    pub fn key(&self) -> &str {
        if self.union_id.is_empty() { &self.open_id } else { &self.union_id }
    }

    /// 这条私聊消息的发送人是不是这个人。
    pub fn matches(&self, union_id: Option<&str>, open_id: &str) -> bool {
        match union_id.filter(|u| !u.is_empty()) {
            Some(u) if !self.union_id.is_empty() => self.union_id == u,
            _ => !self.open_id.is_empty() && self.open_id == open_id,
        }
    }
}

/// 新机器人的默认技能列表。
pub const DEFAULT_SKILLS: [&str; 5] = ["chat-context", "code-sync", "db-query", "issue-record", "feishu-doc-record"];

/// 代码审查模板名：选它的机器人最终回复是结构化 JSON，客户端渲染成卡片发到群里。
pub const CODE_REVIEW_TEMPLATE: &str = "code-review";

impl Bot {
    pub fn new_default(id: &str, name: &str, app_id: &str) -> Self {
        Bot {
            id: id.to_string(),
            name: name.to_string(),
            app_id: app_id.to_string(),
            engine: Engine::Claude,
            start_with_client: false,
            timeout_minutes: 30,
            concurrency: 2,
            template: "bug-hunt".to_string(),
            skills: DEFAULT_SKILLS
                .map(String::from)
                .to_vec(),
            extra_deny: Vec::new(),
            auto_onboard: true,
            groups: Vec::new(),
            trigger_mode: TriggerMode::Mention,
            model: None,
            reply_card: false,
            allow_override: Vec::new(),
            accept_bot_messages: false,
            queue_notice: false,
            accept_media: false,
            p2p_allow: Vec::new(),
        }
    }

    /// 代码审查机器人的默认值：群里贴 PR 链接自动触发，技能用 PR 审查 + 代码同步。
    pub fn new_review(id: &str, name: &str, app_id: &str) -> Self {
        Bot {
            template: CODE_REVIEW_TEMPLATE.to_string(),
            skills: ["pr-review", "code-sync"].map(String::from).to_vec(),
            trigger_mode: TriggerMode::PrLink,
            ..Bot::new_default(id, name, app_id)
        }
    }

    pub fn is_code_review(&self) -> bool {
        self.template == CODE_REVIEW_TEMPLATE
    }
}

fn yes() -> bool {
    true
}

/// 查 bug 找到问题后的记录方式，可同时选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordOpts {
    /// 在项目仓库（Gitee / GitHub）建 issue；同标题已存在则追加评论。
    #[serde(default)]
    pub issue: bool,
    /// 追加到群配置的飞书文档。
    #[serde(default = "yes")]
    pub feishu_doc: bool,
    /// 用飞书项目 CLI（meegle）在配置好的空间里建工单；老单子还开着则追加评论（本机未关闭工单清单 + AI 判断）。
    #[serde(default)]
    pub meegle: bool,
    /// 用 lark-cli 以机器人主人的身份建飞书任务（可选放进任务清单、指定负责人）。
    #[serde(default)]
    pub feishu_task: bool,
    /// 用 lark-cli 以机器人主人的身份往飞书多维表格写一行（每一列写什么在项目里配置）。
    #[serde(default)]
    pub bitable: bool,
}

impl RecordOpts {
    /// 没配置过时的默认值：仓库在 gitee.com / github.com 就建 issue；写飞书文档保持旧行为，默认开。
    pub fn default_for(repo: &str) -> Self {
        RecordOpts { issue: crate::issue::platform_of(repo).is_some(), feishu_doc: true, meegle: false, feishu_task: false, bitable: false }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "ProjectRaw")]
pub struct Project {
    pub repo: String,
    pub branch_glob: String,
    pub rules_file: String,
    pub description: String,
    pub dbs: Vec<String>,
    /// 记录方式；旧配置没有这个字段时按仓库地址推断（见 `RecordOpts::default_for`）。
    pub record: RecordOpts,
    /// 建 issue 的仓库 `owner/repo`；None = 从仓库地址解析。
    pub issue_repo: Option<String>,
    /// 读 token 的环境变量名；None = Gitee 用 `GITEE_TOKEN`、GitHub 用 `GITHUB_TOKEN`。token 本身不进配置。
    pub token_env: Option<String>,
    /// 飞书项目工单配置；`record.meegle` 为 true 时用。
    pub meegle: Option<MeegleTarget>,
    /// 飞书任务配置；`record.feishu_task` 为 true 时用，None = 默认（不进清单、不指定负责人）。
    pub feishu_task: Option<FeishuTaskTarget>,
    /// 飞书多维表格配置；`record.bitable` 为 true 时用。
    pub bitable: Option<BitableTarget>,
    /// 记录规则（自然语言）：勾了多种记录方式时，按问题类型挑着执行，如「调研类建飞书任务；bug 建 issue 和飞书项目工单再写文档」。
    /// None = 勾选的方式全部执行。
    pub record_rule: Option<String>,
    /// 缺陷单写法（自然语言 / 模板）：建 issue、飞书项目工单等时缺陷单正文按它写，代替默认结构（如照团队测试的
    /// 【前置条件】【操作步骤】【实际结果】【预期结果】四段式）。None = 用默认结构。
    pub ticket_format: Option<String>,
}

/// 飞书项目工单的建单配置：在项目页登录飞书项目 CLI 后，从 CLI 拉空间、工单类型、必填字段选出来。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleTarget {
    /// 空间 project_key
    pub project_key: String,
    /// 空间短名（拼工单链接用），没有时用 project_key
    #[serde(default)]
    pub simple_name: String,
    #[serde(default)]
    pub space_name: String,
    /// 工单类型 key，默认 issue（缺陷）
    #[serde(default = "default_work_item_type")]
    pub work_item_type: String,
    #[serde(default)]
    pub work_item_type_name: String,
    /// 建单时固定带上的字段（必填下拉等），值已是 CLI 建单要的格式（选项 id，或多选的 JSON 数组字符串）
    #[serde(default)]
    pub fields: Vec<MeegleField>,
    /// 建单时由 AI 按问题判断的字段（如优先级、涉及端、业务线）：存可选项，机器人选好用 `--field 名称=选项` 传给脚本
    #[serde(default)]
    pub ai_fields: Vec<MeegleAiField>,
    /// 默认处理人：分派规则没写、或判断不出该派给谁时用；放进 `role` 这个角色
    #[serde(default)]
    pub assignee: Option<MeegleUser>,
    /// 候选处理人（含默认处理人）；机器人按分派规则从里面选，用 `--assignee 姓名` 传给脚本
    #[serde(default)]
    pub assignees: Vec<MeegleUser>,
    /// 分派规则（自然语言），如「前端问题给张三，RPA 相关给李四」；空 = 都派给默认处理人
    #[serde(default)]
    pub assign_rule: String,
    /// 优先级规则（自然语言，P0～P3 各是什么情况）；空 = 用 `DEFAULT_PRIORITY_RULE`
    #[serde(default)]
    pub priority_rule: String,
    #[serde(default)]
    pub role: Option<MeegleRole>,
    /// 工单标题格式，如 `【用户反馈缺陷】【{工单发现版本}】【{平台}】{标题}`：`{字段名}` 换成这张单实际填的值，`{标题}` 是报告标题；空 = 直接用报告标题
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title_format: String,
}

/// 优先级规则的默认内容（项目页预填，用户可改）。
pub const DEFAULT_PRIORITY_RULE: &str = "P0：核心功能不可用、数据错误或丢失，影响全部或大量客户（如服务宕机、无法登录、订单 / 金额算错），需要立即处理。\nP1：主要功能异常，影响部分客户正常使用且没有替代办法，当天处理。\nP2：一般功能问题，有替代办法或影响范围小，本迭代内修复。\nP3：体验、文案、样式类小问题，不影响使用，择期处理。";

impl MeegleTarget {
    /// 候选处理人（默认处理人排第一，去重）；旧配置只有 `assignee` 时就是它一个。
    pub fn candidates(&self) -> Vec<&MeegleUser> {
        let mut out: Vec<&MeegleUser> = self.assignee.iter().collect();
        for u in &self.assignees {
            if !out.iter().any(|x| x.user_key == u.user_key) {
                out.push(u);
            }
        }
        out
    }

    /// 实际生效的优先级规则。
    pub fn priority_rule_or_default(&self) -> &str {
        let r = self.priority_rule.trim();
        if r.is_empty() { DEFAULT_PRIORITY_RULE } else { r }
    }
}

fn default_work_item_type() -> String {
    "issue".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleField {
    pub field_key: String,
    #[serde(default)]
    pub field_name: String,
    pub value: String,
    /// 界面上显示的选项名
    #[serde(default)]
    pub label: String,
    /// 字段类型；关联工作项字段（固定选了某个版本）建单时要把 value 换成数字 id
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub field_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleAiField {
    pub field_key: String,
    #[serde(default)]
    pub field_name: String,
    #[serde(default)]
    pub field_type: String,
    /// 可选项；空 = 文本字段，AI 直接填文字
    #[serde(default)]
    pub options: Vec<MeegleOption>,
    /// AI 没给值时用的选项 id（空间默认值）
    #[serde(default)]
    pub fallback: Option<String>,
    /// 非必填、用户手动加进来的字段：AI 没给值就不填，不报错
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// 关联工作项字段（如「工单发现版本」）怎么选：空 = AI 判断；`min` = 自动选最小版本（线上版本）；`max` = 自动选最新版本
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pick: String,
    /// 填写说明（自然语言）：什么情况选哪个选项、多选时怎么勾；写进项目清单和 `--plan`，AI 建单时照着选
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleUser {
    pub user_key: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeegleRole {
    pub role_id: String,
    #[serde(default)]
    pub role_name: String,
}

/// 飞书任务的建任务配置：清单、负责人都可不选（不选 = 只建在主人自己名下）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuTaskTarget {
    #[serde(default)]
    pub tasklist_guid: String,
    #[serde(default)]
    pub tasklist_name: String,
    /// 负责人：lark-cli 应用下的 open_id
    #[serde(default)]
    pub assignee_open_id: String,
    #[serde(default)]
    pub assignee_name: String,
    /// 截止日期 = 建任务后 N 天；0 = 不设
    #[serde(default)]
    pub due_days: u32,
}

/// 飞书多维表格记录配置：项目页只配「记录哪些字段」；表格由技能脚本在第一次记录问题时自动新建（和群的飞书文档一样），
/// 之后一直写这张表，字段配置改了（加了列）下次写入时自动补上。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitableTarget {
    /// 自动新建时的表格名称；空 = 「<项目名> 问题记录」
    #[serde(default)]
    pub table_name: String,
    /// 要记录的字段（表格的列），第一列 / 「标题」列作为主列
    #[serde(default)]
    pub columns: Vec<BitableColumn>,
    /// 查重：「标题」列已有同名记录时不新增，只更新出现次数、最近出现时间这类列
    #[serde(default)]
    pub dedup: bool,
}

/// 一个字段（表格的一列）和它的来源。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitableColumn {
    pub field_name: String,
    /// 列类型：text / number / select / datetime / user / checkbox
    #[serde(default)]
    pub field_type: String,
    /// 单选 / 人员列是否允许多个
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiple: bool,
    /// 来源 key，如 `report.title`、`msg.asker`、`ai`、`fixed`（完整列表见技能脚本 `bp_bitable.SOURCES`）；空 = 只建列不写
    #[serde(default)]
    pub source: String,
    /// 固定值（`fixed`）：文本 / 数字 / 选项名（多选用「、」隔开）/ true、false
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// 单选 / 多选列的选项
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// 人员列：`fixed` 时是固定的人，`ai` 时是候选人
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<BitableUser>,
    /// AI 判断时的说明（如「按影响面判断 P0～P3」）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitableUser {
    /// lark-cli 应用下的 open_id
    pub open_id: String,
    #[serde(default)]
    pub name: String,
}

/// 反序列化用：`record` 的默认值依赖 `repo`，serde 的字段默认值做不到，先读成这个再转换。
#[derive(Deserialize)]
struct ProjectRaw {
    repo: String,
    branch_glob: String,
    rules_file: String,
    description: String,
    dbs: Vec<String>,
    #[serde(default)]
    record: Option<RecordOpts>,
    #[serde(default)]
    issue_repo: Option<String>,
    #[serde(default)]
    token_env: Option<String>,
    #[serde(default)]
    meegle: Option<MeegleTarget>,
    #[serde(default)]
    feishu_task: Option<FeishuTaskTarget>,
    #[serde(default)]
    bitable: Option<BitableTarget>,
    #[serde(default)]
    record_rule: Option<String>,
    #[serde(default)]
    ticket_format: Option<String>,
}

impl From<ProjectRaw> for Project {
    fn from(r: ProjectRaw) -> Self {
        let blank_none = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Project {
            record: r.record.unwrap_or_else(|| RecordOpts::default_for(&r.repo)),
            repo: r.repo,
            branch_glob: r.branch_glob,
            rules_file: r.rules_file,
            description: r.description,
            dbs: r.dbs,
            issue_repo: blank_none(r.issue_repo),
            token_env: blank_none(r.token_env),
            meegle: r.meegle.filter(|m| !m.project_key.trim().is_empty()),
            feishu_task: r.feishu_task,
            bitable: r.bitable,
            record_rule: blank_none(r.record_rule),
            ticket_format: blank_none(r.ticket_format),
        }
    }
}

impl Project {
    /// 新项目：记录方式按仓库地址推断，issue 仓库与 token 变量名用默认。
    pub fn new(
        repo: impl Into<String>,
        branch_glob: impl Into<String>,
        rules_file: impl Into<String>,
        description: impl Into<String>,
        dbs: Vec<String>,
    ) -> Self {
        let repo = repo.into();
        Project {
            record: RecordOpts::default_for(&repo),
            repo,
            branch_glob: branch_glob.into(),
            rules_file: rules_file.into(),
            description: description.into(),
            dbs,
            issue_repo: None,
            token_env: None,
            meegle: None,
            feishu_task: None,
            bitable: None,
            record_rule: None,
            ticket_format: None,
        }
    }

    /// 写进运行时配置（`beetle.runtime.json`）的项目信息：机器人工作区和技能中心独立技能共用。不含 token。
    /// `dbs` 展开成关联数据源的对象数组（见 `DataSource::runtime_value`，不含密码、主机、账号）；
    /// 已经不存在的别名跳过。
    pub fn runtime_value(&self, dbs: &BTreeMap<String, DataSource>) -> serde_json::Value {
        let dbs: Vec<serde_json::Value> = self
            .dbs
            .iter()
            .filter_map(|alias| dbs.get(alias).map(|ds| ds.runtime_value(alias)))
            .collect();
        serde_json::json!({
            "repo": self.repo,
            "branch_glob": self.branch_glob,
            "rules_file": self.rules_file,
            "description": self.description,
            "dbs": dbs,
            "record": self.record,
            "issue_repo": self.issue_repo,
            "token_env": self.token_env,
            "meegle": self.meegle,
            "feishu_task": self.feishu_task,
            "bitable": self.bitable,
            "record_rule": self.record_rule,
            "ticket_format": self.ticket_format,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppearanceMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    Green,
    Blue,
    Indigo,
    Purple,
    Orange,
    Teal,
    #[default]
    Vermilion,
}

/// 界面外观：模式 + 主题色。默认深色 + 朱红。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub mode: AppearanceMode,
    pub accent: Accent,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub bots: Vec<Bot>,
    pub projects: BTreeMap<String, Project>,
    /// 数据源：键是别名。密码不在这里，在 keyring（见 `secrets::db_password`）。
    pub dbs: BTreeMap<String, DataSource>,
    pub skill_settings: BTreeMap<String, serde_json::Value>,
    pub default_projects: Vec<String>,
    /// 机器人主人在 lark-cli 应用下的 open_id（脚本里用 lark-cli 读回消息核对发送人时用）。
    pub owner_open_id: Option<String>,
    /// 机器人主人的 union_id：open_id 按应用区分，机器人事件里的 open_id 与 lark-cli 的不同，判断主人只比它。
    pub owner_union_id: Option<String>,
    pub proxy: Option<String>,
    /// 开机自启：None = 还没初始化过（首次运行默认开启）；Some = 用户的选择（关掉后不再自动打开）。
    pub autostart: Option<bool>,
    pub appearance: Appearance,
    /// 代码缓存目录（机器人同步代码的位置）；None / 空 = 默认 `<data>/code`。
    pub code_cache_dir: Option<String>,
    /// 运行记录与原始日志保留天数；None = 默认 30 天。客户端启动时按它清理。
    pub log_retention_days: Option<u32>,
    /// 代码审查检出的 PR 目录（`<项目>@pr-<编号>`）多少天没用就删；None = 默认 7 天。
    pub pr_retention_days: Option<u32>,
    /// 配置格式版本：启动时按它做一次性的配置升级（见 `rebrand::upgrade_config`）。旧配置没有这个字段 = 0。
    pub config_version: u32,
    /// 分身配置；没配置过 = None。旧配置没有这个字段。
    pub avatar: Option<super::avatar_config::AvatarConfig>,
}

pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 30;
/// 保留天数的上下限（设置页校验用同一组数）。
pub const LOG_RETENTION_RANGE: (u32, u32) = (1, 3650);
pub const DEFAULT_PR_RETENTION_DAYS: u32 = 7;
pub const PR_RETENTION_RANGE: (u32, u32) = (1, 365);

impl AppConfig {
    /// 实际使用的代码缓存目录：配置了就用配置的，否则 `<data>/code`。
    pub fn code_cache_dir(&self) -> PathBuf {
        self.code_cache_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(paths::code_cache_dir)
    }

    /// 实际使用的日志保留天数（超出范围的旧值收敛到上下限）。
    pub fn log_retention_days(&self) -> u32 {
        self.log_retention_days
            .unwrap_or(DEFAULT_LOG_RETENTION_DAYS)
            .clamp(LOG_RETENTION_RANGE.0, LOG_RETENTION_RANGE.1)
    }

    /// 实际使用的 PR 检出目录保留天数（超出范围的旧值收敛到上下限）。
    pub fn pr_retention_days(&self) -> u32 {
        self.pr_retention_days
            .unwrap_or(DEFAULT_PR_RETENTION_DAYS)
            .clamp(PR_RETENTION_RANGE.0, PR_RETENTION_RANGE.1)
    }
}

fn config_path() -> PathBuf {
    paths::config_dir().join("config.json")
}

/// 文件不存在返回默认配置；存在但损坏返回错误（不静默覆盖用户数据）。
pub fn load() -> Result<AppConfig, String> {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("配置文件 {} 解析失败：{e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AppConfig::default()),
        Err(e) => Err(format!("读取配置文件失败：{e}")),
    }
}

static SAVE_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 先写临时文件再 rename，避免写到一半崩溃留下半截配置。
/// 进程内用锁串行化，临时文件名唯一；失败时清理临时文件。
pub fn save(cfg: &AppConfig) -> Result<(), String> {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = config_path();
    let dir = path.parent().expect("config path has parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    let text = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败：{e}"))?;
    let tmp = dir.join(format!(
        "config.json.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入临时配置失败：{e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换配置文件失败：{e}"));
    }
    Ok(())
}

static UPDATE_LOCK: Mutex<()> = Mutex::new(());

/// 进程内唯一的「读 → 改 → 写」入口：在进程级锁内重读配置、交给 `f` 修改、保存，返回保存后的配置。
/// `f` 返回 Err 时不保存。所有会改配置的代码（supervisor、界面命令）都必须走这里，否则会互相覆盖。
/// `f` 在锁内执行，不要在里面做慢操作（网络、lark-cli）。
pub fn update<F: FnOnce(&mut AppConfig) -> Result<(), String>>(f: F) -> Result<AppConfig, String> {
    let _guard = UPDATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = load()?;
    f(&mut cfg)?;
    save(&cfg)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_home;

    #[test]
    fn group_scope_preferred_first_and_all_projects_adds_rest() {
        let mut all = BTreeMap::new();
        for n in ["a", "b", "c"] {
            all.insert(n.to_string(), Project::new("git@x:a/b.git", "release/*", "AGENTS.md", n, vec![]));
        }
        let mut g: Group = serde_json::from_value(serde_json::json!({
            "chat_id": "oc_x", "name": "群", "slug": "s", "projects": ["c", "gone", "c"], "doc_url": null, "trigger": "all"
        }))
        .unwrap();
        assert!(!g.all_projects, "旧配置没有这个字段 = 只看本群项目");
        let names = |g: &Group| g.scope(&all).iter().map(|(n, _, pre)| format!("{n}{}", if *pre { "*" } else { "" })).collect::<Vec<_>>();
        assert_eq!(names(&g), ["c*"], "只看本群项目，去重并跳过已删除的");
        g.all_projects = true;
        assert_eq!(names(&g), ["c*", "a", "b"], "全部项目：常用在前，其余按名称");
    }

    #[test]
    fn save_then_load_roundtrips_and_has_no_secret_field() {
        let _home = test_home();
        let mut cfg = AppConfig::default();
        cfg.bots.push(Bot::new_default("b1", "BUG纠察队", "cli_a7f3"));
        save(&cfg).unwrap();
        let text = std::fs::read_to_string(paths::config_dir().join("config.json")).unwrap();
        assert!(!text.to_lowercase().contains("secret"));
        assert_eq!(load().unwrap().bots[0].timeout_minutes, 30);
        assert_eq!(load().unwrap().bots[0].concurrency, 2);
        assert_eq!(load().unwrap(), cfg);
    }

    #[test]
    fn concurrent_saves_leave_valid_config_and_no_tmp_files() {
        let _home = test_home();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    for j in 0..10 {
                        let mut cfg = AppConfig::default();
                        cfg.bots.push(Bot::new_default(&format!("b{i}-{j}"), "n", "cli_x"));
                        save(&cfg).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(load().unwrap().bots.len(), 1);
        let leftovers: Vec<_> = std::fs::read_dir(paths::config_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
    }

    #[test]
    fn concurrent_updates_do_not_lose_fields() {
        let _home = test_home();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    for j in 0..10 {
                        update(|c| {
                            c.bots.push(Bot::new_default(&format!("b{i}-{j}"), "n", "cli_x"));
                            Ok(())
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        update(|c| {
            c.owner_open_id = Some("ou_owner".into());
            Ok(())
        })
        .unwrap();
        for h in handles {
            h.join().unwrap();
        }
        let cfg = load().unwrap();
        assert_eq!(cfg.bots.len(), 80, "每次 update 都基于最新配置，不丢写入");
        assert_eq!(cfg.owner_open_id.as_deref(), Some("ou_owner"));
    }

    #[test]
    fn update_error_does_not_save() {
        let _home = test_home();
        update(|c| {
            c.proxy = Some("http://p".into());
            Ok(())
        })
        .unwrap();
        let err = update(|c| {
            c.proxy = None;
            Err("不改了".into())
        })
        .unwrap_err();
        assert_eq!(err, "不改了");
        assert_eq!(load().unwrap().proxy.as_deref(), Some("http://p"));
    }

    #[test]
    fn load_missing_file_returns_default() {
        let _home = test_home();
        assert_eq!(load().unwrap(), AppConfig::default());
    }

    #[test]
    fn load_corrupt_file_returns_error() {
        let _home = test_home();
        std::fs::create_dir_all(paths::config_dir()).unwrap();
        std::fs::write(paths::config_dir().join("config.json"), "{not json").unwrap();
        assert!(load().is_err());
    }

    #[test]
    fn old_config_without_appearance_defaults_to_dark_vermilion() {
        let _home = test_home();
        std::fs::create_dir_all(paths::config_dir()).unwrap();
        std::fs::write(paths::config_dir().join("config.json"), r#"{"bots": []}"#).unwrap();
        let a = load().unwrap().appearance;
        assert_eq!((a.mode, a.accent), (AppearanceMode::Dark, Accent::Vermilion));
        assert_eq!(serde_json::to_value(a).unwrap(), serde_json::json!({"mode": "dark", "accent": "vermilion"}));
    }

    #[test]
    fn code_cache_dir_and_retention_default_and_override() {
        let _home = test_home();
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.code_cache_dir(), paths::code_cache_dir());
        assert_eq!(cfg.log_retention_days(), 30);
        cfg.code_cache_dir = Some("  ".into());
        assert_eq!(cfg.code_cache_dir(), paths::code_cache_dir(), "空白按默认");
        cfg.code_cache_dir = Some("D:/cache/code".into());
        assert_eq!(cfg.code_cache_dir(), PathBuf::from("D:/cache/code"));
        cfg.log_retention_days = Some(7);
        assert_eq!(cfg.log_retention_days(), 7);
        cfg.log_retention_days = Some(0);
        assert_eq!(cfg.log_retention_days(), 1, "收敛到下限");
        assert_eq!(cfg.pr_retention_days(), 7, "PR 检出目录默认保留 7 天");
        cfg.pr_retention_days = Some(1000);
        assert_eq!(cfg.pr_retention_days(), 365, "收敛到上限");
        // 旧配置没有这两个字段也能读
        std::fs::create_dir_all(paths::config_dir()).unwrap();
        std::fs::write(paths::config_dir().join("config.json"), r#"{"proxy": "http://p"}"#).unwrap();
        let old = load().unwrap();
        assert_eq!((old.code_cache_dir, old.log_retention_days, old.pr_retention_days), (None, None, None));
    }

    #[test]
    fn engine_and_trigger_serialize_lowercase() {
        assert_eq!(serde_json::to_string(&Engine::Codex).unwrap(), "\"codex\"");
        assert_eq!(serde_json::to_string(&Engine::Agy).unwrap(), "\"agy\"");
        assert_eq!(serde_json::from_str::<Engine>("\"agy\"").unwrap(), Engine::Agy);
        assert_eq!(serde_json::to_string(&Engine::Claude).unwrap(), "\"claude\"");
        assert_eq!(serde_json::to_string(&Trigger::Owner).unwrap(), "\"owner\"");
        assert_eq!(serde_json::to_string(&Trigger::All).unwrap(), "\"all\"");
    }

    #[test]
    fn new_default_bot_has_expected_defaults() {
        let b = Bot::new_default("b1", "n", "cli_x");
        assert_eq!(b.engine, Engine::Claude);
        assert_eq!(b.template, "bug-hunt");
        assert!(b.auto_onboard && !b.start_with_client);
        assert_eq!(b.skills, ["chat-context", "code-sync", "db-query", "issue-record", "feishu-doc-record"]);
    }

    /// 旧配置的机器人没有 trigger_mode：按 @ 触发；三种取值序列化成 snake_case 并能读回。
    #[test]
    fn trigger_mode_defaults_to_mention_and_roundtrips() {
        let mut v = serde_json::to_value(Bot::new_default("b1", "n", "cli_x")).unwrap();
        assert_eq!(v["trigger_mode"], "mention");
        v.as_object_mut().unwrap().remove("trigger_mode");
        let old: Bot = serde_json::from_value(v).unwrap();
        assert_eq!(old.trigger_mode, TriggerMode::Mention);
        for (m, s) in [(TriggerMode::Mention, "mention"), (TriggerMode::PrLink, "pr_link"), (TriggerMode::Both, "both")] {
            assert_eq!(serde_json::to_value(m).unwrap(), s);
            assert_eq!(serde_json::from_value::<TriggerMode>(serde_json::json!(s)).unwrap(), m);
        }
        assert!(TriggerMode::Mention.accepts_mention() && !TriggerMode::Mention.accepts_pr_link());
        assert!(!TriggerMode::PrLink.accepts_mention() && TriggerMode::PrLink.accepts_pr_link());
        assert!(TriggerMode::Both.accepts_mention() && TriggerMode::Both.accepts_pr_link());
        let r = Bot::new_review("b2", "审查", "cli_y");
        assert_eq!((r.template.as_str(), r.trigger_mode), ("code-review", TriggerMode::PrLink));
        assert_eq!(r.skills, ["pr-review", "code-sync"]);
        assert!(r.is_code_review() && !old.is_code_review());
    }

    /// 旧配置的项目没有 record：仓库在 gitee / github 就默认建 issue，写飞书文档默认开；新字段回写后能原样读回。
    #[test]
    fn project_record_defaults_from_repo_and_roundtrips() {
        let old = |repo: &str| -> Project {
            serde_json::from_value(serde_json::json!({
                "repo": repo, "branch_glob": "release/*", "rules_file": "AGENTS.md", "description": "", "dbs": []
            }))
            .unwrap()
        };
        let gitee = old("git@gitee.com:a/demo.git");
        assert_eq!(gitee.record, RecordOpts { issue: true, feishu_doc: true, meegle: false, feishu_task: false, bitable: false });
        assert_eq!((gitee.issue_repo.clone(), gitee.token_env.clone()), (None, None));
        assert_eq!(old("https://github.com/a/b").record, RecordOpts { issue: true, feishu_doc: true, meegle: false, feishu_task: false, bitable: false });
        assert_eq!(old("git@x:a/demo.git").record, RecordOpts { issue: false, feishu_doc: true, meegle: false, feishu_task: false, bitable: false });

        // 显式配置优先于推断；空白的 issue_repo / token_env 当没填
        let p: Project = serde_json::from_value(serde_json::json!({
            "repo": "git@gitee.com:a/demo.git", "branch_glob": "release/*", "rules_file": "AGENTS.md", "description": "", "dbs": [],
            "record": {"issue": false, "feishu_doc": false}, "issue_repo": " ", "token_env": "MY_TOKEN"
        }))
        .unwrap();
        assert_eq!(p.record, RecordOpts { issue: false, feishu_doc: false, meegle: false, feishu_task: false, bitable: false });
        assert_eq!((p.issue_repo.as_deref(), p.token_env.as_deref()), (None, Some("MY_TOKEN")));
        // 只给了 issue：feishu_doc 默认开
        let partial: RecordOpts = serde_json::from_value(serde_json::json!({"issue": true})).unwrap();
        assert_eq!(partial, RecordOpts { issue: true, feishu_doc: true, meegle: false, feishu_task: false, bitable: false });

        let _home = test_home();
        let mut cfg = AppConfig::default();
        cfg.projects.insert("demo".into(), p.clone());
        save(&cfg).unwrap();
        assert_eq!(load().unwrap().projects["demo"], p);
        assert!(Project::new("git@gitee.com:a/b.git", "release/*", "AGENTS.md", "x", vec![]).record.issue);
    }

    #[test]
    fn p2p_allow_defaults_empty_and_matches_by_union_then_open_id() {
        let b = Bot::new_default("b", "n", "cli");
        assert!(b.p2p_allow.is_empty());
        assert!(serde_json::to_value(&b).unwrap().get("p2p_allow").is_none(), "空名单不写进配置");
        let u = P2pUser { union_id: "on_a".into(), open_id: "ou_a".into(), name: "A".into(), added_at: 0 };
        assert!(u.matches(Some("on_a"), "ou_other"), "有 union_id 只认 union_id");
        assert!(!u.matches(Some("on_b"), "ou_a"));
        assert!(u.matches(None, "ou_a"), "消息没带 union_id 时认 open_id");
        let only_open = P2pUser { union_id: String::new(), ..u.clone() };
        assert!(only_open.matches(Some("on_x"), "ou_a"));
        assert_eq!(only_open.key(), "ou_a");
    }

    #[test]
    fn queue_notice_defaults_false_and_not_written() {
        let b = Bot::new_default("b", "n", "cli_x");
        assert!(!b.queue_notice && !b.accept_media);
        let v = serde_json::to_value(&b).unwrap();
        assert!(v.get("queue_notice").is_none() && v.get("accept_media").is_none());
        let mut v2 = v.clone();
        v2["queue_notice"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Bot>(v2).unwrap().queue_notice);
    }
}
