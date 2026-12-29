// 前端对 Tauri 命令与事件的唯一封装。命令名与参数一一对应 src-tauri/src/commands.rs / commands_ext.rs。
// Tauri 会把 Rust 参数名 snake_case 转成这里的 camelCase（bot_id → botId）。
//
// 开发模式下直接用浏览器打开 vite（没有 Tauri 后端，window.__TAURI_INTERNALS__ 不存在）时，
// 命令和事件改走 src/mock/devMock.ts 的示例数据，方便看界面、截图。生产构建里这段分支会被整个去掉。
import { Channel, invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen, type UnlistenFn } from "@tauri-apps/api/event";

/** 是否走开发 mock：仅 dev 模式、非测试、且不在 Tauri 窗口里。 */
export function isDevMock(): boolean {
  return (
    import.meta.env.DEV &&
    import.meta.env.MODE !== "test" &&
    typeof window !== "undefined" &&
    !("__TAURI_INTERNALS__" in window)
  );
}

function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (import.meta.env.DEV && isDevMock()) {
    return import("./mock/devMock").then((m) => m.mockInvoke(cmd, args ?? {}) as Promise<T>);
  }
  return tauriInvoke<T>(cmd, args);
}

function listen<T>(event: string, cb: (e: { payload: T }) => void): Promise<UnlistenFn> {
  if (import.meta.env.DEV && isDevMock()) {
    return import("./mock/devMock").then((m) => m.mockListen(event, cb as (e: { payload: unknown }) => void));
  }
  return tauriListen<T>(event, cb);
}

export type Engine = "claude" | "codex" | "agy" | "dsh";

/** 引擎的显示名称（界面各处统一用它，别再写「不是 claude 就是 codex」）。 */
export const ENGINE_LABEL: Record<Engine, string> = { claude: "Claude Code", codex: "Codex", agy: "Antigravity", dsh: "DeepSeek" };
export const engineLabel = (e: Engine | string): string => ENGINE_LABEL[e as Engine] ?? e;
export type Trigger = "owner" | "all";
/** 触发方式：mention = @ 机器人；pr_link = 群里发 Gitee / GitHub PR 链接自动触发（不用 @）；both = 两者都可。 */
export type TriggerMode = "mention" | "pr_link" | "both";

/** 代码审查模板名与它的默认技能（向导选这个模板时用）。 */
export const CODE_REVIEW_TEMPLATE = "code-review";
export const CODE_REVIEW_SKILLS = ["pr-review", "code-sync"];
export const DEFAULT_SKILLS = ["chat-context", "code-sync", "db-query", "issue-record", "feishu-doc-record"];

export interface Group {
  chat_id: string;
  name: string;
  slug: string;
  /** 本群常用项目；开了 all_projects 时只是优先参考 */
  projects: string[];
  doc_url: string | null;
  trigger: Trigger;
  /** 全部项目都可查，由 AI 按问题自行定位项目（旧配置没有这个字段 = false） */
  all_projects?: boolean;
  /** 其他机器人在本群发的消息包含任一关键词就触发（机器人开了「接收其他机器人的消息」才生效）；空 = 不触发 */
  bot_trigger_keywords?: string[];
  /** 只用来发消息：机器人在本群不响应任何消息，只作为 `beetle --bot-send` 的目标群 */
  notify_only?: boolean;
}

export interface Bot {
  id: string;
  name: string;
  app_id: string;
  engine: Engine;
  start_with_client: boolean;
  timeout_minutes: number;
  concurrency: number;
  template: string;
  skills: string[];
  extra_deny: string[];
  auto_onboard: boolean;
  groups: Group[];
  /** 后端总会返回；旧配置没有这个字段时按 mention（@ 触发）。 */
  trigger_mode?: TriggerMode;
  /** 指定模型（传给引擎的 --model / -m）；空 = 引擎默认模型。 */
  model?: string | null;
  /** 群里回复用飞书卡片；默认 false = 普通消息气泡（旧配置没有这个字段）。 */
  reply_card?: boolean;
  /** 接收其他机器人在群里发的消息（总开关）；哪些消息触发看各群的 bot_trigger_keywords。 */
  accept_bot_messages?: boolean;
  /** 排队 / 开始制作时在群里提示 */
  queue_notice?: boolean;
  /** 接收 @ 时附带的图片和视频，下载给 Agent 当素材 */
  accept_media?: boolean;
  /** 私聊白名单（由配置页的私聊白名单卡片增删，保存表单时后端保留原值） */
  p2p_allow?: P2pUser[];
}

/** 私聊白名单里的一个人；认人优先用 union_id。 */
export interface P2pUser {
  union_id: string;
  open_id: string;
  name: string;
  added_at: number;
}
/** 不在白名单的人私聊被拒的记录（同一个人只留最新一条）。 */
export interface P2pRequest {
  union_id: string;
  open_id: string;
  name: string;
  text: string;
  at_ms: number;
  count: number;
}
export interface P2pAccessView {
  allow: P2pUser[];
  requests: P2pRequest[];
}
export const getP2pAccess = (botId: string) => invoke<P2pAccessView>("get_p2p_access", { botId });
export const allowP2p = (botId: string, key: string, name: string | null) => invoke<P2pAccessView>("allow_p2p", { botId, key, name });
/** 搜人选中后加进私聊白名单：后端用机器人应用按邮箱查用户 ID（需要 contact:user.id:readonly 权限）。 */
export const addP2pUser = (botId: string, email: string, name: string) => invoke<P2pAccessView>("add_p2p_user", { botId, email, name });
export const revokeP2p = (botId: string, key: string) => invoke<P2pAccessView>("revoke_p2p", { botId, key });

export type BotState =
  | { kind: "stopped" | "connecting" | "running" }
  | { kind: "error"; message: string };

