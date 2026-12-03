// 流程模板：机器人的工作说明书（渲染后写进每个群工作目录的 CLAUDE.md / AGENTS.md）。
// 左边列出内置 / 自建模板和各有几个机器人在用；右边编辑正文，点变量插入到光标处。
// 新建时填中文名称和用途，从现有模板复制、用本机 AI 起草或从基础骨架开始；自建模板可改名、删除（有机器人在用时不让删）。
import { Braces, Copy, LayoutTemplate, PanelRightClose, PanelRightOpen, Plus, RotateCcw, Save, Sparkles, Trash2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  createTemplate,
  deleteTemplate,
  draftTemplate,
  errText,
  getTemplate,
  listTemplates,
  resetTemplate,
  saveTemplate,
  updateTemplateMeta,
  type TemplateInfo,
} from "../../api";
import { PageHead, useToast } from "../common";
import { EmptyState, LoadingState, Modal, Segmented, Select, useConfirm } from "../ui";
import { templateName } from "../tabs/OverviewTab";
import Markdown from "../skills/Markdown";

const PREVIEW_KEY = "beetle.templates.preview";

/** 模板里能用的变量（和后端 templates::VAR_KEYS 一致），按群自动替换：[变量名, 按钮上的短名, 说明]。 */
export const TEMPLATE_VARS: [string, string, string][] = [
  ["GROUP_NAME", "群名称", "飞书群名称"],
  ["CHAT_ID", "群 ID", "飞书群 chatId"],
  ["PROJECTS_BLOCK", "项目清单", "本群可查的项目清单（说明、仓库、数据源、记录方式）"],
  ["DOC_URL", "记录文档", "本群的记录文档链接"],
  ["SKILLS_DIR", "技能目录", "技能目录（代码同步、查库、读群聊等脚本都在这里）"],
  ["PYTHON", "Python", "Python 解释器路径"],
  ["NODE", "Node", "Node 路径"],
  ["BEETLE_EXE", "客户端", "Beetle 客户端路径（直连查库用）"],
];

export const titleOf = (t: TemplateInfo) => (t.title && t.title !== t.name ? t.title : templateName(t.name));

const skeleton = (title: string) => `# ${title || "新模板"}（{{GROUP_NAME}}）

你是飞书群「{{GROUP_NAME}}」（chatId \`{{CHAT_ID}}\`）里的机器人。群里有人 @你 时触发。

这是**无人值守的自动任务**：没有人会回答你的问题，也不要等确认，直接按下面的流程做。

## 输出规则

- 只在最后输出一次最终回复，就是发到群里的那条消息。
- 群里看不到 markdown 渲染：不要用表格、加粗、# 标题，用【】分节、数字编号。

## 可查的项目

{{PROJECTS_BLOCK}}

## 流程

1. 读问题：prompt 里的消息就是问题。
2. 同步最新代码：\`{{PYTHON}} {{SKILLS_DIR}}/code-sync/scripts/sync_code.py <项目名>\`。
3.

## 最终回复

【结论】
……

## 硬规则

- 不改代码、不 commit、不 push。
- 查库只读，严格按 \`{{SKILLS_DIR}}/db-query/SKILL.md\` 查。
- 不自己发飞书消息，回复由客户端发送。
`;

type Start = "copy" | "ai" | "blank";

