// 项目表单里「建飞书项目工单」的配置：先确认飞书项目 CLI（meegle）已安装并登录，
// 再用 CLI 拉空间 → 工单类型 → 建单必填字段（下拉选项）→ 角色，选好写进 project.meegle；
// 处理人可选多个（标一个默认），配自然语言分派规则；优先级规则预填 P0～P3 定义，用户可改。
import { LogIn, RefreshCw, RotateCcw, Star, X } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import {
  errText,
  meegleForm,
  meegleSpaces,
  meegleStatus,
  meegleTypes,
  meegleUsers,
  type MeegleAiField,
  type MeegleForm,
  type MeegleSpace,
  type MeegleStatus,
  type MeegleTarget,
  type MeegleType,
  type MeegleUserHit,
} from "../../api";
import { useEnvFix } from "../../hooks/useEnvFix";
import { Select } from "../ui";
import { PersonPicker, type PersonHit } from "./PersonPicker";

export const emptyMeegle = (): MeegleTarget => ({
  project_key: "",
  simple_name: "",
  space_name: "",
  work_item_type: "issue",
  work_item_type_name: "缺陷",
  fields: [],
  ai_fields: [],
  assignee: null,
  assignees: [],
  assign_rule: "",
  priority_rule: "",
  role: null,
});

/** 优先级规则默认内容，和后端 config.rs 的 DEFAULT_PRIORITY_RULE 保持一致。 */
export const DEFAULT_PRIORITY_RULE = [
  "P0：核心功能不可用、数据错误或丢失，影响全部或大量客户（如服务宕机、无法登录、订单 / 金额算错），需要立即处理。",
  "P1：主要功能异常，影响部分客户正常使用且没有替代办法，当天处理。",
  "P2：一般功能问题，有替代办法或影响范围小，本迭代内修复。",
  "P3：体验、文案、样式类小问题，不影响使用，择期处理。",
].join("\n");

type MUser = { user_key: string; name: string };

/** 候选处理人：默认处理人排第一，按 user_key 去重（旧配置只有 assignee）。 */
export function candidatesOf(t: MeegleTarget): MUser[] {
  const out: MUser[] = [];
  for (const u of [t.assignee, ...(t.assignees ?? [])]) if (u && !out.some((x) => x.user_key === u.user_key)) out.push(u);
  return out;
}

/** CLI 查询结果缓存：每次调用要一两秒，重开弹窗时直接用；点刷新清空。失败的不缓存。 */
const cache = new Map<string, Promise<unknown>>();
function cached<T>(key: string, fn: () => Promise<T>): Promise<T> {
  let hit = cache.get(key) as Promise<T> | undefined;
  if (!hit) {
    hit = fn();
    cache.set(key, hit);
    hit.catch(() => cache.delete(key));
  }
  return hit;
}
export const clearMeegleCache = () => cache.clear();

/** 默认用固定值的字段（工单模板这类和问题无关的）；其它下拉默认交给 AI 判断。 */
const FIXED_BY_DEFAULT = (key: string, ty: string) => key === "template" || ty.includes("template");

const aiOf = (f: MeegleForm["fields"][number]): MeegleAiField => ({
  field_key: f.field_key,
  field_name: f.field_name,
  field_type: f.field_type,
  options: f.options,
  fallback: f.default,
});

const isMulti = (ty: string) => ty.startsWith("multi") && ty !== "multi_text";

/** 关联工作项类字段（如「工单发现版本」）：值是另一个工作项的 id，没有下拉选项，只能由建单脚本按名称现查，不能填固定文字。 */
export const isRelated = (ty: string) => {
  const t = ty.toLowerCase();
  return t.includes("related") && (t.includes("work_item") || t.includes("workitem"));
};

/** AI 判断的可选范围限定为 allowed（按当前选项刷新名称；全被删掉时恢复全部）；默认值不在范围内就不兜底。 */
export function narrowAi(f: MeegleForm["fields"][number], allowed: string[]): MeegleAiField {
  const kept = f.options.filter((o) => allowed.includes(o.id));
  const options = kept.length ? kept : f.options;
  return { ...aiOf(f), options, fallback: options.some((o) => o.id === f.default) ? f.default : null };
}

/** 表单加载后整理字段：已配置过的保持原样（固定值 / AI 判断）；新字段模板类用空间默认值固定，其它交给 AI 判断。
 *  AI 判断的字段顺便刷新可选项。只保留当前表单里需要选的字段。 */