/** list_bots 的一项。不含 App Secret（密钥只在系统凭据库里）。 */
export interface BotView {
  bot: Bot;
  state: BotState;
  today_runs: number;
  /** 正在运行 / 排队的会话数（列表里显示成气泡，0 不显示） */
  active_runs: number;
  /** 连接任务是否还在：异常且为 true = 「连接失败，正在重试」，此时界面给「停止」而不是「启动」。 */
  alive?: boolean;
}

/** 查 bug 找到问题后的记录方式，可同时选。 */
export interface RecordOpts {
  /** 在项目仓库（Gitee / GitHub）建 issue，同标题已存在则追加评论。 */
  issue: boolean;
  /** 追加到群配置的飞书文档。 */
  feishu_doc: boolean;
  /** 用飞书项目 CLI（meegle）建工单；老单子还开着则追加评论（本机未关闭工单清单 + AI 判断）。旧配置没有这个字段。 */
  meegle?: boolean;
  /** 以机器人主人身份建飞书任务。旧配置没有这个字段。 */
  feishu_task?: boolean;
  /** 以机器人主人身份往飞书多维表格写一行。旧配置没有这个字段。 */
  bitable?: boolean;
}

/** 多维表格的一个字段（表格的一列）和它的来源（config.rs BitableColumn）。 */
export interface BitableColumn {
  field_name: string;
  /** text / number / select / datetime / user / checkbox */
  field_type: string;
  multiple?: boolean;
  /** 来源 key（见 BitableFields.tsx 的 SOURCES）；空 = 只建列不写 */
  source: string;
  /** 固定值 */
  value?: string;
  /** 单选 / 多选的选项 */
  options?: string[];
  /** 人员列：固定的人 / AI 的候选人 */
  users?: { open_id: string; name: string }[];
  /** AI 判断说明 */
  hint?: string;
}
/** 多维表格配置（config.rs BitableTarget）：只配字段，表格在第一次记录时自动新建。 */
export interface BitableTarget {
  /** 表格名称；空 = 「项目名 问题记录」 */
  table_name: string;
  columns: BitableColumn[];
  dedup: boolean;
}
/** 这个项目的表格建好了没有（bitable.rs BitableStatus）。 */
export interface BitableStatus {
  created: boolean;
  url: string;
  table_name: string;
  created_at: string;
}

/** 飞书任务配置（config.rs FeishuTaskTarget）：都可不填。 */
export interface FeishuTaskTarget {
  tasklist_guid: string;
  tasklist_name: string;
  assignee_open_id: string;
  assignee_name: string;
  /** 截止 = 建任务后 N 天；0 不设 */
  due_days: number;
}
export interface Tasklist {
  guid: string;
  name: string;
}
export interface LarkUserHit {
  open_id: string;
  name: string;
  department: string;
  /** 企业邮箱（没有为空）；私聊白名单按它换出机器人应用下的用户 ID */
  email?: string;
}

/** 飞书项目工单配置（src-tauri/src/store/config.rs MeegleTarget）：登录 meegle 后从 CLI 拉出来选。 */
export interface MeegleTarget {
  project_key: string;
  simple_name: string;
  space_name: string;
  work_item_type: string;
  work_item_type_name: string;
  /** 建单固定带上的字段；value 是 CLI 建单要的格式（选项 id，多选为 JSON 数组字符串） */
  fields: { field_key: string; field_name: string; value: string; label: string; field_type?: string }[];
  /** 建单时由 AI 按问题判断的字段：存可选项，fallback = AI 没给值时用的选项 id */
  ai_fields: MeegleAiField[];
  /** 默认处理人：分派规则没写、或判断不出时用 */
  assignee: { user_key: string; name: string } | null;
  /** 候选处理人（含默认处理人），机器人按分派规则从里面选 */
  assignees?: { user_key: string; name: string }[];
  /** 分派规则（自然语言）；空 = 都派给默认处理人 */
  assign_rule?: string;
  /** 优先级规则（自然语言）；空 = 用默认规则 */
  priority_rule?: string;
  role: { role_id: string; role_name: string } | null;
  /** 工单标题格式：`{字段名}` 换成这张单实际填的值，`{标题}` 是缺陷简要说明；空 = 直接用报告标题 */
  title_format?: string;
}

export interface MeegleAiField {
  field_key: string;
  field_name: string;
  field_type: string;
  options: { id: string; name: string }[];
  fallback: string | null;
  /** 非必填、手动加进来的字段：AI 没给值就不填 */
  optional?: boolean;
  /** 关联工作项字段（如版本）怎么选：空 = AI 判断；min = 自动选最小版本（线上版本）；max = 自动选最新版本 */
  pick?: "" | "min" | "max";
  /** 填写说明：什么情况选哪个选项，AI 建单时照着选 */
  hint?: string;
}

export interface MeegleStatus {
  installed: boolean;
  logged_in: boolean;
  host: string | null;
  user: string | null;
  error: string | null;
}
export interface MeegleSpace {
  project_key: string;
  simple_name: string;
  name: string;
}
export interface MeegleType {
  type_key: string;
  name: string;
}
export interface MeegleFormField {
  field_key: string;
  field_name: string;
  field_type: string;
  options: { id: string; name: string }[];
  default: string | null;
  /** 建单时自动填的说明；有值时界面只展示 */
  auto: string | null;
  /** 关联工作项字段关联到的空间 + 类型（可选工作项用 meegleRelated 现查） */
  related: { project_key: string; work_item_type: string }[];
}
export interface MeegleForm {
  fields: MeegleFormField[];
  /** 非必填、可以手动加进来配置的字段 */
  optional: MeegleFormField[];
  roles: { role_id: string; role_name: string }[];
  suggested_role: string | null;
}
export interface MeegleUserHit {
  user_key: string;
  name: string;
  email: string;
}