/** 新建流程模板弹窗。流程模板页和新建机器人向导共用。 */
export function NewTemplateDialog({
  templates,
  from,
  onClose,
  onCreated,
}: {
  templates: TemplateInfo[];
  /** 「复制为新模板」时预选的模板 */
  from?: string;
  onClose: () => void;
  onCreated: (name: string) => void;
}) {
  const [title, setTitle] = useState(from ? `${titleOf(templates.find((t) => t.name === from) ?? { name: from, builtin: false, modified: false })} 副本` : "");
  const [desc, setDesc] = useState("");
  const [start, setStart] = useState<Start>(from ? "copy" : "ai");
  const [copyFrom, setCopyFrom] = useState<string>(from ?? templates[0]?.name ?? "bug-hunt");
  const [ask, setAsk] = useState("");
  const [draft, setDraft] = useState("");
  const [drafting, setDrafting] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(
    () => () => {
      alive.current = false;
    },
    [],
  );

  const runDraft = async () => {
    setError(null);
    setDrafting(true);
    try {
      const text = await draftTemplate([title && `名称：${title}`, desc && `用途：${desc}`, ask].filter(Boolean).join("\n"));
      if (alive.current) setDraft(text);
    } catch (e) {
      if (alive.current) setError(errText(e));
    } finally {
      if (alive.current) setDrafting(false);
    }
  };

  const submit = async () => {
    setError(null);
    setBusy(true);
    try {
      const content = start === "copy" ? await getTemplate(copyFrom) : start === "ai" ? draft : skeleton(title.trim());
      const name = await createTemplate(title, desc, content);
      onCreated(name);
    } catch (e) {
      setError(errText(e));
      setBusy(false);
    }
  };

  const ready = title.trim() !== "" && (start !== "ai" || draft.trim() !== "") && !drafting;
  return (
    <Modal
      title="新建流程模板"
      icon={LayoutTemplate}
      subtitle="流程模板是机器人的工作说明书：群里有人 @ 它时，它按这份说明做事"
      width={620}
      onClose={onClose}
      closeDisabled={busy}
      footer={
        <>
          <button type="button" className="btn tr" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button type="button" className="btn btn-pri tr" disabled={busy || !ready} onClick={() => void submit()}>
            <Plus />
            {busy ? "创建中…" : "创建并编辑"}
          </button>
        </>
      }
    >
      <div className="grid" style={{ gap: 12 }}>
        <div
          className="grid"
          style={{
            gridTemplateColumns: "minmax(0, 1fr) minmax(0, 2fr)",
            gap: 12,
          }}
        >
          <div>
            <label className="lbl" htmlFor="tpl-title">
              名称
            </label>
            <input id="tpl-title" className="inp" maxLength={30} placeholder="例如：业务助手" value={title} onChange={(e) => setTitle(e.target.value)} />
          </div>
          <div>
            <label className="lbl" htmlFor="tpl-desc">
              用途说明（选填）
            </label>
            <input
              id="tpl-desc"
              className="inp"
              maxLength={200}
              placeholder="一句话说明这个机器人做什么"
              value={desc}
              onChange={(e) => setDesc(e.target.value)}
            />
          </div>
        </div>
        <div>
          <span className="lbl">从哪里开始</span>
          <Segmented
            ariaLabel="从哪里开始"
            size="md"
            value={start}
            onChange={(v) => setStart(v)}
            options={[
              { value: "ai", label: "用 AI 起草" },
              { value: "copy", label: "复制现有模板" },
              { value: "blank", label: "基础骨架" },
            ]}
          />
        </div>
        {start === "copy" && (
          <div>
            <label className="lbl" htmlFor="tpl-from">
              复制哪个模板
            </label>
            <Select
              id="tpl-from"
              value={copyFrom}
              onChange={setCopyFrom}
              options={templates.map((t) => ({
                value: t.name,
                label: titleOf(t),
              }))}
            />
          </div>
        )}
        {start === "blank" && (
          <div style={{ color: "var(--muted)", fontSize: 12 }}>从一份带好输出规则、项目清单和硬规则的骨架开始，创建后在编辑器里补流程。</div>
        )}
        {start === "ai" && (
          <div className="grid" style={{ gap: 8 }}>
            <div>
              <label className="lbl" htmlFor="tpl-ask">
                想让机器人做什么
              </label>
              <textarea
                id="tpl-ask"
                className="inp"
                rows={3}
                style={{
                  height: "auto",
                  padding: "8px 10px",
                  resize: "vertical",
                }}
                placeholder="例如：群里有人问业绩、合同、回款数据时，先读代码弄清口径，再只读查库给出结果；个人工资只给汇总"
                value={ask}
                disabled={drafting}
                onChange={(e) => setAsk(e.target.value)}
              />
            </div>
            <div className="flex items-center gap-2">
              <button type="button" className="btn tr" disabled={drafting || !ask.trim()} onClick={() => void runDraft()}>
                <Sparkles />
                {drafting ? "起草中…" : draft ? "重新起草" : "生成草稿"}
              </button>
              <span style={{ color: "var(--muted)", fontSize: 12 }}>
                {drafting ? "正在用本机 Claude Code / Codex 起草，一般要半分钟到两分钟" : "用本机的 Claude Code / Codex 生成，生成后可以直接改"}
              </span>
            </div>
            {drafting && <LoadingState text="起草中…" />}
            {draft && !drafting && (
              <textarea
                className="code scroll"
                aria-label="草稿内容"
                spellCheck={false}
                style={{ height: 240 }}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
              />
            )}
          </div>
        )}
        {error && (
          <div className="alert-err" role="alert">
            {error}
          </div>
        )}
      </div>
    </Modal>
  );
}

