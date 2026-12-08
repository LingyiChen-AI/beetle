// 项目表单里「写飞书多维表格」的配置：只配要记录的字段（每个字段一列，选写什么：报告内容、提问人、AI 判断、固定值……）。
// 和群的飞书文档一样，表格不用手动建：机器人第一次记录问题时以你的身份自动新建，之后字段加了会自动补列。
// 来源清单和技能脚本 _shared/bp_bitable.py 的 SOURCES 一致；人员字段写成飞书人员（表格里能 @ 到人）。
import { openUrl } from "@tauri-apps/plugin-opener";
import { ExternalLink, Plus, Trash2, X } from "lucide-react";
import { Fragment, useCallback, useEffect, useState, type ReactNode } from "react";
import { bitableStatus, larkUsers, type BitableColumn, type BitableStatus, type BitableTarget, type MeegleTarget } from "../../api";
import { Select, type SelectOption } from "../ui";
import { SubCard } from "./MeegleFields";
import { PersonPicker, type PersonHit } from "./PersonPicker";

const TEXT = ["text"];
/** 字段行的列宽：字段名 / 类型 / 写什么 / 删除。 */
const GRID = "minmax(120px, 1fr) 104px minmax(180px, 1.6fr) 36px";

/** 来源：key → [名称, 分组, 适用的字段类型（null = 任何类型）]。 */
export const SOURCES: [string, string, string, string[] | null][] = [
  ["report.title", "标题（一句话问题）", "排查结论", TEXT],
  ["report.conclusion", "结论 / 根因", "排查结论", TEXT],
  ["report.locations", "根因位置（文件:行号）", "排查结论", TEXT],
  ["report.steps", "复现步骤", "排查结论", TEXT],
  ["report.fix", "修复建议", "排查结论", TEXT],
  ["report.evidence", "数据依据", "排查结论", TEXT],
  ["report.code_version", "代码版本", "排查结论", TEXT],
  ["report.body", "报告全文", "排查结论", TEXT],
  ["msg.asker", "提问人", "提问信息", ["text", "user"]],
  ["msg.asked_at", "提问时间", "提问信息", ["text", "datetime"]],
  ["msg.question", "问题原文", "提问信息", TEXT],
  ["msg.link", "群消息链接", "提问信息", TEXT],
  ["run.group", "群名", "运行信息", ["text", "select"]],
  ["run.project", "项目", "运行信息", ["text", "select"]],
  ["run.recorded_at", "记录时间", "运行信息", ["text", "datetime"]],
  ["run.links", "其他记录的链接（飞书项目 / issue / 文档）", "运行信息", TEXT],
  ["dedup.count", "出现次数", "查重", ["number"]],
  ["dedup.first_seen", "首次出现时间", "查重", ["text", "datetime"]],
  ["dedup.last_seen", "最近出现时间", "查重", ["text", "datetime"]],
  ["ai", "AI 判断", "其他", null],
  ["fixed", "固定值", "其他", null],
];

export const TYPES: SelectOption<string>[] = [
  { value: "text", label: "文本" },
  { value: "select", label: "单选" },
  { value: "multi", label: "多选" },
  { value: "user", label: "人员" },
  { value: "number", label: "数字" },
  { value: "datetime", label: "日期" },
  { value: "checkbox", label: "复选框" },
];
const typeKey = (c: { field_type: string; multiple?: boolean }) => (c.field_type === "select" && c.multiple ? "multi" : c.field_type);
export const typeLabel = (c: { field_type: string; multiple?: boolean }) => TYPES.find((t) => t.value === typeKey(c))?.label ?? c.field_type;

/** 「同飞书项目工单」的来源：工单的每个字段（固定字段 + 判断字段）、处理人、链接、标题。值取工单这次实际填的，两边一致。 */
export interface Linked {
  source: string;
  name: string;
  /** 这类来源对应的字段类型（选了它就用这个类型，不能改） */
  field_type: string;
  /** 只读展示：选项 / 候选人 */
  info?: [string, string];
}
export const LINKED_GROUP = "同飞书项目工单";