export interface Project {
  repo: string;
  branch_glob: string;
  rules_file: string;
  description: string;
  /** 关联的数据源别名（数据源页里配置） */
  dbs: string[];
  /** 后端总会返回；不传时后端按仓库地址推断（gitee / github → 建 issue），写飞书文档默认开。 */
  record?: RecordOpts;
  /** 建 issue 的仓库 owner/repo；null = 从仓库地址解析。 */
  issue_repo?: string | null;
  /** 读 token 的环境变量名；null = Gitee 用 GITEE_TOKEN、GitHub 用 GITHUB_TOKEN。 */
  token_env?: string | null;
  /** 飞书项目工单配置；record.meegle 为 true 时用。 */
  meegle?: MeegleTarget | null;
  /** 飞书任务配置；record.feishu_task 为 true 时用。 */
  feishu_task?: FeishuTaskTarget | null;
  /** 飞书多维表格配置；record.bitable 为 true 时用。 */
  bitable?: BitableTarget | null;
  /** 记录规则（自然语言）：勾了多种方式时按问题类型挑着执行；null = 全部执行。 */
  record_rule?: string | null;
  /** 缺陷单写法：建缺陷单 / issue / 任务时正文按它写，代替默认结构；null = 默认结构。 */
  ticket_format?: string | null;
}

/** check_issue_token 的结果：只有是否检测到和用户名，不含 token。 */
export interface IssueTokenStatus {
  platform: "gitee" | "github" | null;
  platform_label: string | null;
  /** owner/repo */
  repo: string | null;
  token_env: string | null;
  detected: boolean;
  user: string | null;
  error: string | null;
}

// ───────────── 数据源（src-tauri/src/store/datasource.rs）：用户自己配置的库，两种查询方式 ─────────────
/** other 只能配合「自定义技能」查询。 */
export type DbKind = "mysql" | "postgres" | "starrocks" | "mongodb" | "other";
export type DbAccess = "direct" | "skill";

export interface SshTunnel {
  host: string;
  port: number;
  user: string;
  key_path: string;
}

/** 直连：客户端连库并强制只读，密码只在系统凭据库里（不在这里）。 */
export interface DirectConn {
  access: "direct";
  host: string;
  port: number;
  user: string;
  database: string;
  ssh: SshTunnel | null;
  timeout_secs: number;
  max_rows: number;
}

/** 自定义技能：Agent 用本机已装的某个技能去查，Beetle 只告诉它用哪个技能。 */
export interface SkillRef {
  access: "skill";
  skill: string;
  database: string;
  /** 给 Agent 的补充说明，例如「库名写 demo」 */
  note: string;
}

/** 与 Rust serde 输出一致：kind / description 加上按 access 打标签的连接字段（flatten）。 */
export type DataSource = { kind: DbKind; description: string } & (DirectConn | SkillRef);

export interface LocalSkill {
  name: string;
  location: "claude" | "codex";
  description: string;
  /** 技能目录的完整路径（导入用）；旧后端没有这个字段 */
  dir?: string;
}

export interface ProjectsView {
  projects: Record<string, Project>;
  dbs: Record<string, DataSource>;
  default_projects: string[];
}

export type RunStatus = "queued" | "running" | "replied" | "failed" | "timeout" | "cancelled";

export interface RunRecord {
  id: string;
  bot_id: string;
  chat_id: string;
  group_name: string;
  trigger_message_id: string;
  sender_name: string;
  text: string;
  engine: Engine;
  engine_version: string | null;
  session_id: string | null;
  status: RunStatus;
  started_at: number;
  finished_at: number | null;
  final_reply: string | null;
  error: string | null;
  sql_count: number;
  reply_message_id: string | null;
  /** 触发人的 union_id（续聊校验用）；旧记录没有 */
  sender_union_id?: string | null;
  /** 模型和 token 消耗；旧后端没有这个字段，旧记录全是 0 */
  usage?: RunUsage;
}

/** 一次运行的模型和 token。input_tokens 不含缓存命中；cost_usd 只有 Claude 有。 */
export interface RunUsage {
  /** 引擎报告的模型，或机器人配置里指定的；null = 引擎默认 */
  model: string | null;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  cost_usd: number | null;
}
export const usageTotal = (u?: RunUsage | null) => (u ? u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens : 0);

export interface StepRecord {
  run_id: string;
  seq: number;
  at: number;
  kind: string;
  title: string;
  detail: string;
  duration_ms: number | null;
}

export interface RunDetail {
  run: RunRecord;
  steps: StepRecord[];
}

export interface SkillInfo {
  name: string;
  display_name: string;
  description: string;
  requires: string[];
  builtin: boolean;
}

export interface SkillField {
  key: string;
  label: string;
  type: string;
  required: boolean;
}

export interface SkillSettingsView {
  fields: SkillField[];
  value: Record<string, unknown>;
}

export interface RegisteredApp {
  appId: string;
  botName: string | null;
}

/** 后端命令的错误是一段中文字符串；其它异常取 message。 */
export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}

export const listBots = () => invoke<BotView[]>("list_bots");
/** `appSecret` 手填的密钥；`attempt` 扫码创建应用的尝试 id（密钥由后端暂存）。两者都不传 = 不修改密钥。 */
export const saveBot = (bot: Bot, appSecret?: string | null, attempt?: string | null) =>
  invoke<Bot>("save_bot", { bot, appSecret: appSecret ?? null, attempt: attempt ?? null });
export const deleteBot = (id: string) => invoke<void>("delete_bot", { id });
export const startBot = (id: string) => invoke<void>("start_bot", { id });
export const stopBot = (id: string) => invoke<void>("stop_bot", { id });
export const setStartWithClient = (id: string, on: boolean) => invoke<void>("set_start_with_client", { id, on });

