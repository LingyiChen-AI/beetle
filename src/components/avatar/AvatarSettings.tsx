// 分身设置（照原型 docs/mockups/avatar.html#set），外加「分身能做什么」：写操作、代码 / MR 和 Git 凭据。
// 这里也导出向导共用的几块：选 skill、盯哪些消息、模式卡片、飞书身份检查。
import { ArrowLeft, Check, ChevronLeft, ChevronRight, CircleAlert, CircleCheck, Copy, Download, Hash, KeyRound, LoaderCircle, Plus, Puzzle, RefreshCw, Save, Search, ShieldAlert, Trash2, User, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import {
  avatarCheckCreds,
  avatarCheckIdentity,
  avatarSaveConfig,
  avatarSaveGitKey,
  errText,
  importLocalSkill,
  larkUsers,
  listLocalSkills,
  listSkills,
  type AutoLevel,
  type AvatarAutomations,
  type AvatarCategory,
  type AvatarConfig,
  type AvatarGroup,
  type AvatarMode,
  type AvatarStatus,
  type AvatarUser,
  type GitCredential,
  type GitPlatform,
  type LocalSkill,
  type SkillInfo,
} from "../../api";
import { PageHead, Switch, useToast } from "../common";
import { PersonPicker, type PersonHit } from "../pages/PersonPicker";
import { skillIcon } from "../skills/shared";
import { Checkbox, Modal, Segmented, Select, TextInput, useConfirm } from "../ui";
import IgnoreFields, { DEFAULT_IGNORE } from "./IgnoreFields";

// ───────────── 共用：选 skill ─────────────

/** 去重保序。bot.skills = 主 skill + 其它（保存时用）。 */
export const uniqSkills = (names: string[]) => names.filter((n, i) => !!n && names.indexOf(n) === i);

/** 主 skill 单选、其它多选，都从 listSkills()（内置 + 已导入，workspace 能装的）里选；
 *  本机 ~/.claude/skills、~/.codex/skills 里有但还没导入的，单独列出来，点「导入」后刷新并自动勾上。
 *  others 不含主 skill。 */
export function SkillPick({
  main,
  others,
  onMain,
  onOthers,
}: {
  main: string;
  others: string[];
  onMain: (name: string) => void;
  onOthers: (names: string[]) => void;
}) {
  const toast = useToast();
  const [skills, setSkills] = useState<SkillInfo[] | null>(null);
  const [local, setLocal] = useState<LocalSkill[]>([]);
  const [importing, setImporting] = useState<string | null>(null);

  const load = useCallback(async () => {
    const [list, loc] = await Promise.all([listSkills().catch(() => [] as SkillInfo[]), listLocalSkills().catch(() => [] as LocalSkill[])]);
    setSkills(list);
    setLocal(loc);
  }, []);
  useEffect(() => {
    void load();
  }, [load]);

  // 本机有、还没导入的（Claude Code 和 Codex 里同名的只列一次）
  const notImported = useMemo(() => {
    const have = new Set((skills ?? []).map((s) => s.name));
    const seen = new Set<string>();
    const out: LocalSkill[] = [];
    for (const s of local) {
      if (have.has(s.name) || seen.has(s.name)) continue;
      seen.add(s.name);
      out.push(s);
    }
    return out;
  }, [skills, local]);

  const pickMain = (name: string) => {
    onMain(name);
    onOthers(others.filter((x) => x !== name));
  };
  const toggle = (name: string, on: boolean) => onOthers(on ? uniqSkills([...others, name]) : others.filter((x) => x !== name));

  // 支持 #…&skillpick=1 打开时直接弹出选择框（便于截图核对）
  const [open, setOpen] = useState(() => new URLSearchParams(window.location.hash.replace(/^#/, "")).has("skillpick"));
  const [tab, setTab] = useState<"avail" | "local">("avail");
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(0);

  const q = query.trim().toLowerCase();
  const hit = (name: string, display: string, desc: string) => !q || `${name} ${display} ${desc}`.toLowerCase().includes(q);
  const availShown = (skills ?? []).filter((s) => hit(s.name, s.display_name, s.description));
  const localShown = notImported.filter((s) => hit(s.name, "", s.description));
  const total = tab === "avail" ? availShown.length : localShown.length;
  const pages = Math.max(1, Math.ceil(total / SKILL_PAGE));
  const cur = Math.min(page, pages - 1);

  const importOne = async (s: LocalSkill) => {
    if (!s.dir) return;
    setImporting(s.name);
    try {
      const got = await importLocalSkill(s.dir);
      const list = await listSkills().catch(() => [] as SkillInfo[]);
      setSkills(list);
      setLocal(await listLocalSkills().catch(() => [] as LocalSkill[]));
      // 导入后自动勾上；还没选主 skill 时直接设成主 skill
      if (!main) onMain(got.name);
      else if (got.name !== main) onOthers(uniqSkills([...others, got.name]));
      // 跳到「可用」里它所在的那一页，让人看到已经勾上
      const idx = list.findIndex((x) => x.name === got.name);
      setTab("avail");
      setQuery("");
      setPage(idx < 0 ? 0 : Math.floor(idx / SKILL_PAGE));
      toast(`已导入「${got.display_name || got.name}」`);
    } catch (e) {
      toast(`导入失败：${errText(e)}`, "err");
    } finally {
      setImporting(null);
    }
  };

  if (skills === null)
    return (
      <div className="av-muted flex items-center gap-2" style={{ fontSize: 12 }}>
        <LoaderCircle className="spin" style={{ width: 14, height: 14 }} />
        正在读取 skill…
      </div>
    );

  const info = (name: string) => skills.find((s) => s.name === name);
  const mainInfo = main ? info(main) : undefined;
  const openPicker = () => {
    setTab("avail");
    setQuery("");
    setPage(0);
    setOpen(true);
  };

  return (
    <div className="grid" style={{ gap: 10 }} data-testid="avatar-skill-summary">
      {main ? (
        <SkillCard name={main} display={mainInfo?.display_name} desc={mainInfo?.description} badge={<span className="chip av-c-acc">主 skill</span>} />
      ) : (
        <div className="av-muted" style={{ fontSize: 12 }}>
          还没选主 skill。主 skill 决定分身回复的口吻，一般选代表你本人的那个。
        </div>
      )}
      {others.length > 0 && (
        <div className="flex flex-wrap items-center gap-1">
          <span className="av-dim" style={{ fontSize: 12, marginRight: 4 }}>
            其它
          </span>
          {others.map((n) => (
            <span key={n} className="chip c-mut">
              {info(n)?.display_name || n}
              <button type="button" className="av-chip-x" aria-label={`不用 ${n}`} onClick={() => toggle(n, false)}>
                <X />
              </button>
            </span>
          ))}
        </div>
      )}
      <div className="flex items-center gap-2">
        <button type="button" className="btn btn-sm tr" onClick={openPicker}>
          <Puzzle />
          {main ? "更换 / 添加 skill" : "选择 skill"}
        </button>
        <span className="av-dim" style={{ fontSize: 12 }}>
          {skills.length} 个可用{notImported.length > 0 ? ` · 本机还有 ${notImported.length} 个可导入` : ""}
        </span>
      </div>

      {open && (
        <Modal
          title="选择 skill"
          icon={Puzzle}
          subtitle="主 skill 决定回复的口吻，只能选一个；其它 skill 给分身补充能力，可以多选"
          width={880}
          height="min(720px, calc(100vh - 80px))"
          onClose={() => setOpen(false)}
          footer={
            <>
              <span className="av-dim flex-1" style={{ fontSize: 12 }}>
                已选 {(main ? 1 : 0) + others.length} 个{main ? `，主 skill：${mainInfo?.display_name || main}` : "，还没选主 skill"}
              </span>
              <button type="button" className="btn btn-pri tr" onClick={() => setOpen(false)}>
                <Check />
                完成
              </button>
            </>
          }
        >
          <div className="flex items-center gap-2" style={{ marginBottom: 12 }}>
            <Segmented
              ariaLabel="skill 来源"
              value={tab}
              onChange={(v) => {
                setTab(v);
                setPage(0);
              }}
              options={[
                { value: "avail", label: `可用（${skills.length}）` },
                ...(notImported.length > 0 ? [{ value: "local" as const, label: `本机可导入（${notImported.length}）` }] : []),
              ]}
            />
            <span className="flex-1" />
            <div style={{ width: 240 }}>
              <TextInput
                inputSize="sm"
                icon={Search}
                placeholder="搜索名字或说明"
                aria-label="搜索 skill"
                value={query}
                onChange={(e) => {
                  setQuery(e.target.value);
                  setPage(0);
                }}
              />
            </div>
          </div>
          {tab === "local" && <div className="av-dim" style={{ fontSize: 12, marginBottom: 10 }}>这些在本机 Claude Code / Codex 里装过，导入到 Beetle 后才能给分身用。</div>}

          {tab === "avail" ? (
            <div className="grid grid-cols-2" style={{ gap: 12 }} data-testid="avatar-skills">
              {availShown.slice(cur * SKILL_PAGE, (cur + 1) * SKILL_PAGE).map((s) => {
                const isMain = s.name === main;
                const used = isMain || others.includes(s.name);
                return (
                  <SkillCard
                    key={s.name}
                    name={s.name}
                    display={s.display_name}
                    desc={s.description}
                    on={used}
                    badge={isMain ? <span className="chip av-c-acc">主 skill</span> : undefined}
                    actions={
                      <>
                        <Checkbox checked={used} disabled={isMain} ariaLabel={`用 ${s.name}`} label="使用" onChange={(on) => toggle(s.name, on)} />
                        <span className="flex-1" />
                        {isMain ? (
                          <span className="chip av-c-acc" role="radio" aria-checked aria-label={s.name}>
                            <Check />
                            主 skill
                          </span>
                        ) : (
                          <button type="button" className="btn btn-sm btn-ghost tr" role="radio" aria-checked={false} aria-label={s.name} title="设成主 skill（决定回复的口吻）" onClick={() => pickMain(s.name)}>
                            设为主 skill
                          </button>
                        )}
                      </>
                    }
                  />
                );
              })}
              {availShown.length === 0 && (
                <div className="av-muted" style={{ fontSize: 12, gridColumn: "1 / -1" }}>
                  {skills.length === 0 ? "还没有可用的 skill，先导入本机的，或去「技能中心」安装。" : "没有匹配的 skill。"}
                </div>
              )}
            </div>
          ) : (
            <div className="grid grid-cols-2" style={{ gap: 12 }} data-testid="avatar-local-skills">
              {localShown.slice(cur * SKILL_PAGE, (cur + 1) * SKILL_PAGE).map((s) => (
                <SkillCard
                  key={s.name}
                  name={s.name}
                  desc={s.description}
                  actions={
                    <>
                      <span className="av-dim" style={{ fontSize: 11.5 }}>
                        来自 {s.location === "codex" ? "Codex" : "Claude Code"}
                      </span>
                      <span className="flex-1" />
                      <button type="button" className="btn btn-sm tr" aria-label={`导入 ${s.name}`} disabled={!s.dir || importing !== null} onClick={() => void importOne(s)}>
                        {importing === s.name ? <LoaderCircle className="spin" /> : <Download />}
                        导入
                      </button>
                    </>
                  }
                />
              ))}
              {localShown.length === 0 && <div className="av-muted" style={{ fontSize: 12, gridColumn: "1 / -1" }}>没有匹配的 skill。</div>}
            </div>
          )}

          {pages > 1 && (
            <div className="flex items-center justify-center gap-2" style={{ marginTop: 14 }} data-testid="avatar-skill-pager">
              <button type="button" className="btn btn-sm btn-ghost tr" aria-label="上一页" disabled={cur === 0} onClick={() => setPage(cur - 1)}>
                <ChevronLeft />
              </button>
              <span className="av-dim mono" style={{ fontSize: 12 }}>
                {cur + 1} / {pages}
              </span>
              <button type="button" className="btn btn-sm btn-ghost tr" aria-label="下一页" disabled={cur >= pages - 1} onClick={() => setPage(cur + 1)}>
                <ChevronRight />
              </button>
            </div>
          )}
        </Modal>
      )}
    </div>
  );
}

/** 弹窗每页几张卡片（两列四行） */
const SKILL_PAGE = 8;

/** 照技能中心的卡片：图标块 + 名字 + 英文名 + 说明（最多三行，悬停看全文）+ 底部操作 */
function SkillCard({ name, display, desc, badge, actions, on }: { name: string; display?: string; desc?: string; badge?: ReactNode; actions?: ReactNode; on?: boolean }) {
  const Icon = skillIcon(name);
  return (
    <div className={`card av-skcard ${on ? "on" : ""}`} data-testid={`avatar-skill-${name}`}>
      <div className="av-skcard-main">
        <div className="tile">
          <Icon style={{ width: 18, height: 18, color: "var(--accent-text)" }} />
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="truncate" style={{ fontWeight: 600 }}>
              {display || name}
            </span>
            {badge}
          </div>
          {display && display !== name && (
            <div className="mono" style={{ color: "var(--dim)", fontSize: 11 }}>
              {name}
            </div>
          )}
          <div className="av-skcard-desc" title={desc || undefined}>
            {desc || "没有说明"}
          </div>
        </div>
      </div>
      {actions && <div className="av-skcard-act">{actions}</div>}
    </div>
  );
}

// ───────────── 共用：盯哪些消息 ─────────────

type Watch = Pick<AvatarConfig, "watch_p2p" | "watch_at_me" | "groups" | "ignore_users">;

const searchPeople = async (q: string): Promise<PersonHit[]> => (await larkUsers(q)).map((u) => ({ id: u.open_id, name: u.name, sub: u.department }));

export function WatchFields({ value, onChange, wizard }: { value: Watch; onChange: (patch: Partial<Watch>) => void; wizard?: boolean }) {
  const [adding, setAdding] = useState(false);
  const [chatId, setChatId] = useState("");
  const [chatName, setChatName] = useState("");
  const [addingUser, setAddingUser] = useState(false);

  const addGroup = () => {
    const id = chatId.trim();
    if (!id) return;
    const g: AvatarGroup = { chat_id: id, name: chatName.trim() || id };
    onChange({ groups: [...value.groups.filter((x) => x.chat_id !== id), g] });
    setChatId("");
    setChatName("");
    setAdding(false);
  };
  const addUser = (u: AvatarUser) => {
    // 名单按 union_id 比对；这里存的是人员搜索给的 id，后端保存时负责换成 union_id
    if (!value.ignore_users.some((x) => x.union_id === u.union_id)) onChange({ ignore_users: [...value.ignore_users, u] });
    setAddingUser(false);
  };

  return (
    <div>
      <div className="av-fl">
        <span className="lb">私聊我的</span>
        <span className="vv">
          <Switch on={value.watch_p2p} label="私聊我的" showText={false} onChange={(on) => onChange({ watch_p2p: on })} />
          <span className="av-dim" style={{ fontSize: 12 }}>全部私聊</span>
        </span>
      </div>
      <div className="av-fl">
        <span className="lb">群里 @我的</span>
        <span className="vv">
          <Switch on={value.watch_at_me} label="群里 @我的" showText={false} onChange={(on) => onChange({ watch_at_me: on })} />
          <span className="av-dim" style={{ fontSize: 12 }}>{wizard ? "把分身机器人拉进这些群：" : "分身机器人所在的群"}</span>
        </span>
      </div>
      <div className="av-fl">
        <span className="lb">只盯这些群</span>
        <span className="vv" data-testid="avatar-groups">
          {value.groups.map((g) => (
            <span key={g.chat_id} className="chip" title={g.chat_id}>
              <Hash />
              {g.name}
              <button type="button" className="lnk av-x" aria-label={`移除群 ${g.name}`} onClick={() => onChange({ groups: value.groups.filter((x) => x.chat_id !== g.chat_id) })}>
                <X />
              </button>
            </span>
          ))}
          {adding ? (
            <span className="flex items-center gap-2">
              <input
                className="inp mono ui-sm"
                style={{ width: 200 }}
                aria-label="群 chat_id"
                placeholder="oc_ 开头，在群设置里复制"
                value={chatId}
                autoFocus
                onChange={(e) => setChatId(e.target.value.trim())}
                onKeyDown={(e) => e.key === "Enter" && addGroup()}
              />
              <input
                className="inp ui-sm"
                style={{ width: 140 }}
                aria-label="群名称"
                placeholder="群名称（可选）"
                value={chatName}
                onChange={(e) => setChatName(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && addGroup()}
              />
              <button type="button" className="btn btn-sm btn-pri tr" disabled={!chatId} onClick={addGroup}>
                <Check />
                添加
              </button>
              <button type="button" className="btn btn-sm btn-ghost tr" onClick={() => setAdding(false)}>
                取消
              </button>
            </span>
          ) : (
            <button type="button" className="btn btn-sm tr" onClick={() => setAdding(true)}>
              <Plus />
              加群
            </button>
          )}
        </span>
      </div>
      <div className="av-fl">
        <span className="lb">不处理</span>
        <span className="vv" data-testid="avatar-ignore-users">
          {value.ignore_users.map((u) => (
            <span key={u.union_id} className="chip">
              <User />
              {u.name}
              <button type="button" className="lnk av-x" aria-label={`移除 ${u.name}`} onClick={() => onChange({ ignore_users: value.ignore_users.filter((x) => x.union_id !== u.union_id) })}>
                <X />
              </button>
            </span>
          ))}
          {addingUser ? (
            <span style={{ width: 240 }}>
              <PersonPicker id="avatar-ignore-pick" value={null} search={searchPeople} onChange={(v) => v && addUser({ union_id: v.id, name: v.name })} />
            </span>
          ) : (
            <button type="button" className="btn btn-sm tr" onClick={() => setAddingUser(true)}>
              <Plus />
              加人
            </button>
          )}
          <span className="av-dim" style={{ fontSize: 12 }}>{wizard ? "比如你的上级，只提醒不代回" : "这些人的消息只提醒，不代回"}</span>
        </span>
      </div>
    </div>
  );
}

// ───────────── 共用：模式卡片 ─────────────

export function ModeCards({ value, onChange, options }: { value: AvatarMode; onChange: (m: AvatarMode) => void; options: { value: AvatarMode; title: string; desc: string }[] }) {
  return (
    <div className="av-modes" role="radiogroup" aria-label="模式">
      {options.map((o) => (
        <button key={o.value} type="button" role="radio" aria-checked={value === o.value} aria-label={o.title} className={`opt tr av-mc ${value === o.value ? "on" : ""}`} onClick={() => onChange(o.value)}>
          <span className="tt">
            <span className={`av-dot ${o.value}`} />
            {o.title}
          </span>
          <span className="p">{o.desc}</span>
        </button>
      ))}
    </div>
  );
}

const SETTING_MODES = [
  { value: "off" as const, title: "关闭", desc: "不看消息、不处理。" },
  { value: "assist" as const, title: "辅助（半自动）", desc: "处理完先给你看，你改完点发送。下面设成「自动发」的类型直接发。" },
  { value: "auto" as const, title: "托管", desc: "全部直接以你的名义发出。只有下面的「一律等你确认」规则还会拦。" },
];

const DEFAULT_AUTOMATIONS: AvatarAutomations = { merge_pr: "confirm", ask_review: "confirm" };
const AUTOMATIONS: { key: keyof AvatarAutomations; name: string; desc: string }[] = [
  { key: "merge_pr", name: "审查准入后合并 PR", desc: "审查通过的 PR 用你的令牌合并，再回复对方已合并。" },
  { key: "ask_review", name: "没审查时回复先提审", desc: "还没审查，或审的不是最新提交：回复对方先走一下代码审查。" },
];
const AUTO_LEVELS = [
  { value: "off", label: "关" },
  { value: "confirm", label: "要确认" },
  { value: "auto", label: "自动" },
];

// ───────────── 共用：飞书身份检查 ─────────────

export type IdentityState = { kind: "checking" } | { kind: "ok"; name: string; missing: string[] } | { kind: "error"; message: string };

export function useIdentity(auto = true) {
  const [state, setState] = useState<IdentityState>({ kind: "checking" });
  const check = useCallback(async () => {
    setState({ kind: "checking" });
    try {
      const [name, missing] = await avatarCheckIdentity();
      setState({ kind: "ok", name, missing });
    } catch (e) {
      setState({ kind: "error", message: errText(e) });
    }
  }, []);
  useEffect(() => {
    if (auto) void check();
  }, [auto, check]);
  return { state, check };
}

const LOGIN_CMD = "lark-cli auth login";

function LoginCmd() {
  const [copied, setCopied] = useState(false);
  return (
    <span className="flex items-center gap-2">
      <code className="mono av-cmd" data-testid="avatar-login-cmd">
        {LOGIN_CMD}
      </code>
      <button
        type="button"
        className="btn btn-sm btn-ghost tr"
        onClick={() =>
          void navigator.clipboard
            ?.writeText(LOGIN_CMD)
            .then(() => setCopied(true))
            .catch(() => {})
        }
      >
        <Copy />
        {copied ? "已复制" : "复制"}
      </button>
    </span>
  );
}

/** 身份检查结果：已授权 / 缺权限（列出缺哪几项）/ 没登录（给命令）+「重新检查」。 */
export function IdentityStatus({ state, onRecheck }: { state: IdentityState; onRecheck: () => void }) {
  const recheck = (
    <button type="button" className="btn btn-sm tr" disabled={state.kind === "checking"} onClick={onRecheck}>
      <RefreshCw />
      重新检查
    </button>
  );
  if (state.kind === "checking")
    return (
      <div className="av-muted flex items-center gap-2" style={{ fontSize: 12.5 }} data-testid="avatar-identity">
        <LoaderCircle className="spin" style={{ width: 14, height: 14 }} />
        正在检查你的飞书登录…
      </div>
    );
  if (state.kind === "error")
    return (
      <div className="grid" style={{ gap: 8 }} data-testid="avatar-identity">
        <div className="av-warnbar" style={{ margin: 0 }} role="alert">
          <CircleAlert />
          <div>
            还没登录飞书，或者登录已失效：{state.message}
            <br />
            在终端运行下面的命令，按提示在浏览器里确认授权，然后点「重新检查」。
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <LoginCmd />
          {recheck}
        </div>
      </div>
    );
  return (
    <div className="grid" style={{ gap: 8 }} data-testid="avatar-identity">
      <div className="flex flex-wrap items-center gap-2">
        <span className="chip c-ok">
          <CircleCheck />
          已授权：{state.name}
        </span>
        {state.missing.length === 0 && recheck}
      </div>
      {state.missing.length > 0 && (
        <>
          <div className="av-warnbar" style={{ margin: 0 }} role="alert">
            <CircleAlert />
            <div>
              还缺这些权限，分身读不了私聊或发不了消息：
              <ul className="av-missing">
                {state.missing.map((s) => (
                  <li key={s} className="mono">
                    {s}
                  </li>
                ))}
              </ul>
              在终端重新运行登录命令补上授权，然后点「重新检查」。
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <LoginCmd />
            {recheck}
          </div>
        </>
      )}
    </div>
  );
}

// ───────────── 设置页 ─────────────

const PLATFORMS: { value: GitPlatform; label: string; host: string }[] = [
  { value: "gitee", label: "Gitee", host: "gitee.com" },
  { value: "github", label: "GitHub", host: "github.com" },
  { value: "gitlab", label: "GitLab", host: "gitlab.com" },
];

/** 钥匙串里的键名（和后端 abilities.rs keyring_key 一致），用来把检查结果对到行上。 */
const keyringKey = (c: GitCredential) => `avatar-git-${c.platform}-${c.host}`;

/** 一行凭据的检查结果：null = 还没检查。后端同一平台有一条能用就不报其它行。 */
function credResult(c: GitCredential, problems: string[] | null): { ok: boolean; text: string } | null {
  if (!problems) return null;
  const hit = problems.find((p) => (c.source.type === "env" ? p.includes(`环境变量 ${c.source.name} `) : p.includes(keyringKey(c))));
  if (!hit) return { ok: true, text: "正常" };
  const i = hit.indexOf("：");
  return { ok: false, text: i >= 0 ? hit.slice(i + 1) : hit };
}

function Section({ title, hint, children, full, testId }: { title: string; hint?: ReactNode; children: ReactNode; full?: boolean; testId?: string }) {
  return (
    <section className={`card av-fs ${full ? "full" : ""}`} aria-label={title} data-testid={testId}>
      <h3>{title}</h3>
      {hint && <div className="av-hint">{hint}</div>}
      {children}
    </section>
  );
}

export default function AvatarSettings({
  config,
  status,
  onBack,
  onSaved,
}: {
  config: AvatarConfig;
  status?: AvatarStatus | null;
  onBack: () => void;
  onSaved: (cfg: AvatarConfig) => void;
}) {
  const toast = useToast();
  const confirm = useConfirm();
  const [draft, setDraft] = useState<AvatarConfig>(() => structuredClone(config));
  const [saving, setSaving] = useState(false);
  const [problems, setProblems] = useState<string[] | null>(null);
  const [checking, setChecking] = useState(false);
  const [keys, setKeys] = useState<Record<number, string>>({});
  const [kw, setKw] = useState("");
  const identity = useIdentity();
  const dirty = useMemo(() => JSON.stringify(draft) !== JSON.stringify(config), [draft, config]);

  const set = (patch: Partial<AvatarConfig>) => setDraft((d) => ({ ...d, ...patch }));
  const setAb = (patch: Partial<AvatarConfig["abilities"]>) => setDraft((d) => ({ ...d, abilities: { ...d.abilities, ...patch } }));
  const creds = draft.abilities.git_credentials;
  const setCred = (i: number, c: GitCredential) => setAb({ git_credentials: creds.map((x, j) => (j === i ? c : x)) });
  const setCat = (key: string, patch: Partial<AvatarCategory>) => set({ categories: draft.categories.map((c) => (c.key === key ? { ...c, ...patch } : c)) });

  // 进来时如果已经开了代码 / MR 并配了凭据，先查一次
  useEffect(() => {
    if (!config.abilities.code_mr || config.abilities.git_credentials.length === 0) return;
    let alive = true;
    avatarCheckCreds()
      .then((p) => alive && setProblems(p))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [config]);

  /** 保存前检查必填；返回错误文案，没问题返回 null。 */
  const invalid = (): string | null => {
    if (!draft.main_skill.trim()) return "请选一个主 skill";
    if (draft.categories.some((c) => !c.name.trim())) return "有类型没填名字";
    if (draft.abilities.code_mr) {
      for (const c of creds) {
        if (!c.host.trim()) return "Git 凭据有一行没填域名";
        if (c.source.type === "env" && !c.source.name.trim()) return "Git 凭据有一行没填环境变量名";
      }
    }
    return null;
  };

  const save = async (): Promise<boolean> => {
    const bad = invalid();
    if (bad) {
      toast(bad, "err");
      return false;
    }
    setSaving(true);
    try {
      await avatarSaveConfig(draft);
      onSaved(draft);
      return true;
    } catch (e) {
      toast(`保存失败：${errText(e)}`, "err");
      return false;
    } finally {
      setSaving(false);
    }
  };

  const saveAndCheck = async () => {
    if (!(await save())) return;
    setChecking(true);
    try {
      setProblems(await avatarCheckCreds());
    } catch (e) {
      toast(`检查凭据失败：${errText(e)}`, "err");
    } finally {
      setChecking(false);
    }
  };

  const saveKey = async (i: number) => {
    const c = creds[i];
    const key = (keys[i] ?? "").trim();
    if (!key || !c.host.trim()) return;
    try {
      await avatarSaveGitKey(c.platform, c.host.trim(), key);
      setKeys((k) => ({ ...k, [i]: "" }));
      toast("API Key 已存进系统钥匙串");
    } catch (e) {
      toast(`保存 API Key 失败：${errText(e)}`, "err");
    }
  };

  const addCategory = () =>
    set({ categories: [...draft.categories.filter((c) => !c.locked), { key: `c_${Date.now().toString(36)}`, name: "", desc: "", auto: false, locked: false }, ...draft.categories.filter((c) => c.locked)] });

  const addKeyword = () => {
    const w = kw.trim();
    if (w && !draft.hard_keywords.includes(w)) set({ hard_keywords: [...draft.hard_keywords, w] });
    setKw("");
  };

  const pct = Math.round(draft.min_confidence * 100);

  const back = async () => {
    if (dirty) {
      const ok = await confirm({ title: "放弃改动", message: "设置还有改动没保存，返回后这些改动会丢掉。", confirmText: "不保存，返回", danger: true });
      if (!ok) return;
    }
    onBack();
  };

  return (
    <div className="av-page">
      <PageHead
        title="分身设置"
        sub="选 skill、盯哪些消息、模式、哪些事自动发、分身能做什么"
        right={
          <>
            {dirty && <span className="av-dim" style={{ fontSize: 12 }}>有改动还没保存</span>}
            <button type="button" className="btn tr" onClick={() => void back()}>
              <ArrowLeft />
              返回
            </button>
            <button
              type="button"
              className="btn btn-pri tr"
              disabled={saving || !dirty}
              onClick={() =>
                void save().then((ok) => {
                  if (ok) toast("已保存");
                })
              }
            >
              {saving ? <LoaderCircle className="spin" /> : <Save />}
              保存
            </button>
          </>
        }
      />
      <div className="av-body scroll">
        <div className="av-set">
          <Section title="分身用什么 skill" hint="分身处理消息时按这些 skill 的习惯和流程来。可以去「技能中心」导入你自己的 skill。">
            <SkillPick
              main={draft.main_skill}
              others={draft.bot.skills.filter((s) => s !== draft.main_skill)}
              onMain={(m) =>
                setDraft((d) => ({ ...d, main_skill: m, bot: { ...d.bot, skills: uniqSkills([m, ...d.bot.skills.filter((s) => s !== d.main_skill)]) } }))
              }
              onOthers={(o) => setDraft((d) => ({ ...d, bot: { ...d.bot, skills: uniqSkills([d.main_skill, ...o]) } }))}
            />
          </Section>

          <Section title="盯哪些消息" hint="私聊靠定时查（有人在聊时 15 秒一次，平时 2 分钟一次）；群消息由分身机器人实时收到，机器人要在群里，并且有飞书的「获取群组中所有消息」权限，没有这个权限只收得到直接 @机器人 的消息。下面不加群就是机器人所在的所有群。">
            <WatchFields value={draft} onChange={set} />
          </Section>

          <Section title="模式" hint="页头的开关也能随时切换。" full>
            <ModeCards value={draft.mode} options={SETTING_MODES} onChange={(mode) => set({ mode })} />
          </Section>

          <Section title="哪些事自动发（辅助模式）" hint="每条消息先由 AI 归类。设成「自动发」的类型处理完直接发出，「要确认」的等你点发送。类型可以自己加，写一句话说明就行。" full>
            <div className="t-scroll">
              <table className="t" data-testid="avatar-categories">
                <thead>
                  <tr>
                    <th style={{ width: 200 }}>类型</th>
                    <th>说明（给 AI 归类用）</th>
                    <th style={{ width: 190 }}>处理完</th>
                    <th style={{ width: 44 }} />
                  </tr>
                </thead>
                <tbody>
                  {draft.categories.map((c) => {
                    const custom = !config.categories.some((x) => x.key === c.key);
                    return (
                      <tr key={c.key} data-testid={`avatar-cat-${c.key}`}>
                        <td>
                          {custom ? (
                            <input className="inp ui-sm" aria-label="类型名称" placeholder="例如：要测试账号" value={c.name} onChange={(e) => setCat(c.key, { name: e.target.value })} />
                          ) : (
                            <span className={`chip ${c.locked ? "av-t-danger" : ""}`}>{c.name}</span>
                          )}
                        </td>
                        <td>
                          {c.locked ? (
                            <span className="av-muted">{c.desc}</span>
                          ) : (
                            <input className="inp ui-sm" aria-label={`「${c.name || "新类型"}」的说明`} placeholder="一句话说明什么样的消息算这一类" value={c.desc} onChange={(e) => setCat(c.key, { desc: e.target.value })} />
                          )}
                        </td>
                        <td>
                          {c.locked ? (
                            <span className="chip av-t-danger">
                              <ShieldAlert />
                              一律确认（不可改）
                            </span>
                          ) : (
                            <Segmented
                              ariaLabel={`「${c.name || "新类型"}」处理完`}
                              value={c.auto ? "auto" : "confirm"}
                              options={[
                                { value: "auto", label: "自动发" },
                                { value: "confirm", label: "要确认" },
                              ]}
                              onChange={(v) => setCat(c.key, { auto: v === "auto" })}
                            />
                          )}
                        </td>
                        <td>
                          {custom && (
                            <button type="button" className="btn btn-ghost btn-sm tr" aria-label={`删除类型 ${c.name || "新类型"}`} onClick={() => set({ categories: draft.categories.filter((x) => x.key !== c.key) })}>
                              <Trash2 />
                            </button>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <div style={{ marginTop: 10 }}>
              <button type="button" className="btn btn-sm tr" onClick={addCategory}>
                <Plus />
                加一个类型
              </button>
            </div>
            <div className="av-warnbar" style={{ margin: "14px 0 0" }}>
              <ShieldAlert />
              <div>
                <b>一律等你确认</b>（托管也拦）：AI 对类型的把握低于 {pct}%；消息里提到下面的兜底关键词；对方是「不处理」名单里的人。
              </div>
            </div>
          </Section>

          <Section title="兜底关键词" hint="消息里出现这些词，不管什么模式都不自动发，等你确认。" full>
            <div className="flex flex-wrap items-center gap-2" data-testid="avatar-keywords">
              {draft.hard_keywords.map((w) => (
                <span key={w} className="chip">
                  {w}
                  <button type="button" className="lnk av-x" aria-label={`删除关键词 ${w}`} onClick={() => set({ hard_keywords: draft.hard_keywords.filter((x) => x !== w) })}>
                    <X />
                  </button>
                </span>
              ))}
              <input
                className="inp ui-sm"
                style={{ width: 160 }}
                aria-label="添加关键词"
                placeholder="输入后回车添加"
                value={kw}
                onChange={(e) => setKw(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    addKeyword();
                  }
                }}
              />
            </div>
          </Section>

          <Section
            title="自动忽略"
            hint="不需要回复的消息直接记为「已忽略」，不起草、不发，放在「已处理」里，原因写在事项上。"
            full
            testId="avatar-ignore"
          >
            <IgnoreFields value={draft.ignore ?? DEFAULT_IGNORE} onChange={(ignore) => set({ ignore })} />
          </Section>

          <Section
            title="自动化"
            hint="有人请你审核 / 合并 Gitee 上的 PR 时，分身按代码审查机器人的结果处理。「要确认」放进待确认等你点；「自动」直接执行，发版类消息也照样执行。"
            full
            testId="avatar-automations"
          >
            <div className="t-scroll">
              <table className="t">
                <thead>
                  <tr>
                    <th style={{ width: 200 }}>自动化</th>
                    <th>做什么</th>
                    <th style={{ width: 230 }}>档位</th>
                  </tr>
                </thead>
                <tbody>
                  {AUTOMATIONS.map((a) => (
                    <tr key={a.key} data-testid={`avatar-auto-${a.key}`}>
                      <td>
                        <span className="chip">{a.name}</span>
                      </td>
                      <td className="av-muted">{a.desc}</td>
                      <td>
                        <Segmented
                          ariaLabel={`「${a.name}」档位`}
                          value={(draft.automations ?? DEFAULT_AUTOMATIONS)[a.key]}
                          options={AUTO_LEVELS}
                          onChange={(v) => set({ automations: { ...(draft.automations ?? DEFAULT_AUTOMATIONS), [a.key]: v as AutoLevel } })}
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <div className="av-muted" style={{ fontSize: 12, marginTop: 10 }}>
              准入：代码审查机器人审过 PR 的最新提交，并且没有未解决的高、中问题。合并用你电脑上的 GITEE_TOKEN 环境变量（PR 所在仓库在「项目」里配了别的令牌变量时用那个）；合并前会再核对一次最新提交没变。
            </div>
          </Section>

          <Section title="分身能做什么" hint="默认只读：只查、只拟回复。下面两项打开后，分身才会替你动手。" full testId="avatar-abilities">
            <div className="av-fl">
              <span className="lb">写操作</span>
              <span className="vv">
                <Switch on={draft.abilities.write} label="写操作" onChange={(write) => setAb({ write })} />
                <span className="av-muted" style={{ fontSize: 12 }}>
                  开了以后分身可以用你的身份建单、改文档、流转工单；关着时只读，做不了的写进结论当建议
                </span>
              </span>
            </div>
            <div className="av-fl">
              <span className="lb">代码 / MR</span>
              <span className="vv">
                <Switch on={draft.abilities.code_mr} label="代码 / MR" onChange={(code_mr) => setAb({ code_mr })} />
                <span className="av-muted" style={{ fontSize: 12 }}>
                  开了以后分身可以改代码、提交、推送并开合并请求；需要下面的 Git 凭据
                </span>
              </span>
            </div>
            {draft.abilities.code_mr && (
              <div style={{ marginTop: 8 }} data-testid="avatar-creds">
                <div className="t-scroll">
                  <table className="t">
                    <thead>
                      <tr>
                        <th style={{ width: 130 }}>平台</th>
                        <th style={{ width: 180 }}>域名</th>
                        <th style={{ width: 230 }}>凭据来源</th>
                        <th>API Key / 环境变量名</th>
                        <th style={{ width: 200 }}>检查结果</th>
                        <th style={{ width: 44 }} />
                      </tr>
                    </thead>
                    <tbody>
                      {creds.map((c, i) => {
                        const r = credResult(c, problems);
                        return (
                          <tr key={i} data-testid="avatar-cred-row">
                            <td>
                              <Select
                                ariaLabel="平台"
                                size="sm"
                                value={c.platform}
                                options={PLATFORMS.map((p) => ({ value: p.value, label: p.label }))}
                                onChange={(platform) => {
                                  const host = PLATFORMS.some((p) => p.host === c.host) || !c.host ? PLATFORMS.find((p) => p.value === platform)!.host : c.host;
                                  setCred(i, { ...c, platform, host });
                                }}
                              />
                            </td>
                            <td>
                              <input className="inp mono ui-sm" aria-label="域名" placeholder="gitee.com" value={c.host} onChange={(e) => setCred(i, { ...c, host: e.target.value.trim() })} />
                            </td>
                            <td>
                              <Segmented
                                ariaLabel="凭据来源"
                                value={c.source.type}
                                options={[
                                  { value: "keyring", label: "API Key" },
                                  { value: "env", label: "环境变量" },
                                ]}
                                onChange={(t) => setCred(i, { ...c, source: t === "env" ? { type: "env", name: "" } : { type: "keyring" } })}
                              />
                            </td>
                            <td>
                              {c.source.type === "env" ? (
                                <input
                                  className="inp mono ui-sm"
                                  aria-label="环境变量名"
                                  placeholder="例如 GITEE_TOKEN"
                                  value={c.source.name}
                                  onChange={(e) => setCred(i, { ...c, source: { type: "env", name: e.target.value.trim() } })}
                                />
                              ) : (
                                <span className="flex items-center gap-2">
                                  <input
                                    className="inp mono ui-sm"
                                    type="password"
                                    autoComplete="off"
                                    aria-label="API Key"
                                    placeholder="填了存进系统钥匙串，不进配置文件"
                                    value={keys[i] ?? ""}
                                    onChange={(e) => setKeys((k) => ({ ...k, [i]: e.target.value }))}
                                  />
                                  <button type="button" className="btn btn-sm tr" disabled={!(keys[i] ?? "").trim() || !c.host} onClick={() => void saveKey(i)}>
                                    <KeyRound />
                                    存进钥匙串
                                  </button>
                                </span>
                              )}
                            </td>
                            <td data-testid="avatar-cred-result">
                              {r === null ? (
                                <span className="av-dim">未检查</span>
                              ) : r.ok ? (
                                <span className="chip c-ok">
                                  <CircleCheck />
                                  {r.text}
                                </span>
                              ) : (
                                <span className="av-write" style={{ fontSize: 12 }}>
                                  {r.text}
                                </span>
                              )}
                            </td>
                            <td>
                              <button
                                type="button"
                                className="btn btn-ghost btn-sm tr"
                                aria-label="删除这条凭据"
                                onClick={() => {
                                  setAb({ git_credentials: creds.filter((_, j) => j !== i) });
                                  setKeys({});
                                  setProblems(null);
                                }}
                              >
                                <Trash2 />
                              </button>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
                {creds.length === 0 && <div className="av-dim" style={{ fontSize: 12, padding: "8px 0" }}>还没配 Git 凭据，分身推不了代码、开不了合并请求。</div>}
                <div className="flex gap-2" style={{ marginTop: 10 }}>
                  <button type="button" className="btn btn-sm tr" onClick={() => setAb({ git_credentials: [...creds, { platform: "gitee", host: "gitee.com", source: { type: "keyring" } }] })}>
                    <Plus />
                    加一条凭据
                  </button>
                  <button type="button" className="btn btn-sm tr" disabled={checking || saving || creds.length === 0} onClick={() => void saveAndCheck()}>
                    {checking ? <LoaderCircle className="spin" /> : <RefreshCw />}
                    保存并检查
                  </button>
                </div>
              </div>
            )}
          </Section>

          <Section title="分身机器人和你的身份" full>
            <div className="av-fl">
              <span className="lb">飞书应用</span>
              <span className="vv">
                <span className="mono">{draft.bot.app_id || "未创建"}</span>
                {status && (status.bot_connected ? <span className="chip c-ok">已连接</span> : <span className="chip c-warn">未连接</span>)}
                <span className="av-dim" style={{ fontSize: 12 }}>「{draft.bot.name}」，确认卡片从这里发给你</span>
              </span>
            </div>
            <div className="av-fl">
              <span className="lb">你的身份</span>
              <span className="vv" style={{ display: "block" }}>
                <IdentityStatus state={identity.state} onRecheck={() => void identity.check()} />
              </span>
            </div>
          </Section>
        </div>
      </div>
    </div>
  );
}