export function syncFields(t: MeegleTarget, form: MeegleForm): Pick<MeegleTarget, "fields" | "ai_fields"> {
  const fields: MeegleTarget["fields"] = [];
  const ai_fields: MeegleAiField[] = [];
  const prevAi = t.ai_fields ?? [];
  for (const f of form.fields) {
    if (f.auto) continue;
    const old = t.fields.find((x) => x.field_key === f.field_key);
    if (isRelated(f.field_type)) {
      // 关联工作项字段只能交给建单脚本按名称匹配；旧配置里填的固定文字建单必失败，丢掉
      ai_fields.push(aiOf(f));
      continue;
    }
    if (old) {
      fields.push(old);
      continue;
    }
    const prev = prevAi.find((x) => x.field_key === f.field_key);
    if (prev || !FIXED_BY_DEFAULT(f.field_key, f.field_type)) {
      ai_fields.push(prev ? narrowAi(f, prev.options.map((o) => o.id)) : aiOf(f));
      continue;
    }
    const opt = f.options.find((o) => o.id === f.default) ?? f.options[0];
    if (opt) fields.push({ field_key: f.field_key, field_name: f.field_name, value: isMulti(f.field_type) ? JSON.stringify([opt.id]) : opt.id, label: opt.name });
  }
  return { fields, ai_fields };
}

/** 缺哪些必填字段（保存前提示）。 */
export function missingFields(t: MeegleTarget | null | undefined, form: MeegleForm | null): string[] {
  if (!t?.project_key) return ["空间"];
  if (!form) return [];
  const ai = t.ai_fields ?? [];
  return form.fields
    .filter((f) => !f.auto && !ai.some((x) => x.field_key === f.field_key) && !t.fields.some((x) => x.field_key === f.field_key && x.value))
    .map((f) => f.field_name);
}