export const saveGroup = (botId: string, group: Group) => invoke<void>("save_group", { botId, group });
export const removeGroup = (botId: string, chatId: string) => invoke<void>("remove_group", { botId, chatId });

export const listProjects = () => invoke<ProjectsView>("list_projects");
export const saveProject = (name: string, project: Project) => invoke<void>("save_project", { name, project });
export const removeProject = (name: string) => invoke<void>("remove_project", { name });
/** 检测建 issue 用的 token（传表单里当前的项目，不必先保存）。只返回是否检测到与用户名。 */
export const checkIssueToken = (project: Project) => invoke<IssueTokenStatus>("check_issue_token", { project });
export const meegleStatus = () => invoke<MeegleStatus>("meegle_status");
export const meegleSpaces = () => invoke<MeegleSpace[]>("meegle_spaces");
export const meegleTypes = (projectKey: string) => invoke<MeegleType[]>("meegle_types", { projectKey });
export const meegleForm = (projectKey: string, workItemType: string) => invoke<MeegleForm>("meegle_form", { projectKey, workItemType });
/** 关联工作项字段可选的工作项（如版本），按版本号从新到旧。 */
export const meegleRelated = (projectKey: string, workItemType: string) =>
  invoke<{ id: string; name: string }[]>("meegle_related", { projectKey, workItemType });
export const meegleUsers = (query: string) => invoke<MeegleUserHit[]>("meegle_users", { query });
/** 建单查重用的本机未关闭工单清单（按项目一份，机器人建单时自动维护）。 */
export interface MeegleLedgerItem {
  id: string;
  name: string;
  /** 机器人记下的根因位置（文件:行号） */
  where: string[];
  /** 最近一次建单 / 追加评论的时间 */
  seen: string | null;
}
export interface MeegleLedger {
  path: string;
  exists: boolean;
  /** 上次联网同步的时间（秒级时间戳） */
  synced_at: number | null;
  /** 查重范围，如「缺陷类型=用户反馈缺陷、业务线=FreeClaw」 */
  scope: string;
  /** 共用这份清单的项目（查重范围相同的项目共用，如同一个产品拆成几个仓库） */
  projects: string[];
  items: MeegleLedgerItem[];
}
export const meegleLedger = (project: string) => invoke<MeegleLedger>("meegle_ledger", { project });
/** 用系统默认程序打开清单文件；还没生成时报错。 */
export const openMeegleLedger = (project: string) => invoke<void>("open_meegle_ledger", { project });
export const larkTasklists = () => invoke<Tasklist[]>("lark_tasklists");
/** 项目的多维表格是否已自动建好。 */
export const bitableStatus = (project: string) => invoke<BitableStatus>("bitable_status", { project });
export const larkUsers = (query: string) => invoke<LarkUserHit[]>("lark_users", { query });
/** `password` 为 null / 空串 = 保留已保存的密码（编辑时留空不修改）。 */
export const saveDatasource = (alias: string, ds: DataSource, password: string | null) =>
  invoke<void>("save_datasource", { alias, ds, password: password ? password : null });
/** 被项目引用时后端报错「数据源 X 被项目 Y 使用…」；同时删掉凭据库里的密码。 */
export const deleteDatasource = (alias: string) => invoke<void>("delete_datasource", { alias });
/** 测试连接（直连）：password 为空时用 alias 在凭据库里已保存的密码。返回「连接成功，耗时 x ms」。 */
export const testDatasource = (ds: DataSource, alias: string | null, password: string | null) =>
  invoke<string>("test_datasource", { ds, alias, password: password ? password : null });
/** 本机已装的技能（~/.claude/skills、~/.codex/skills），给「查询技能」下拉用。 */
export const listLocalSkills = () => invoke<LocalSkill[]>("list_local_skills");
export const setDefaultProjects = (names: string[]) => invoke<void>("set_default_projects", { names });

export const listRuns = (botId: string | null, limit: number) => invoke<RunRecord[]>("list_runs", { botId, limit });
export const getRun = (id: string) => invoke<RunDetail>("get_run", { id });
export const cancelRun = (id: string) => invoke<void>("cancel_run", { id });
export const retryRun = (id: string) => invoke<void>("retry_run", { id });

export const listSkills = () => invoke<SkillInfo[]>("list_skills");
export const getSkillSettings = (name: string) => invoke<SkillSettingsView>("get_skill_settings", { name });
export const saveSkillSettings = (name: string, value: Record<string, unknown>) =>
  invoke<void>("save_skill_settings", { name, value });

export const getAutostart = () => invoke<boolean>("get_autostart");
export const setAutostart = (on: boolean) => invoke<void>("set_autostart", { on });

/** 扫码创建飞书应用：`onUrl` 收到授权页地址（让用户用飞书扫码 / 打开）。 */
/** `groupMsg`：认 PR 链接的机器人群里不 @ 也要收消息，建应用时多申请「获取群组中所有消息」权限。 */
export function createFeishuApp(attempt: string, onUrl: (url: string) => void, groupMsg = false): Promise<RegisteredApp> {
  if (import.meta.env.DEV && isDevMock()) {
    return import("./mock/devMock").then((m) => m.mockCreateFeishuApp(onUrl));
  }
  const channel = new Channel<string>();
  channel.onmessage = onUrl;
  return invoke<RegisteredApp>("feishu_create_app", { attempt, groupMsg, onUrl: channel });
}
export const cancelCreateFeishuApp = (attempt: string) => invoke<void>("feishu_cancel_create_app", { attempt });