/** focus：从机器人页跳过来时要选中的模板；name 为空串表示打开后直接新建。seq 每次跳转递增。 */
export default function TemplatesPage({ focus }: { focus?: { name: string; seq: number } | null }) {
  const toast = useToast();
  const confirm = useConfirm();
  const [templates, setTemplates] = useState<TemplateInfo[] | null>(null);
  const [selected, setSelected] = useState<string>(focus?.name || "bug-hunt");
  const [content, setContent] = useState("");
  const [loaded, setLoaded] = useState("");
  const [title, setTitle] = useState("");
  const [desc, setDesc] = useState("");
  const [saveError, setSaveError] = useState<string | null>(null);
  const [creating, setCreating] = useState<{ from?: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const editor = useRef<HTMLTextAreaElement>(null);
  const previewPane = useRef<HTMLDivElement>(null);
  /** 右侧预览开关，记在本机（读写失败就用默认的「开」） */
  const [preview, setPreview] = useState(() => {
    try {
      return localStorage.getItem(PREVIEW_KEY) !== "off";
    } catch {
      return true;
    }
  });
  const togglePreview = () =>
    setPreview((on) => {
      try {
        localStorage.setItem(PREVIEW_KEY, on ? "off" : "on");
      } catch {
        /* 存不了就只在本次生效 */
      }
      return !on;
    });
  /** 被带着滚的那一边：它自己触发的滚动事件不再反推回去，免得两边来回弹 */
  const follower = useRef<HTMLElement | null>(null);
  /** 左右双向联动：滚哪一边，另一边按同样的比例滚到对应位置 */
  const syncScroll = (from: HTMLElement | null, to: HTMLElement | null) => {
    if (!from || !to) return;
    if (follower.current === from) {
      follower.current = null;
      return;
    }
    const max = from.scrollHeight - from.clientHeight;
    const target = max > 0 ? (from.scrollTop / max) * (to.scrollHeight - to.clientHeight) : 0;
    if (Math.abs(to.scrollTop - target) < 1) return;
    follower.current = to;
    to.scrollTop = target;
    // 滚到头时赋值不一定触发滚动事件：下一帧兜底清掉标记，免得吞掉用户下一次手动滚动
    requestAnimationFrame(() => {
      if (follower.current === to) follower.current = null;
    });
  };

  const reload = useCallback(async () => {
    try {
      const list = await listTemplates();
      setTemplates(list);
      return list;
    } catch (e) {
      toast(errText(e), "err");
      return null;
    }
  }, [toast]);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    if (!focus) return;
    if (focus.name) setSelected(focus.name);
    else setCreating({});
  }, [focus]);

  const info = templates?.find((t) => t.name === selected);
  const metaTitle = info ? titleOf(info) : "";
  const metaDesc = info?.description ?? "";

  useEffect(() => {
    let live = true;
    setSaveError(null);
    getTemplate(selected)
      .then((t) => {
        if (!live) return;
        setContent(t);
        setLoaded(t);
      })
      .catch((e) => live && setSaveError(errText(e)));
    return () => {
      live = false;
    };
  }, [selected]);

  useEffect(() => {
    setTitle(metaTitle);
    setDesc(metaDesc);
  }, [selected, metaTitle, metaDesc]);

  const metaDirty = !!info && !info.builtin && (title.trim() !== metaTitle || desc.trim() !== metaDesc);
  const dirty = content !== loaded || metaDirty;

  const pick = async (name: string) => {
    if (name === selected) return;
    if (dirty) {
      const ok = await confirm({
        title: "放弃修改",
        message: "模板有未保存的修改，确定放弃吗？",
        confirmText: "放弃修改",
        danger: true,
      });
      if (!ok) return;
    }
    setSelected(name);
  };

  const insertVar = (key: string) => {
    const el = editor.current;
    const token = `{{${key}}}`;
    if (!el) return setContent((c) => c + token);
    const s = el.selectionStart ?? content.length;
    const e = el.selectionEnd ?? s;
    setContent(content.slice(0, s) + token + content.slice(e));
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(s + token.length, s + token.length);
    });
  };

  const save = async () => {
    setSaveError(null);
    setBusy(true);
    try {
      if (metaDirty) await updateTemplateMeta(selected, title, desc);
      if (content !== loaded) await saveTemplate(selected, content);
      setLoaded(content);
      await reload();
      toast("模板已保存，下次运行生效");
    } catch (e) {
      setSaveError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  const reset = async () => {
    const ok = await confirm({
      title: "恢复内置模板",
      message: `确定把「${metaTitle}」恢复成内置版本吗？你的修改会被删除。`,
      confirmText: "恢复",
      danger: true,
    });
    if (!ok) return;
    setSaveError(null);
    try {
      await resetTemplate(selected);
      const t = await getTemplate(selected);
      setContent(t);
      setLoaded(t);
      await reload();
      toast("已恢复内置模板");
    } catch (e) {
      setSaveError(errText(e));
    }
  };

  const remove = async () => {
    const ok = await confirm({
      title: "删除模板",
      message: `确定删除「${metaTitle}」吗？删除后不能恢复。`,
      confirmText: "删除",
      danger: true,
    });
    if (!ok) return;
    setSaveError(null);
    try {
      await deleteTemplate(selected);
      toast(`已删除模板「${metaTitle}」`);
      await reload();
      setSelected("bug-hunt");
    } catch (e) {
      setSaveError(errText(e));
    }
  };

  const onCreated = async (name: string) => {
    setCreating(null);
    await reload();
    setSelected(name);
    toast("模板已创建，改好后点「保存模板」");
  };

  const groups: [string, TemplateInfo[]][] = templates
    ? [
        ["内置", templates.filter((t) => t.builtin)],
        ["自建", templates.filter((t) => !t.builtin)],
      ]
    : [];
  const usedBy = info?.used_by ?? [];

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <PageHead
        title="流程模板"
        sub="机器人的工作说明书，按群替换变量后写进每个群工作目录的 CLAUDE.md / AGENTS.md"
        right={
          <button type="button" className="btn btn-pri tr" onClick={() => setCreating({})}>
            <Plus />
            新建模板
          </button>
        }
      />
      {!templates ? (
        <LoadingState text="正在读取模板…" />
      ) : (
        <div
          className="grid min-h-0 flex-1"
          style={{
            gridTemplateColumns: "clamp(220px, 26%, 300px) minmax(0, 1fr)",
          }}
        >
          <div className="scroll" style={{ borderRight: "1px solid var(--line)", padding: 8 }} role="listbox" aria-label="模板列表">
            {groups.map(([label, list]) => (
              <div key={label} style={{ marginBottom: 8 }}>
                <div
                  style={{
                    color: "var(--dim)",
                    fontSize: 12,
                    padding: "8px 8px 4px",
                  }}
                >
                  {label} {list.length}
                </div>
                {list.length === 0 && (
                  <div
                    style={{
                      color: "var(--dim)",
                      fontSize: 12,
                      padding: "4px 8px",
                    }}
                  >
                    还没有自建模板，点右上角「新建模板」
                  </div>
                )}
                {list.map((t) => (
                  <button
                    key={t.name}
                    type="button"
                    role="option"
                    aria-selected={selected === t.name}
                    className={`bot-row tr ${selected === t.name ? "on" : ""}`}
                    style={{ width: "100%", textAlign: "left" }}
                    onClick={() => void pick(t.name)}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate" style={{ fontWeight: 600 }}>
                          {titleOf(t)}
                        </span>
                        {t.builtin && t.modified && (
                          <span className="chip c-warn" style={{ height: 18, fontSize: 11 }}>
                            已修改
                          </span>
                        )}
                      </div>
                      <div
                        className="truncate"
                        style={{
                          color: "var(--muted)",
                          fontSize: 12,
                          marginTop: 2,
                        }}
                      >
                        {t.description || (t.builtin ? "内置模板" : "自建模板")}
                      </div>
                    </div>
                    <span
                      className="mono"
                      style={{
                        fontSize: 12,
                        color: t.used_by?.length ? "var(--muted)" : "var(--dim)",
                      }}
                      title="在用的机器人数"
                    >
                      {t.used_by?.length ?? 0}
                    </span>
                  </button>
                ))}
              </div>
            ))}
          </div>

          {info ? (
            <div className="flex min-h-0 flex-col" style={{ padding: 16, gap: 10 }}>
              <div className="flex flex-wrap items-center" style={{ gap: 8 }}>
                <span style={{ fontSize: 15, fontWeight: 600 }}>{metaTitle}</span>
                <span className={`chip ${info.builtin ? "c-mut" : "c-blue"}`} style={{ height: 20, fontSize: 11 }}>
                  {info.builtin ? (info.modified ? "内置 · 已修改" : "内置") : "自建"}
                </span>
                <span style={{ color: "var(--muted)", fontSize: 12 }}>{usedBy.length ? `${usedBy.join("、")} 在用` : "还没有机器人在用"}</span>
              </div>
              {info.builtin ? (
                metaDesc && <div style={{ color: "var(--muted)", fontSize: 12 }}>{metaDesc}</div>
              ) : (
                <div
                  className="grid"
                  style={{
                    gridTemplateColumns: "minmax(0, 1fr) minmax(0, 2fr)",
                    gap: 10,
                  }}
                >
                  <input className="inp" aria-label="模板名称" maxLength={30} value={title} onChange={(e) => setTitle(e.target.value)} />
                  <input
                    className="inp"
                    aria-label="用途说明"
                    maxLength={200}
                    placeholder="一句话说明这个模板做什么"
                    value={desc}
                    onChange={(e) => setDesc(e.target.value)}
                  />
                </div>
              )}
              <div className="tpl-editor flex min-h-0 flex-1 flex-col">
                <div className="tpl-toolbar" role="toolbar" aria-label="插入变量">
                  <span className="tpl-toolbar-label">
                    <Braces />
                    插入变量
                  </span>
                  {TEMPLATE_VARS.map(([k, short, d]) => (
                    <button
                      key={k}
                      type="button"
                      className="tpl-var tr"
                      aria-label={`{{${k}}}`}
                      title={`插入 {{${k}}}：${d}，按群自动替换`}
                      onClick={() => insertVar(k)}
                    >
                      {short}
                    </button>
                  ))}
                  <span className="tpl-toolbar-meta mono">{content.split("\n").length} 行</span>
                  <button
                    type="button"
                    className={`tpl-var tpl-preview-toggle tr ${preview ? "on" : ""}`}
                    aria-pressed={preview}
                    title={preview ? "关闭右侧预览" : "在右侧预览排版效果"}
                    onClick={() => togglePreview()}
                  >
                    {preview ? <PanelRightClose /> : <PanelRightOpen />}
                    预览
                  </button>
                </div>
                <div className="tpl-body">
                  <textarea
                    ref={editor}
                    className="tpl-textarea scroll"
                    spellCheck={false}
                    aria-label="模板内容"
                    value={content}
                    onChange={(e) => setContent(e.target.value)}
                    onScroll={() => syncScroll(editor.current, previewPane.current)}
                  />
                  {preview && (
                    <div
                      ref={previewPane}
                      className="tpl-preview scroll"
                      aria-label="预览"
                      role="region"
                      onScroll={() => syncScroll(previewPane.current, editor.current)}
                    >
                      <Markdown text={content} />
                    </div>
                  )}
                </div>
              </div>
              {saveError && (
                <div className="alert-err" role="alert" style={{ fontSize: 12 }}>
                  {saveError}
                </div>
              )}
              <div className="flex flex-wrap items-center justify-end gap-2">
                {dirty && (
                  <span
                    style={{
                      color: "var(--warning-fg)",
                      fontSize: 12,
                      marginRight: "auto",
                    }}
                  >
                    有未保存的修改
                  </span>
                )}
                {!info.builtin && (
                  <button
                    type="button"
                    className="btn btn-danger tr"
                    disabled={busy || usedBy.length > 0}
                    title={usedBy.length ? "还有机器人在用，先给它们换成别的模板" : undefined}
                    onClick={() => void remove()}
                  >
                    <Trash2 />
                    删除
                  </button>
                )}
                {info.builtin && info.modified && (
                  <button type="button" className="btn tr" disabled={busy} onClick={() => void reset()}>
                    <RotateCcw />
                    恢复内置
                  </button>
                )}
                <button type="button" className="btn tr" disabled={busy} onClick={() => setCreating({ from: selected })}>
                  <Copy />
                  复制为新模板
                </button>
                <button type="button" className="btn btn-pri tr" disabled={busy || !dirty} onClick={() => void save()}>
                  <Save />
                  保存模板
                </button>
              </div>
            </div>
          ) : (
            <div className="grid place-items-center">
              <EmptyState icon={LayoutTemplate} title="选择左侧的模板" desc="查看和编辑它的工作说明" />
            </div>
          )}
        </div>
      )}
      {creating && templates && (
        <NewTemplateDialog templates={templates} from={creating.from} onClose={() => setCreating(null)} onCreated={(n) => void onCreated(n)} />
      )}
    </div>
  );
}