export function linkedSources(m: MeegleTarget | null | undefined): Linked[] {
  if (!m?.project_key) return [];
  const out: Linked[] = [];
  for (const f of m.fields ?? []) {
    const name = f.field_name || f.field_key;
    out.push({ source: `meegle.field:${name}`, name, field_type: "select", info: ["固定为", f.label || f.value] });
  }
  for (const f of m.ai_fields ?? []) {
    const name = f.field_name || f.field_key;
    const opts = (f.options ?? []).map((o) => o.name);
    out.push(
      opts.length
        ? { source: `meegle.field:${name}`, name, field_type: "select", info: ["选项", opts.join(" / ")] }
        : { source: `meegle.field:${name}`, name, field_type: "text", info: ["取值", "工单里实际选的名称"] },
    );
  }
  const cands = [m.assignee, ...(m.assignees ?? [])].filter((u, i, a): u is { user_key: string; name: string } => !!u && a.findIndex((x) => x?.user_key === u.user_key) === i);
  if (cands.length) out.push({ source: "meegle.assignee", name: "处理人", field_type: "user", info: ["候选人", cands.map((u) => u.name).join("、")] });
  out.push({ source: "meegle.url", name: "飞书项目工单", field_type: "text" });
  out.push({ source: "meegle.title", name: "工单标题", field_type: "text" });
  return out;
}

const isLinked = (src: string) => src.startsWith("meegle.");

/** 这个字段能选哪些来源。同工单的来源不限类型（选了会把类型改成工单那边的）。 */
export function sourcesFor(c: { field_type: string }, linked: Linked[] = []): SelectOption<string>[] {
  const ok = SOURCES.filter(([, , , types]) => types === null || types.includes(c.field_type));
  return [
    { value: "", label: "不写（只建列，人工填）" },
    ...ok.map(([value, label, group]) => ({ value, label, description: group })),
    ...linked.map((l) => ({ value: l.source, label: `同工单：${l.name}`, description: LINKED_GROUP })),
  ];
}

/** 预设字段（「添加字段」里列出；新项目默认带上 on 的那些）。 */
type Preset = BitableColumn & { on: boolean };
export const PRESETS: Preset[] = [
  { field_name: "问题标题", field_type: "text", source: "report.title", on: true },
  { field_name: "结论", field_type: "text", source: "report.conclusion", on: true },
  { field_name: "根因位置", field_type: "text", source: "report.locations", on: true },
  { field_name: "复现步骤", field_type: "text", source: "report.steps", on: false },
  { field_name: "修复建议", field_type: "text", source: "report.fix", on: true },
  { field_name: "数据依据", field_type: "text", source: "report.evidence", on: false },
  { field_name: "代码版本", field_type: "text", source: "report.code_version", on: false },
  { field_name: "提问人", field_type: "user", source: "msg.asker", on: true },
  { field_name: "提问时间", field_type: "datetime", source: "msg.asked_at", on: true },
  { field_name: "问题原文", field_type: "text", source: "msg.question", on: true },
  { field_name: "群消息链接", field_type: "text", source: "msg.link", on: false },
  { field_name: "群名", field_type: "text", source: "run.group", on: true },
  { field_name: "项目", field_type: "text", source: "run.project", on: false },
  {
    field_name: "优先级",
    field_type: "select",
    source: "ai",
    options: ["P0", "P1", "P2", "P3"],
    hint: "按影响面判断：P0 全部不可用，P1 主要功能异常，P2 一般问题，P3 体验问题",
    on: true,
  },
  { field_name: "处理人", field_type: "user", source: "ai", users: [], on: true },
  { field_name: "状态", field_type: "select", source: "fixed", options: ["待处理", "处理中", "已解决", "不是问题"], value: "待处理", on: true },
  { field_name: "是否系统缺陷", field_type: "checkbox", source: "ai", hint: "确认是代码 / 配置缺陷时勾选，商家操作或外部原因不勾", on: false },
  { field_name: "出现次数", field_type: "number", source: "dedup.count", on: true },
  { field_name: "首次出现", field_type: "datetime", source: "dedup.first_seen", on: false },
  { field_name: "最近出现", field_type: "datetime", source: "dedup.last_seen", on: true },
  { field_name: "其他记录", field_type: "text", source: "run.links", on: true },
  { field_name: "记录时间", field_type: "datetime", source: "run.recorded_at", on: false },
];