const CREATE_ERRORS: Record<string, string> = {
  create_busy: "已有一个扫码创建在进行中，请先完成或取消",
  create_cancelled: "已取消创建",
  create_timeout: "扫码超时，请重新创建",
  create_failed: "创建失败，请重试或手动填写 App ID / Secret",
};
export const createErrorText = (e: unknown) => CREATE_ERRORS[errText(e)] ?? errText(e);

// ───────────── 第二三阶段新增命令（接口约定见 docs/superpowers/plans/2026-11-19-phase23-ui-onboarding.md） ─────────────
export type EnvGroup = "runtime" | "feishu" | "network";
export type EnvStatus = "ok" | "warn" | "error" | "checking";
export interface EnvAction {
  kind: "install" | "login" | "open_settings" | "fix";
  label: string;
}
export interface EnvItem {
  id: string;
  label: string;
  group: EnvGroup;
  status: EnvStatus;
  version?: string;
  detail: string;
  action?: EnvAction;
}
export const envCheck = () => invoke<EnvItem[]>("env_check");
/** 阻断规则（见 src/envRules.ts）：基础项、引擎项、每个机器人的所需项。 */
export interface EnvRequirements {
  base: string[];
  engines: string[];
  bots: Record<string, string[]>;
}
export const envRequirements = () => invoke<EnvRequirements>("env_requirements");
/** 模型下拉候选：`id` 传给引擎，`label` 用于显示。 */
export interface ModelOption {
  id: string;
  label: string;
}
/** 引擎当前账号可用的模型（跑一次 CLI，3～8 秒）。后端缓存 30 分钟，`refresh` 强制重新取；取不到返回空列表。 */
export const listEngineModels = (engine: Engine, refresh = false) => invoke<ModelOption[]>("list_engine_models", { engine, refresh });
export const envFix = (id: string) => invoke<void>("env_fix", { id });

export interface RawLog {
  stdout: string;
  stderr: string;
}
export const getRawLog = (runId: string) => invoke<RawLog>("get_raw_log", { runId });

export interface TemplateInfo {
  name: string;
  builtin: boolean;
  modified: boolean;
  /** 界面显示的名称（内置固定；自建取用户填的中文名，旧数据没有时等于 name） */
  title?: string;
  description?: string;
  /** 正在用这份模板的机器人名称 */
  used_by?: string[];
}
/** 模板键 → 中文名称，listTemplates 每次刷新；给只拿得到模板键的地方（概览、向导完成页）显示名称用。 */
export const templateTitles = new Map<string, string>();
export const listTemplates = async () => {
  const list = await invoke<TemplateInfo[]>("list_templates");
  for (const t of list) if (t.title) templateTitles.set(t.name, t.title);
  return list;
};
/** 新建自建模板，返回模板键。 */
export const createTemplate = (title: string, description: string, content: string) =>
  invoke<string>("create_template", { title, description, content });
export const updateTemplateMeta = (name: string, title: string, description: string) =>
  invoke<void>("update_template_meta", { name, title, description });
export const deleteTemplate = (name: string) => invoke<void>("delete_template", { name });
/** 用本机 Claude Code / Codex 按描述起草一份模板正文（几十秒）。 */
export const draftTemplate = (description: string) => invoke<string>("draft_template", { description });
export const getTemplate = (name: string) => invoke<string>("get_template", { name });
export const saveTemplate = (name: string, content: string) => invoke<void>("save_template", { name, content });
export const resetTemplate = (name: string) => invoke<void>("reset_template", { name });

export interface ImportPreview {
  projects: string[];
  dbs: string[];
  templates: string[];
  skills: string[];
  bots: { name: string; app_id: string }[];
}
export interface ImportSelect {
  projects: string[];
  dbs: string[];
  templates: string[];
  skills: string[];
}
export const exportConfig = (path: string) => invoke<void>("export_config", { path });

const JSON_FILTER = [{ name: "Beetle 配置", extensions: ["json"] }];

/** 弹出系统「另存为」窗口选导出位置；取消返回 null。浏览器开发模式下直接给一个示例路径。 */
export async function pickExportPath(defaultName = "beetle-config.json"): Promise<string | null> {
  if (import.meta.env.DEV && isDevMock()) return `D:/${defaultName}`;
  const { save } = await import("@tauri-apps/plugin-dialog");
  return save({ title: "导出配置", defaultPath: defaultName, filters: JSON_FILTER });
}

/** 弹出系统选文件窗口选要导入的配置文件；取消返回 null。 */
export async function pickImportFile(): Promise<string | null> {
  if (import.meta.env.DEV && isDevMock()) return "D:/beetle-config.json";
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({ title: "选择同事分享的配置文件", multiple: false, directory: false, filters: JSON_FILTER });
  return typeof picked === "string" ? picked : null;
}
export const previewImport = (path: string) => invoke<ImportPreview>("preview_import", { path });
export const applyImport = (path: string, select: ImportSelect) => invoke<void>("apply_import", { path, select });

export interface LegacyInfo {
  found: boolean;
  app_id?: string;
  groups: { chat_id: string; name: string; doc_url: string }[];
  projects: string[];
  bridge_running: boolean;
  task_enabled: boolean;
}
export const detectLegacy = () => invoke<LegacyInfo>("detect_legacy");
export const migrateLegacy = (stopBridge: boolean) =>
  invoke<{ bot_id: string; warnings: string[] }>("migrate_legacy", { stopBridge });

export const importLocalSkill = (dir: string) => invoke<SkillInfo>("import_local_skill", { dir });