export function MeegleFields({ value, k, onChange }: { value: MeegleTarget | null | undefined; k: string; onChange: (t: MeegleTarget) => void }) {
  const t = value ?? emptyMeegle();
  const [st, setSt] = useState<MeegleStatus | null>(null);
  const [spaces, setSpaces] = useState<MeegleSpace[] | null>(null);
  const [types, setTypes] = useState<MeegleType[] | null>(null);
  const [form, setForm] = useState<MeegleForm | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const { fix, running } = useEnvFix();

  /** 登录状态和空间列表并行拉；force = 点了刷新，先清缓存。 */
  const check = useCallback(async (force = false) => {
    if (force) {
      clearMeegleCache();
      setForm(null);
      setTypes(null);
    }
    setErr(null);
    const spacesP = cached("spaces", meegleSpaces).catch(() => null);
    try {
      const s = await cached("status", meegleStatus);
      setSt(s);
      if (s.logged_in) setSpaces(await spacesP);
    } catch (e) {
      setErr(errText(e));
    }
  }, []);
  useEffect(() => void check(), [check]);
  // 已知没登录才不拉；还在检测登录时就和检测并行拉，省掉一轮等待
  const may = st?.logged_in !== false;

  // 选了空间就拉工单类型；选了类型就拉必填字段与角色（都走缓存）
  useEffect(() => {
    if (!may || !t.project_key) return;
    let live = true;
    cached(`types:${t.project_key}`, () => meegleTypes(t.project_key))
      .then((v) => live && setTypes(v))
      .catch((e) => live && setErr(errText(e)));
    return () => {
      live = false;
    };
  }, [may, t.project_key]);
  useEffect(() => {
    if (!may || !t.project_key || !t.work_item_type) return;
    let live = true;
    setForm(null);
    cached(`form:${t.project_key}:${t.work_item_type}`, () => meegleForm(t.project_key, t.work_item_type))
      .then((f) => {
        if (!live) return;
        setForm(f);
        const role = t.role ?? (f.suggested_role ? (f.roles.find((r) => r.role_id === f.suggested_role) ?? null) : null);
        onChange({ ...t, ...syncFields(t, f), role });
      })
      .catch((e) => live && setErr(errText(e)));
    return () => {
      live = false;
    };
    // 只在空间 / 类型变化时重新拉；t 的其它字段变化不触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [may, t.project_key, t.work_item_type]);

  const ai = t.ai_fields ?? [];
  const setField = (key: string, name: string, value: string, label: string) =>
    onChange({
      ...t,
      ai_fields: ai.filter((x) => x.field_key !== key),
      fields: [...t.fields.filter((x) => x.field_key !== key), ...(value ? [{ field_key: key, field_name: name, value, label }] : [])],
    });
  const cands = candidatesOf(t);
  const prioAi = ai.some((x) => x.field_key === "priority" || x.field_name.includes("优先级"));
  /** 加候选处理人；还没有默认处理人时，第一个加的就是默认。 */
  const addCandidate = (u: MUser) => {
    if (cands.some((x) => x.user_key === u.user_key)) return;
    onChange({ ...t, assignees: [...cands, u], assignee: t.assignee ?? u });
  };
  /** 移除候选；移除的是默认处理人时，默认改成剩下的第一个。 */
  const removeCandidate = (u: MUser) => {
    const rest = cands.filter((x) => x.user_key !== u.user_key);
    onChange({ ...t, assignees: rest, assignee: t.assignee?.user_key === u.user_key ? (rest[0] ?? null) : t.assignee });
  };
  /** AI 判断的可选范围里勾选 / 取消一个选项（至少留一个）。 */
  const toggleOpt = (f: MeegleForm["fields"][number], id: string) => {
    const cur = ai.find((x) => x.field_key === f.field_key)?.options.map((o) => o.id) ?? f.options.map((o) => o.id);
    const next = cur.includes(id) ? cur.filter((x) => x !== id) : [...cur, id];
    if (next.length === 0) return;
    onChange({ ...t, ai_fields: ai.map((x) => (x.field_key === f.field_key ? narrowAi(f, next) : x)) });
  };
  /** 切换某字段由 AI 判断 / 固定值；切到固定值时先用空间默认值占上。 */
  const setAi = (f: MeegleForm["fields"][number], on: boolean) => {
    if (on) {
      onChange({ ...t, fields: t.fields.filter((x) => x.field_key !== f.field_key), ai_fields: [...ai.filter((x) => x.field_key !== f.field_key), aiOf(f)] });
      return;
    }
    const opt = f.options.find((o) => o.id === f.default) ?? f.options[0];
    onChange({
      ...t,
      ai_fields: ai.filter((x) => x.field_key !== f.field_key),
      fields: [
        ...t.fields.filter((x) => x.field_key !== f.field_key),
        ...(opt ? [{ field_key: f.field_key, field_name: f.field_name, value: isMulti(f.field_type) ? JSON.stringify([opt.id]) : opt.id, label: opt.name }] : []),
      ],
    });
  };

  const searchUsers = useCallback(
    async (q: string): Promise<PersonHit[]> => (await meegleUsers(q)).map((u: MeegleUserHit) => ({ id: u.user_key, name: u.name, sub: u.email })),
    [],
  );

  const busy = running.has("meegle_cli") || running.has("meegle_login");
  const missing = form ? missingFields(t, form) : [];
  const autos = form?.fields.filter((f) => f.auto) ?? [];
  const pickable = form?.fields.filter((f) => !f.auto) ?? [];

  const status = !st ? (
    <span className="chip c-mut">检测中…</span>
  ) : st.logged_in ? (
    <span className="chip c-ok" data-testid={`meegle-login-${k}`} title={st.host ?? undefined}>
      已登录{st.user ? ` · ${st.user}` : ""}
    </span>
  ) : (
    <span className="chip c-err" data-testid={`meegle-login-${k}`}>
      {st.installed ? "还没有登录" : "还没有安装"}
    </span>
  );

  return (
    <SubCard
      title="飞书项目工单"
      testId={`meegle-${k}`}
      extra={
        <>
          {status}
          <button type="button" className="btn btn-sm tr" aria-label="重新检查" title="重新检查登录状态，并重新读取空间和字段" onClick={() => void check(true)}>
            <RefreshCw />
          </button>
        </>
      }
    >
      {st && !st.logged_in && (
        <div className="flex flex-wrap items-center gap-2" style={{ fontSize: 12, color: "var(--muted)" }}>
          <button type="button" className="btn btn-pri btn-sm tr" disabled={busy} onClick={() => void fix(st.installed ? "meegle_login" : "meegle_cli").then(() => check(true))}>
            <LogIn />
            {busy ? "处理中…" : st.installed ? "去登录" : "安装飞书项目 CLI"}
          </button>
          {st.installed ? "会打开一个终端窗口，按提示在浏览器里授权，授权完成这里会自动刷新" : "安装完成后点「去登录」"}
        </div>
      )}
      {may && (
        <>
          <div className="grid" style={{ gridTemplateColumns: "1fr 1fr", gap: 12 }}>
            <div>
              <label className="lbl" htmlFor={`mg-space-${k}`}>
                空间
              </label>
              <Select
                id={`mg-space-${k}`}
                testId={`mg-space-${k}`}
                placeholder={spaces === null ? "加载中…" : spaces.length ? "选择空间" : "没有可用空间（先在飞书项目里访问一次）"}
                value={t.project_key || null}
                options={(spaces ?? []).map((s) => ({ value: s.project_key, label: s.name || s.project_key }))}
                onChange={(pk) => {
                  const s = spaces?.find((x) => x.project_key === pk);
                  setTypes(null);
                  onChange({ ...emptyMeegle(), project_key: pk, simple_name: s?.simple_name ?? "", space_name: s?.name ?? "", assignee: t.assignee });
                }}
              />
            </div>
            <div>
              <label className="lbl" htmlFor={`mg-type-${k}`}>
                工单类型
              </label>
              <Select
                id={`mg-type-${k}`}
                testId={`mg-type-${k}`}
                disabled={!t.project_key}
                placeholder={types === null ? "先选空间" : "选择类型"}
                value={t.work_item_type || null}
                options={(types ?? []).map((x) => ({ value: x.type_key, label: x.name }))}
                onChange={(tk) => onChange({ ...t, work_item_type: tk, work_item_type_name: types?.find((x) => x.type_key === tk)?.name ?? tk, fields: [], ai_fields: [], role: null })}
              />
            </div>
          </div>

          {!form && t.project_key && (
            <div aria-busy="true">
              <div className="lbl" style={{ marginBottom: 6 }}>
                必填字段 <span style={{ color: "var(--dim)", fontWeight: 400 }}>正在读取…</span>
              </div>
              <div style={{ border: "1px solid var(--line)", borderRadius: 8 }}>
                {Array.from({ length: Math.max(3, t.fields.length + ai.length) }, (_, i) => (
                  <div key={i} className="flex items-center" style={{ gap: 12, height: 48, padding: "0 12px", borderTop: i ? "1px solid var(--line)" : undefined }}>
                    <span className="skel" style={{ width: 72, height: 12 }} />
                    <span className="skel" style={{ width: 128, height: 24 }} />
                    <span className="skel flex-1" style={{ height: 12 }} />
                  </div>
                ))}
              </div>
            </div>
          )}
          {form && (
            <div>
              <div className="flex items-baseline" style={{ gap: 8, marginBottom: 6 }}>
                <span className="lbl" style={{ margin: 0 }}>
                  必填字段
                </span>
                {autos.length > 0 && (
                  <span style={{ fontSize: 12, color: "var(--dim)" }} data-testid={`mg-auto-${k}`}>
                    {autos.map((f) => f.field_name).join("、")} 由机器人自动填写
                  </span>
                )}
              </div>
              <div className="grid" style={{ border: "1px solid var(--line)", borderRadius: 8 }}>
                {pickable.map((f, i) => {
                  const cur = t.fields.find((x) => x.field_key === f.field_key);
                  const isAi = ai.some((x) => x.field_key === f.field_key);
                  const multi = isMulti(f.field_type);
                  const related = isRelated(f.field_type);
                  const curId = cur ? (multi ? ((JSON.parse(cur.value) as string[])[0] ?? null) : cur.value) : null;
                  return (
                    <div
                      key={f.field_key}
                      className="grid items-center"
                      style={{ gridTemplateColumns: "96px 128px minmax(0, 1fr)", gap: 12, padding: "8px 12px", borderTop: i ? "1px solid var(--line)" : undefined, minHeight: 48 }}
                    >
                      <label htmlFor={`mg-f-${k}-${f.field_key}`} className="truncate" style={{ fontSize: 13 }} title={f.field_name}>
                        {f.field_name}
                      </label>
                      <div className="seg" role="group" aria-label={`${f.field_name}怎么填`}>
                        <button type="button" aria-pressed={isAi} data-testid={`mg-ai-${k}-${f.field_key}`} className={isAi ? "on" : ""} onClick={() => setAi(f, true)}>
                          AI 判断
                        </button>
                        {!related && (
                          <button type="button" aria-pressed={!isAi} className={!isAi ? "on" : ""} onClick={() => setAi(f, false)}>
                            固定值
                          </button>
                        )}
                      </div>
                      {isAi ? (
                        f.options.length ? (
                          <div className="flex min-w-0 flex-wrap items-center" style={{ gap: 4, padding: "4px 0" }} data-testid={`mg-ai-note-${k}-${f.field_key}`}>
                            {f.options.map((o) => {
                              const aiF = ai.find((x) => x.field_key === f.field_key);
                              const on = !aiF || aiF.options.some((x) => x.id === o.id);
                              return (
                                <button
                                  key={o.id}
                                  type="button"
                                  aria-pressed={on}
                                  title={on ? "AI 可以选这个，点一下排除" : "已排除，点一下让 AI 可以选"}
                                  className={`chip tr ${on ? "c-blue" : "c-mut"}`}
                                  style={{ cursor: "pointer", height: 22, textDecoration: on ? undefined : "line-through", opacity: on ? 1 : 0.65 }}
                                  onClick={() => toggleOpt(f, o.id)}
                                >
                                  {o.name}
                                </button>
                              );
                            })}
                            {(() => {
                              const fb = ai.find((x) => x.field_key === f.field_key)?.fallback;
                              const name = f.options.find((o) => o.id === fb)?.name;
                              return name ? <span style={{ fontSize: 11, color: "var(--dim)", marginLeft: 4 }}>拿不准时用 {name}</span> : null;
                            })()}
                          </div>
                        ) : (
                          <div style={{ fontSize: 12, color: "var(--muted)" }} data-testid={`mg-ai-note-${k}-${f.field_key}`}>
                            {related ? "建单时按名称自动匹配飞书项目里的工作项（如版本），对不上时填最新的并注明" : "按问题填写文字"}
                          </div>
                        )
                      ) : f.options.length === 0 ? (
                        <input id={`mg-f-${k}-${f.field_key}`} className="inp" value={cur?.value ?? ""} onChange={(e) => setField(f.field_key, f.field_name, e.target.value, e.target.value)} />
                      ) : (
                        <Select
                          id={`mg-f-${k}-${f.field_key}`}
                          testId={`mg-f-${k}-${f.field_key}`}
                          size="sm"
                          invalid={!cur}
                          value={curId}
                          options={f.options.map((o) => ({ value: o.id, label: o.name }))}
                          onChange={(id) => setField(f.field_key, f.field_name, multi ? JSON.stringify([id]) : id, f.options.find((o) => o.id === id)?.name ?? id)}
                        />
                      )}
                    </div>
                  );
                })}
                {pickable.length === 0 && <div style={{ padding: "10px 12px", fontSize: 12, color: "var(--muted)" }}>没有需要选的必填字段</div>}
              </div>
            </div>
          )}

          {form && (
            <div>
              <div className="flex items-center" style={{ gap: 8, marginBottom: 6 }}>
                <label className="lbl" htmlFor={`mg-prio-${k}`} style={{ margin: 0 }}>
                  优先级规则
                </label>
                <span style={{ fontSize: 12, color: "var(--dim)" }}>
                  {prioAi ? "机器人按这个规则判断优先级，可以改成你们团队的标准" : "优先级当前是固定值，这条规则不生效"}
                </span>
                <span className="flex-1" />
                {!!t.priority_rule?.trim() && t.priority_rule !== DEFAULT_PRIORITY_RULE && (
                  <button type="button" className="btn btn-ghost btn-sm tr" onClick={() => onChange({ ...t, priority_rule: "" })}>
                    <RotateCcw />
                    恢复默认
                  </button>
                )}
              </div>
              <textarea
                id={`mg-prio-${k}`}
                className="inp"
                rows={5}
                value={t.priority_rule?.trim() ? t.priority_rule : DEFAULT_PRIORITY_RULE}
                onChange={(e) => onChange({ ...t, priority_rule: e.target.value })}
              />
            </div>
          )}

          {t.project_key && (
            <div className="grid" style={{ gridTemplateColumns: "1fr 1fr", gap: 12 }}>
              <div>
                <label className="lbl" htmlFor={`mg-role-${k}`}>
                  处理人角色
                </label>
                <Select
                  id={`mg-role-${k}`}
                  testId={`mg-role-${k}`}
                  disabled={!form}
                  placeholder={form ? "不指定" : (t.role?.role_name ?? "加载中…")}
                  value={form ? (t.role?.role_id ?? null) : null}
                  options={(form?.roles ?? []).map((r) => ({ value: r.role_id, label: r.role_name }))}
                  onChange={(id) => onChange({ ...t, role: form?.roles.find((r) => r.role_id === id) ?? null })}
                />
              </div>
              <div>
                <label className="lbl" htmlFor={`mg-user-${k}`}>
                  添加处理人<span style={{ color: "var(--dim)", fontWeight: 400 }}>（可多选，点星标设为默认）</span>
                </label>
                <PersonPicker
                  id={`mg-user-${k}`}
                  placeholder="输入姓名或邮箱搜索"
                  value={null}
                  search={searchUsers}
                  onChange={(v) => v && addCandidate({ user_key: v.id, name: v.name })}
                />
              </div>
              {cands.length > 0 && (
                <div className="flex flex-wrap" style={{ gridColumn: "1 / -1", gap: 6 }} data-testid={`mg-cands-${k}`}>
                  {cands.map((u) => {
                    const isDef = t.assignee?.user_key === u.user_key;
                    return (
                      <span key={u.user_key} className={`chip ${isDef ? "c-blue" : "c-mut"}`} style={{ height: 26, paddingRight: 4, gap: 4 }} data-testid={`mg-cand-${k}-${u.name}`}>
                        <button
                          type="button"
                          className="lnk"
                          aria-label={isDef ? `${u.name} 是默认处理人` : `设 ${u.name} 为默认处理人`}
                          aria-pressed={isDef}
                          title={isDef ? "默认处理人" : "设为默认处理人"}
                          style={{ display: "inline-flex", color: isDef ? "var(--warning-fg)" : "var(--dim)" }}
                          onClick={() => onChange({ ...t, assignee: u })}
                        >
                          <Star style={{ width: 13, height: 13, fill: isDef ? "currentColor" : "none" }} />
                        </button>
                        {u.name}
                        {isDef && <span style={{ fontSize: 11, opacity: 0.8 }}>默认</span>}
                        <button type="button" className="lnk" aria-label={`移除 ${u.name}`} style={{ display: "inline-flex", color: "var(--dim)" }} onClick={() => removeCandidate(u)}>
                          <X style={{ width: 13, height: 13 }} />
                        </button>
                      </span>
                    );
                  })}
                </div>
              )}
              {cands.length > 1 && (
                <div style={{ gridColumn: "1 / -1" }}>
                  <label className="lbl" htmlFor={`mg-assign-${k}`}>
                    分派规则<span style={{ color: "var(--dim)", fontWeight: 400 }}>（可选，用自然语言写什么问题派给谁；不写就都派给默认处理人）</span>
                  </label>
                  <textarea
                    id={`mg-assign-${k}`}
                    className="inp"
                    rows={2}
                    placeholder={`例如：前端页面、样式问题派给${cands[1]?.name ?? "张三"}；数据和接口问题派给${cands[0]?.name ?? "李四"}；判断不了的派给默认处理人`}
                    value={t.assign_rule ?? ""}
                    onChange={(e) => onChange({ ...t, assign_rule: e.target.value })}
                  />
                </div>
              )}
            </div>
          )}

          {missing.length > 0 && (
            <div className="alert-err" style={{ fontSize: 12, padding: "6px 10px" }} data-testid={`meegle-missing-${k}`}>
              还没选：{missing.join("、")}（不选的话机器人建单会失败）
            </div>
          )}
        </>
      )}
      {err && (
        <div className="alert-err" style={{ fontSize: 12, padding: "6px 10px" }} data-testid={`meegle-error-${k}`}>
          {err}
        </div>
      )}
    </SubCard>
  );
}

/** 记录方式下的子配置卡片：标题行（标题 + 右侧状态 / 操作）+ 纵向排列的内容。 */
export function SubCard({ title, extra, testId, children }: { title: string; extra?: ReactNode; testId?: string; children: ReactNode }) {
  return (
    <section style={{ border: "1px solid var(--line)", borderRadius: 10, background: "var(--card)", marginTop: 12 }} data-testid={testId}>
      <header className="flex items-center" style={{ gap: 8, padding: "10px 14px", borderBottom: "1px solid var(--line)" }}>
        <span style={{ fontWeight: 600, fontSize: 13 }}>{title}</span>
        <span className="flex-1" />
        {extra}
      </header>
      <div className="grid" style={{ gap: 14, padding: 14 }}>
        {children}
      </div>
    </section>
  );
}