const strip = ({ on: _on, ...c }: Preset): BitableColumn => c;
export function defaultBitable(linked: Linked[] = []): BitableTarget {
  const byName = new Map(linked.map((l) => [l.name, l]));
  const cols: BitableColumn[] = PRESETS.filter((p) => p.on)
    .map(strip)
    .map((c) => {
      const l = c.source === "ai" ? byName.get(c.field_name) : undefined;
      return l ? { field_name: c.field_name, field_type: l.field_type, source: l.source } : c;
    });
  for (const l of linked) {
    if (l.source === "meegle.title" || cols.some((c) => c.source === l.source || c.field_name === l.name)) continue;
    cols.push({ field_name: l.name, field_type: l.field_type, source: l.source });
  }
  return { table_name: "", columns: cols, dedup: true };
}

/** 还能添加的预设：同名字段已经有了就不再列出。 */
export const morePresets = (cols: BitableColumn[]) => PRESETS.filter((p) => !cols.some((c) => c.field_name.trim() === p.field_name));

function PeoplePicker({ id, users, onChange }: { id: string; users: { open_id: string; name: string }[]; onChange: (u: { open_id: string; name: string }[]) => void }) {
  const search = useCallback(async (q: string): Promise<PersonHit[]> => (await larkUsers(q)).map((u) => ({ id: u.open_id, name: u.name, sub: u.department })), []);
  return (
    <div className="grid" style={{ gap: 6 }}>
      {users.length > 0 && (
        <div className="flex flex-wrap" style={{ gap: 6 }}>
          {users.map((u) => (
            <span key={u.open_id} className="chip" style={{ background: "var(--card2)" }}>
              @{u.name}
              <button type="button" className="lnk" aria-label={`移除 ${u.name}`} onClick={() => onChange(users.filter((x) => x.open_id !== u.open_id))}>
                <X style={{ width: 12, height: 12 }} />
              </button>
            </span>
          ))}
        </div>
      )}
      <PersonPicker
        id={id}
        placeholder="输入姓名搜索，选中加入"
        value={null}
        search={search}
        onChange={(v) => v && !users.some((u) => u.open_id === v.id) && onChange([...users, { open_id: v.id, name: v.name }])}
      />
    </div>
  );
}

/** 这个字段下面要不要显示设置项（选项、固定值、候选人、判断说明，或同工单的只读说明）。 */
const hasExtra = (c: BitableColumn, linked: Linked[]) =>
  isLinked(c.source) ? !!linked.find((l) => l.source === c.source)?.info : c.field_type === "select" || c.source === "fixed" || c.source === "ai" || (c.source === "msg.asker" && c.field_type === "user");

/** 设置面板里的小输入框。 */
const SMALL = { height: 30, fontSize: 12 } as const;

/** 选项标签：每个带 ×，末尾小框回车添加；给了 onPick 时点标签 = 选为固定值（高亮）。 */
function OptionChips({
  name,
  options,
  picked,
  onPick,
  onChange,
}: {
  name: string;
  options: string[];
  picked?: string;
  onPick?: (o: string) => void;
  onChange: (o: string[]) => void;
}) {
  const [draft, setDraft] = useState("");
  const opts = options.map((o) => o.trim()).filter(Boolean);
  const commit = () => {
    const add = draft
      .split(/[、,，]/)
      .map((s) => s.trim())
      .filter((s) => s && !opts.includes(s));
    if (add.length) onChange([...opts, ...add]);
    setDraft("");
  };
  return (
    <div className="flex flex-wrap items-center" style={{ gap: 6 }}>
      {opts.map((o) => {
        const on = picked === o;
        return (
          <span
            key={o}
            className="chip"
            style={{
              background: on ? "var(--accent)" : "var(--card)",
              color: on ? "var(--on-accent)" : undefined,
              border: "1px solid var(--line)",
              cursor: onPick ? "pointer" : undefined,
            }}
            role={onPick ? "radio" : undefined}
            aria-checked={onPick ? on : undefined}
            aria-label={onPick ? `固定写 ${o}` : undefined}
            onClick={onPick ? () => onPick(o) : undefined}
          >
            {o}
            <button
              type="button"
              className="lnk"
              aria-label={`删除选项 ${o}`}
              style={{ color: "inherit", opacity: 0.7 }}
              onClick={(e) => {
                e.stopPropagation();
                onChange(opts.filter((x) => x !== o));
              }}
            >
              <X style={{ width: 11, height: 11 }} />
            </button>
          </span>
        );
      })}
      <input
        aria-label={`${name} 添加选项`}
        className="inp"
        style={{ ...SMALL, width: 120 }}
        placeholder="+ 添加选项"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
          }
        }}
        onBlur={commit}
      />
    </div>
  );
}