// ───────────── 技能中心（src-tauri/src/catalog.rs）：本产品自己做的技能，安装到本机 Claude Code / Codex / Antigravity / dsh ─────────────
export type SkillTarget = "claude" | "codex" | "agy" | "dsh";
export const SKILL_TARGETS: { id: SkillTarget; label: string }[] = [
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "agy", label: "Antigravity" },
  { id: "dsh", label: "DeepSeek（dsh）" },
];
export interface CatalogEntry {
  name: string;
  display_name: string;
  description: string;
  version: string;
  /** 环境检查项 id：python / node / lark_cli / git */
  requires: string[];
  /** 本客户端安装的版本；没装为 null */
  installed: Record<SkillTarget, string | null>;
  update_available: Record<SkillTarget, boolean>;
}
export const catalogList = () => invoke<CatalogEntry[]>("catalog_list");
export const catalogInstall = (name: string, targets: SkillTarget[]) => invoke<void>("catalog_install", { name, targets });
export const catalogUninstall = (name: string, target: SkillTarget) => invoke<void>("catalog_uninstall", { name, target });
/** 把当前项目 / 数据源设置写进已安装的技能，返回刷新了几处。 */
export const catalogRefreshConfig = () => invoke<number>("catalog_refresh_config");
/** 技能目录里的一项（src-tauri/src/commands_catalog_view.rs）：先序排列，目录紧跟着它的子项。 */
export interface CatalogFile {
  /** 相对技能目录，正斜杠 */
  path: string;
  name: string;
  size: number;
  is_dir: boolean;
  /** 0 = 第一层 */
  depth: number;
}
export interface CatalogFileContent {
  path: string;
  size: number;
  /** 二进制或超过 512KB 时为 null */
  content: string | null;
  binary: boolean;
  too_large: boolean;
}
export const catalogFiles = (name: string) => invoke<CatalogFile[]>("catalog_files", { name });
export const catalogReadFile = (name: string, path: string) => invoke<CatalogFileContent>("catalog_read_file", { name, path });

export type AppearanceMode = "dark" | "light" | "system";
export type Accent = "vermilion" | "green" | "blue" | "indigo" | "purple" | "orange" | "teal";
export interface Appearance {
  mode: AppearanceMode;
  accent: Accent;
}
export const getAppearance = () => invoke<Appearance>("get_appearance");
export const setAppearance = (appearance: Appearance) => invoke<void>("set_appearance", { appearance });

/** 设置页「运行」：代理、代码缓存目录、日志保留天数、PR 检出目录保留天数（空 = 默认）。 */
export interface RuntimeSettings {
  proxy: string | null;
  code_cache_dir: string | null;
  log_retention_days: number;
  /** 代码审查检出的 PR 目录多少天没用就自动删 */
  pr_retention_days: number;
}
export interface RuntimeSettingsView extends RuntimeSettings {
  default_code_cache_dir: string;
  min_retention_days: number;
  max_retention_days: number;
  min_pr_retention_days: number;
  max_pr_retention_days: number;
}
export const getRuntimeSettings = () => invoke<RuntimeSettingsView>("get_runtime_settings");
export const setRuntimeSettings = (settings: RuntimeSettings) => invoke<void>("set_runtime_settings", { settings });

export interface BotStats {
  today_runs: number;
  today_replied: number;
  /** 0–1 */
  success_rate: number;
  avg_duration_ms: number;
}
export const botStats = (botId: string) => invoke<BotStats>("bot_stats", { botId });

// ───────────── 数据统计（src-tauri/src/commands_stats.rs） ─────────────
export type StatsRange = "today" | "7d" | "30d";
export interface StatsTotals {
  runs: number;
  replied: number;
  failed: number;
  timeout: number;
  cancelled: number;
  /** 还在排队 / 运行中 */
  active: number;
  /** 已出结果（回复 + 失败 + 超时），成功率的分母 */
  settled: number;
  /** 0–1 */
  success_rate: number;
  /** 仅已回复的运行 */
  avg_duration_ms: number;
  p90_duration_ms: number;
  sql_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  /** 四类合计 */
  total_tokens: number;
  /** 只有 Claude 给金额，美元 */
  cost_usd: number;
  /** 有 token 记录的运行数 */
  runs_with_usage: number;
}
export interface StatsDay {
  /** MM-DD */
  day: string;
  start_ms: number;
  runs: number;
  replied: number;
  failed: number;
  timeout: number;
  tokens: number;
}
export interface StatsBotRow {
  bot_id: string;
  name: string;
  runs: number;
  replied: number;
  success_rate: number;
  avg_duration_ms: number;
  sql_count: number;
  total_tokens: number;
  cost_usd: number;
}
export interface StatsModelRow {
  engine: Engine | string;
  /** null = 没指定模型（引擎默认） */
  model: string | null;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_tokens: number;
  cost_usd: number;
}
export interface StatsNamedCount {
  key: string;
  name: string;
  runs: number;
}
/** 按群（私聊按会话）的 token 消耗；私聊的 name 是「私聊 · 对方」 */
export interface StatsGroupTokens {
  key: string;
  name: string;
  runs: number;
  total_tokens: number;
  cost_usd: number;
}
export interface StatsOverview {
  range: StatsRange;
  bot_id: string | null;
  start_ms: number;
  end_ms: number;
  totals: StatsTotals;
  /** 上一周期（同样天数、往前平移、截止到同一时刻） */
  previous: StatsTotals;
  daily: StatsDay[];
  by_bot: StatsBotRow[];
  by_group: StatsNamedCount[];
  by_sender: StatsNamedCount[];
  by_engine: { engine: Engine | string; runs: number }[];
  failure_reasons: { reason: string; count: number }[];
  /** 0–23 点每小时运行数 */
  hourly: number[];
  /** 按模型的 token 消耗，合计倒序 */
  by_model: StatsModelRow[];
  /** 按群的 token 消耗 Top 10（老版本后端没有这一项） */
  by_group_tokens?: StatsGroupTokens[];
}
/** `botId` 为 null = 全部机器人。 */
export const statsOverview = (range: StatsRange, botId: string | null) => invoke<StatsOverview>("stats_overview", { range, botId });

// ───────────── 自动更新 ─────────────
/** 更新状态：后端启动后检查一次、之后每 30 分钟检查 GitHub Release。 */
export interface UpdateStatus {
  current: string;
  available: string | null;
  notes: string | null;
  checked_at: number | null;
  error: string | null;
}
export const updateStatus = () => invoke<UpdateStatus>("update_status");
export const checkUpdate = () => invoke<UpdateStatus>("check_update");
/** 下载安装新版本，成功后客户端自动重启（这个调用一般不会返回）。 */
/** 下载新版本；有任务在跑会等它们结束再安装重启（期间推 update-waiting）。 */
export const installUpdate = () => invoke<void>("install_update");
/** 已下载、在等任务时：不等了，马上安装重启（正在跑的任务会中断）。 */
export const installUpdateNow = () => invoke<void>("install_update_now");
/** 已下载、在等任务跑完：active = 还在排队 / 运行的任务数（0 = 开始安装）。 */
export const onUpdateWaiting = (cb: (p: { active: number }) => void): Promise<UnlistenFn> =>
  listen<{ active: number }>("update-waiting", (e) => cb(e.payload));
export const onUpdateAvailable = (cb: (s: UpdateStatus) => void): Promise<UnlistenFn> =>
  listen<UpdateStatus>("update-available", (e) => cb(e.payload));
/** 下载进度（字节）；total 未知时为 null。 */
export const onUpdateProgress = (cb: (p: { downloaded: number; total: number | null }) => void): Promise<UnlistenFn> =>
  listen<{ downloaded: number; total: number | null }>("update-progress", (e) => cb(e.payload));

/** 客户端版本号（tauri.conf.json 的 version）。 */
export const getAppVersion = async (): Promise<string> => {
  if (isDevMock()) return "0.1.0-dev";
  const { getVersion } = await import("@tauri-apps/api/app");
  return getVersion();
};

// ───────────── 窗口（自绘标题栏） ─────────────
// 关闭 = 触发 CloseRequested，后端 tray.rs 拦截后隐藏到托盘。
async function currentWindow() {
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  return getCurrentWindow();
}
export const windowMinimize = async () => {
  if (isDevMock()) return;
  await (await currentWindow()).minimize();
};
export const windowToggleMaximize = async () => {
  if (isDevMock()) return;
  await (await currentWindow()).toggleMaximize();
};
export const windowClose = async () => {
  if (isDevMock()) return;
  await (await currentWindow()).close();
};

// ───────────── 事件 ─────────────
export interface BotStateEvent {
  bot_id: string;
  state: BotState;
}

export const onBotState = (cb: (e: BotStateEvent) => void): Promise<UnlistenFn> =>
  listen<BotStateEvent>("bot-state", (e) => cb(e.payload));
export const onRunUpdated = (cb: (run: RunRecord) => void): Promise<UnlistenFn> =>
  listen<{ run: RunRecord }>("run-updated", (e) => cb(e.payload.run));
export const onRunStep = (cb: (step: StepRecord) => void): Promise<UnlistenFn> =>
  listen<{ step: StepRecord }>("run-step", (e) => cb(e.payload.step));
export const onEnvInstallLog = (cb: (e: { id: string; line: string }) => void): Promise<UnlistenFn> =>
  listen<{ id: string; line: string }>("env-install-log", (e) => cb(e.payload));
export const onEnvInstallDone = (cb: (e: { id: string; ok: boolean; message: string }) => void): Promise<UnlistenFn> =>
  listen<{ id: string; ok: boolean; message: string }>("env-install-done", (e) => cb(e.payload));

// ───────────── 文案 ─────────────
export function stateText(s: BotState): string {
  switch (s.kind) {
    case "stopped":
      return "已停止";
    case "connecting":
      return "连接中";
    case "running":
      return "运行中";
    case "error":
      return "异常";
  }
}

export const RUN_STATUS_TEXT: Record<RunStatus, string> = {
  queued: "排队中",
  running: "运行中",
  replied: "已回复",
  failed: "失败",
  timeout: "超时",
  cancelled: "已取消",
};

/** 事件订阅的清理：组件卸载时调用，订阅还没建好（Promise 未返回）也能正确取消。 */
export function subscribe(...subs: Promise<UnlistenFn>[]): () => void {
  let cancelled = false;
  const fns: UnlistenFn[] = [];
  subs.forEach((p) =>
    p.then((fn) => {
      if (cancelled) fn();
      else fns.push(fn);
    }),
  );
  return () => {
    cancelled = true;
    fns.forEach((fn) => fn());
  };
}

// ───────────── 分身 ─────────────
// 类型对应 src-tauri/src/store/avatar_config.rs 和 src-tauri/src/avatar/store.rs 的 serde 输出（snake_case）。
export type AvatarMode = "off" | "assist" | "auto";
export type GitPlatform = "gitee" | "github" | "gitlab";
export type CredSource = { type: "keyring" } | { type: "env"; name: string };
export type ItemStatus =
  | "processing"
  | "pending"
  | "auto_sent"
  | "sent"
  | "ignored"
  | "self_replied"
  | "failed"
  | "send_error";