/** 字段下面的设置面板：选项、固定值、候选人、判断说明；同工单的字段只读说明。 */
function ColumnExtra({ c, id, linked, onChange }: { c: BitableColumn; id: string; linked: Linked[]; onChange: (c: BitableColumn) => void }) {
  // 每一项：[标签, 内容, 内容下的提示]
  const rows: [string, ReactNode, ReactNode?][] = [];
  if (isLinked(c.source)) {
    const l = linked.find((x) => x.source === c.source);
    if (!l?.info) return null;
    rows.push([l.info[0], <span style={{ fontSize: 12 }}>{l.info[1]}</span>, "同飞书项目工单，要改到工单配置里改"]);
  } else {
    if (c.field_type === "select") {
      const fixed = c.source === "fixed";
      rows.push([
        "选项",
        <OptionChips
          name={c.field_name}
          options={c.options ?? []}
          picked={fixed ? c.value : undefined}
          onPick={fixed ? (value) => onChange({ ...c, value }) : undefined}
          onChange={(options) => onChange({ ...c, options, value: fixed && !options.includes(c.value ?? "") ? "" : c.value })}
        />,
        fixed ? (c.value ? `每次都写「${c.value}」，点别的选项可以换` : <span style={{ color: "var(--danger-fg)" }}>点一个选项，作为每次固定写的值</span>) : null,
      ]);
    }
    if (c.source === "fixed" && c.field_type !== "select") {
      let ctl: ReactNode;
      if (c.field_type === "user") ctl = <PeoplePicker id={id} users={c.users ?? []} onChange={(users) => onChange({ ...c, users })} />;
      else if (c.field_type === "checkbox")
        ctl = (
          <label className="flex items-center" style={{ gap: 6, fontSize: 12 }}>
            <input type="checkbox" checked={c.value === "true"} onChange={(e) => onChange({ ...c, value: e.target.checked ? "true" : "false" })} />
            勾选
          </label>
        );
      else
        ctl = (
          <input
            aria-label={`${c.field_name} 固定值`}
            className="inp"
            style={SMALL}
            placeholder="每次都写这个值"
            value={c.value ?? ""}
            onChange={(e) => onChange({ ...c, value: e.target.value })}
          />
        );
      rows.push(["固定写", ctl]);
    }
    if (c.source === "ai") {
      if (c.field_type === "user")
        rows.push([
          "候选人",
          <PeoplePicker id={id} users={c.users ?? []} onChange={(users) => onChange({ ...c, users })} />,
          !(c.users ?? []).length ? <span style={{ color: "var(--danger-fg)" }}>至少加一个候选人，AI 从里面选</span> : null,
        ]);
      rows.push([
        c.field_type === "user" ? "派人规则" : "判断说明",
        <input
          aria-label={`${c.field_name} 判断说明`}
          className="inp"
          style={SMALL}
          placeholder={c.field_type === "user" ? "如：前端问题给张三，RPA 相关给李四（可不填）" : "告诉 AI 怎么判断（可不填）"}
          value={c.hint ?? ""}
          onChange={(e) => onChange({ ...c, hint: e.target.value })}
        />,
      ]);
    }
    if (c.source === "msg.asker" && c.field_type === "user") rows.push(["说明", <span style={{ fontSize: 12 }}>写成飞书人员，表格里能 @ 到提问人</span>]);
  }
  if (!rows.length) return null;
  return (
    <div
      className="grid"
      style={{ gridTemplateColumns: "56px minmax(0, 1fr)", gap: "8px 10px", alignItems: "center", background: "var(--card2)", borderRadius: 8, padding: "8px 10px" }}
    >
      {rows.map(([label, ctl, help], i) => (
        <Fragment key={i}>
          <span style={{ fontSize: 12, color: "var(--muted)", alignSelf: "start", paddingTop: 6 }}>{label}</span>
          <div className="grid" style={{ gap: 4, minWidth: 0 }}>
            {ctl}
            {help && <span style={{ fontSize: 11, color: "var(--dim)" }}>{help}</span>}
          </div>
        </Fragment>
      ))}
    </div>
  );
}