export interface AvatarCategory {
  key: string;
  name: string;
  desc: string;
  auto: boolean;
  locked: boolean;
}
export interface AvatarUser {
  union_id: string;
  name: string;
}
export interface AvatarGroup {
  chat_id: string;
  name: string;
}
export interface GitCredential {
  platform: GitPlatform;
  host: string;
  source: CredSource;
}
export interface AvatarAbilities {
  write: boolean;
  code_mr: boolean;
  git_credentials: GitCredential[];
}
export interface AvatarConfig {
  bot: Bot;
  main_skill: string;
  mode: AvatarMode;
  watch_p2p: boolean;
  watch_at_me: boolean;
  groups: AvatarGroup[];
  /** 不处理名单。前端人员搜索只拿得到 open_id（ou_），先存进 union_id 字段；
   *  后端 avatar_save_config 保存时负责把 ou_ 换成真正的 union_id（名单只按 union_id 比对）。 */
  ignore_users: AvatarUser[];
  abilities: AvatarAbilities;
  categories: AvatarCategory[];
  hard_keywords: string[];
  min_confidence: number;
  /** 自动化开关（老配置没有时按「要确认」处理） */
  automations?: AvatarAutomations;
  /** 自动忽略不需要回复的消息（老配置没有时用默认） */
  ignore?: AvatarIgnore;
}
/** 交给 AI 判断的「不用回复」规则 */
export interface IgnoreRule {
  text: string;
  enabled: boolean;
}
export interface AvatarIgnore {
  /** 整条消息就是这些短语时直接忽略，不跑 AI */
  phrases: string[];
  /** 符合任一条（启用的）就忽略，由 AI 判断 */
  rules: IgnoreRule[];
}
/** 自动化档位：关 / 要确认 / 自动 */
export type AutoLevel = "off" | "confirm" | "auto";
export interface AvatarAutomations {
  /** 审查准入后合并 PR */
  merge_pr: AutoLevel;
  /** 没审查时回复先提审 */
  ask_review: AutoLevel;
}
/** 事项上挂的 PR 自动化。kind：merge 等你合并 / merged 已合并 / ask_review 回复先提审 / blocked 审查没过 / note 其它情况 */
export interface PrAction {
  url: string;
  label: string;
  head_sha: string;
  kind: "merge" | "merged" | "ask_review" | "blocked" | "note";
  note: string;
}
export interface AvatarItem {
  id: string;
  run_id: string | null;
  chat_id: string;
  chat_name: string;
  /** p2p | group */
  chat_type: string;
  sender_union_id: string;
  sender_name: string;
  msg_text: string;
  /** 消息到达时间（毫秒） */
  received_at: number;
  category: string | null;
  confidence: number | null;
  conclusion: string;
  draft: string;
  final_text: string;
  edited: boolean;
  status: ItemStatus;
  reason: string;
  sent_msg_id: string | null;
  decided_at: number | null;
  created_at: number;
  writes: string[];
  root_msg_id: string;
  /** 消息里每个 PR 一条（请你合并 PR 时） */
  pr_actions?: PrAction[];
}
export interface AvatarStats {
  pending: number;
  oldest_pending_ms: number | null;
  auto_sent_today: number;
  /** [分类 key, 数量] */
  auto_by_category: [string, number][];
  done_today: number;
  sent_after_confirm_today: number;
  ignored_today: number;
  avg_process_ms: number | null;
  edited_today: number;
}
export interface AvatarStatus {
  running: boolean;
  mode: AvatarMode;
  bot_connected: boolean;
  poll_error: string | null;
  missing_scopes: string[];
}

export const avatarGetConfig = () => invoke<AvatarConfig | null>("avatar_get_config");
export const avatarSaveConfig = (cfg: AvatarConfig, attempt?: string | null) =>
  invoke<void>("avatar_save_config", { cfg, attempt: attempt ?? null });
export const avatarSetMode = (mode: AvatarMode) => invoke<void>("avatar_set_mode", { mode });
export const avatarStatus = () => invoke<AvatarStatus>("avatar_status");
export const avatarStats = () => invoke<AvatarStats>("avatar_stats");
/** tab：后端约定的列表分类（pending / running / done / ignored）；before：翻页游标（created_at 毫秒，取 created_at 小于它的，按 created_at 倒序）。 */
export const avatarList = (tab: string, before?: number | null) =>
  invoke<AvatarItem[]>("avatar_list", { tab, before: before ?? null });
export const avatarGet = (id: string) => invoke<[AvatarItem, StepRecord[]] | null>("avatar_get", { id });
export const avatarSend = (id: string, text: string) => invoke<AvatarItem>("avatar_send", { id, text });
/** 合并审查准入的 PR，成功后发出回复（text 为空只合并）。 */
export const avatarMerge = (id: string, text: string) => invoke<AvatarItem>("avatar_merge", { id, text });
export const avatarIgnore = (id: string) => invoke<void>("avatar_ignore", { id });
export const avatarSelfReply = (id: string) => invoke<void>("avatar_self_reply", { id });
export const avatarSetCategoryAuto = (key: string, auto: boolean) =>
  invoke<void>("avatar_set_category_auto", { key, auto });
export const avatarSaveGitKey = (platform: GitPlatform, host: string, key: string) =>
  invoke<void>("avatar_save_git_key", { platform, host, key });
/** 返回问题列表，空 = 全部正常。 */
export const avatarCheckCreds = () => invoke<string[]>("avatar_check_creds");
/** 返回 [姓名, 缺的权限]。 */
export const avatarCheckIdentity = () => invoke<[string, string[]]>("avatar_check_identity");
/** 发送人姓名和头像（avatar 为 72 像素头像地址，查不到为空）。 */
export interface UserProfile {
  name: string;
  avatar: string;
}
export const avatarUserProfile = (id: string) => invoke<UserProfile>("avatar_user_profile", { id });

export const onAvatarItem = (cb: (item: AvatarItem) => void): Promise<UnlistenFn> =>
  listen<AvatarItem>("avatar-item-updated", (e) => cb(e.payload));
export const onAvatarStatus = (cb: (s: AvatarStatus) => void): Promise<UnlistenFn> =>
  listen<AvatarStatus>("avatar-status", (e) => cb(e.payload));