export function BitableFields({
  value,
  k,
  meegle,
  onChange,
}: {
  value: BitableTarget | null | undefined;
  k: string;
  /** 同项目勾了「建飞书项目工单」时它的配置：多维表格里对应字段直接同工单，不用再配 */
  meegle?: MeegleTarget | null;
  onChange: (t: BitableTarget) => void;
}) {
  const t = value && value.columns?.length ? value : null;
  const linked = linkedSources(meegle);
  const [status, setStatus] = useState<BitableStatus | null>(null);

  // 刚勾上「写多维表格」时带上默认字段
  useEffect(() => {
    if (!t) onChange({ ...defaultBitable(linked), table_name: value?.table_name ?? "", dedup: value?.dedup ?? true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (k === "new") return;
    let live = true;
    bitableStatus(k)
      .then((s) => live && setStatus(s))
      .catch(() => live && setStatus(null));
    return () => {
      live = false;
    };
  }, [k]);

  if (!t) return null;
  const cols = t.columns;
  const setAt = (i: number, c: BitableColumn) => onChange({ ...t, columns: cols.map((x, j) => (j === i ? c : x)) });
  const removeAt = (i: number) => onChange({ ...t, columns: cols.filter((_, j) => j !== i) });
  const add = (c: BitableColumn) => onChange({ ...t, columns: [...cols, c] });
  const hasTitle = cols.some((c) => c.source === "report.title");
  const more = morePresets(cols);
  const moreLinked = linked.filter((l) => !cols.some((c) => c.source === l.source));
  // 自己配了 AI 判断 / 固定值、但工单里有同名字段的：建议改成同工单，免得两边不一致
  const suggest = cols
    .map((c, i) => [c, i, linked.find((l) => l.name === c.field_name.trim() && !isLinked(c.source))] as const)
    .filter(([c, , l]) => l && (c.source === "ai" || c.source === "fixed"));
  const orphan = cols.filter((c) => isLinked(c.source) && !linked.some((l) => l.source === c.source));
  const names = cols.map((c) => c.field_name.trim());
  const dup = names.find((n, i) => n && names.indexOf(n) !== i);

  return (
    <SubCard
      title="飞书多维表格"
      testId={`bitable-${k}`}
      extra={
        status?.created ? (
          <span className="flex items-center" style={{ gap: 8, fontSize: 12, color: "var(--muted)" }} data-testid={`bitable-status-${k}`}>
            已自动建好「{status.table_name}」
            <button type="button" className="lnk" onClick={() => void openUrl(status.url)}>
              <ExternalLink style={{ width: 12, height: 12 }} /> 打开表格
            </button>
          </span>
        ) : (
          <span style={{ fontSize: 12, color: "var(--dim)" }} data-testid={`bitable-status-${k}`}>
            第一次记录问题时，自动在你的「我的空间」新建表格
          </span>
        )
      }
    >
      <div className="grid" style={{ gridTemplateColumns: "minmax(0, 320px) 1fr", gap: 12, alignItems: "end" }}>
        <div>
          <label className="lbl" htmlFor={`bt-name-${k}`}>
            表格名称
          </label>
          <input
            id={`bt-name-${k}`}
            className="inp"
            placeholder={k !== "new" ? `${k} 问题记录` : "项目名 问题记录"}
            value={t.table_name}
            disabled={!!status?.created}
            onChange={(e) => onChange({ ...t, table_name: e.target.value })}
          />
        </div>
        <span style={{ fontSize: 12, color: "var(--dim)", paddingBottom: 8 }}>
          {status?.created ? "表格已建好；下面加了字段，下次记录时会自动补到表格里" : "每条问题一行，下面每个字段是一列"}
        </span>
      </div>
      <div data-testid={`bitable-cols-${k}`} style={{ border: "1px solid var(--line)", borderRadius: 8 }}>
        <div className="grid" style={{ gridTemplateColumns: GRID, gap: 8, padding: "8px 10px", fontSize: 12, color: "var(--muted)", borderBottom: "1px solid var(--line)" }}>
          <span>字段</span>
          <span>类型</span>
          <span>写什么</span>
          <span />
        </div>
        {cols.map((c, i) => (
          <div key={i} style={{ padding: "8px 10px", borderBottom: i < cols.length - 1 ? "1px solid var(--line)" : undefined }}>
            <div className="grid items-center" style={{ gridTemplateColumns: GRID, gap: 8 }}>
              <input className="inp" aria-label="字段名" placeholder="字段名" value={c.field_name} onChange={(e) => setAt(i, { ...c, field_name: e.target.value })} />
              <Select
                ariaLabel={`${c.field_name} 的类型`}
                value={typeKey(c)}
                disabled={isLinked(c.source)}
                options={TYPES}
                onChange={(v) => {
                  const field_type = v === "multi" ? "select" : v;
                  const keep = sourcesFor({ field_type }).some((o) => o.value === c.source);
                  setAt(i, { ...c, field_type, multiple: v === "multi", source: keep ? c.source : "" });
                }}
              />
              <Select
                ariaLabel={`${c.field_name} 写什么`}
                testId={`bt-src-${i}`}
                value={c.source}
                placeholder="不写"
                options={sourcesFor(c, linked)}
                onChange={(source) => {
                  const l = linked.find((x) => x.source === source);
                  setAt(i, l ? { field_name: c.field_name, field_type: l.field_type, source } : { ...c, source });
                }}
              />
              <button type="button" className="btn btn-ghost btn-sm tr" aria-label={`删除字段 ${c.field_name}`} onClick={() => removeAt(i)}>
                <Trash2 />
              </button>
            </div>
            {hasExtra(c, linked) && (
              <div className="grid" style={{ gridTemplateColumns: GRID, gap: 8, marginTop: 8 }}>
                <div style={{ gridColumn: "2 / 4", minWidth: 0 }}>
                  <ColumnExtra c={c} id={`bt-${k}-${i}`} linked={linked} onChange={(n) => setAt(i, n)} />
                </div>
              </div>
            )}
          </div>
        ))}
      </div>
      <div className="flex flex-wrap items-center" style={{ gap: 6 }}>
        <span style={{ fontSize: 12, color: "var(--muted)" }}>添加字段：</span>
        {more.map((p) => (
          <button key={p.field_name} type="button" className="btn btn-sm tr" onClick={() => add(strip(p))}>
            <Plus />
            {p.field_name}
          </button>
        ))}
        {moreLinked.map((l) => (
          <button key={l.source} type="button" className="btn btn-sm tr" onClick={() => add({ field_name: l.name, field_type: l.field_type, source: l.source })}>
            <Plus />
            {l.name}（同工单）
          </button>
        ))}
        <button type="button" className="btn btn-sm tr" onClick={() => add({ field_name: "", field_type: "text", source: "ai" })}>
          <Plus />
          自定义字段
        </button>
      </div>
      {suggest.length > 0 && (
        <div className="c-warn flex flex-wrap items-center" style={{ fontSize: 12, padding: "6px 10px", gap: 8, borderRadius: 8 }} data-testid={`bitable-suggest-${k}`}>
          <span>「{suggest.map(([c]) => c.field_name).join("、")}」飞书项目工单里也有，两边分开配可能不一致</span>
          <button
            type="button"
            className="btn btn-sm tr"
            onClick={() =>
              onChange({
                ...t,
                columns: cols.map((c, i) => {
                  const hit = suggest.find(([, j]) => j === i);
                  return hit?.[2] ? { field_name: c.field_name, field_type: hit[2].field_type, source: hit[2].source } : c;
                }),
              })
            }
          >
            都改成同工单
          </button>
        </div>
      )}
      {orphan.length > 0 && (
        <div className="alert-err" style={{ fontSize: 12, padding: "6px 10px" }}>
          「{orphan.map((c) => c.field_name).join("、")}」设成了同飞书项目工单，但这个项目没勾「建飞书项目工单」（或工单里没有这个字段），写不了
        </div>
      )}
      {dup && (
        <div className="alert-err" style={{ fontSize: 12, padding: "6px 10px" }}>
          字段名「{dup}」重复了
        </div>
      )}
      {!cols.some((c) => c.field_type === "text") && (
        <div className="alert-err" style={{ fontSize: 12, padding: "6px 10px" }}>
          至少要有一个文本字段（一般是「问题标题」）作为表格的主列
        </div>
      )}
      <label className="flex items-center" style={{ gap: 8, fontSize: 13 }}>
        <input type="checkbox" checked={t.dedup && hasTitle} disabled={!hasTitle} onChange={(e) => onChange({ ...t, dedup: e.target.checked })} />
        查重：已有同标题的记录时不新增一行，只更新「出现次数」「最近出现」
        {!hasTitle && <span style={{ color: "var(--dim)", fontSize: 12 }}>（要有一个字段写「标题」）</span>}
      </label>
    </SubCard>
  );
}
