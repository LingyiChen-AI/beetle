// 技能与模板：勾选技能；选择本机器人用哪份流程模板（只读预览）。模板的新建、编辑、删除在「流程模板」页。
import { Check, PencilLine, Plus } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { errText, getTemplate, listSkills, listTemplates, saveBot, type BotView, type SkillInfo, type TemplateInfo } from "../../api";
import { useToast } from "../common";
import { titleOf } from "../pages/TemplatesPage";
import { Checkbox, EmptyState } from "../ui";

export default function SkillsTab({
  view,
  onChanged,
  onGoTemplates,
}: {
  view: BotView;
  onChanged: () => Promise<void> | void;
  /** 打开流程模板页并选中某个模板；空串 = 打开后新建 */
  onGoTemplates?: (name: string) => void;
}) {
  const { bot } = view;
  const toast = useToast();
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [templates, setTemplates] = useState<TemplateInfo[]>([]);
  const [preview, setPreview] = useState("");
  const [previewError, setPreviewError] = useState<string | null>(null);

  const reloadTemplates = useCallback(async () => {
    try {
      setTemplates(await listTemplates());
    } catch (e) {
      toast(errText(e), "err");
    }
  }, [toast]);

  useEffect(() => {
    listSkills()
      .then(setSkills)
      .catch((e) => toast(errText(e), "err"));
    void reloadTemplates();
  }, [reloadTemplates, toast]);

  useEffect(() => {
    let alive = true;
    setPreviewError(null);
    getTemplate(bot.template)
      .then((t) => alive && setPreview(t))
      .catch((e) => alive && setPreviewError(errText(e)));
    return () => {
      alive = false;
    };
  }, [bot.template]);

  // 审查 S6：保存是整份机器人配置，连点两下时第二次会拿着刷新前的旧快照把第一次的勾选冲掉。
  // 保存到刷新完成之前禁用勾选 / 改模板，保证每次都基于最新的 view.bot。
  const [busy, setBusy] = useState(false);
  const saveSerial = async (next: typeof bot, ok?: string) => {
    if (busy) return;
    setBusy(true);
    try {
      await saveBot(next);
      await onChanged();
      await reloadTemplates();
      if (ok) toast(ok);
    } catch (e) {
      toast(errText(e), "err");
    } finally {
      setBusy(false);
    }
  };

  const toggleSkill = (name: string) => {
    const on = bot.skills.includes(name);
    return saveSerial({
      ...bot,
      skills: on ? bot.skills.filter((s) => s !== name) : [...bot.skills, name],
    });
  };

  const useTemplate = (t: TemplateInfo) => {
    if (t.name === bot.template) return;
    return saveSerial({ ...bot, template: t.name }, `本机器人改用模板「${titleOf(t)}」，下次运行生效`);
  };

  const current = templates.find((t) => t.name === bot.template);

  return (
    <div className="grid min-h-0 flex-1" style={{ gridTemplateColumns: "clamp(260px, 36%, 360px) minmax(0, 1fr)" }}>
      <div className="scroll" style={{ borderRight: "1px solid var(--line)", padding: 16 }}>
        <div className="flex items-center justify-between" style={{ marginBottom: 10 }}>
          <div style={{ fontWeight: 600 }}>
            技能{" "}
            <span style={{ color: "var(--dim)", fontWeight: 400 }}>
              已启用 {bot.skills.filter((s) => skills.some((x) => x.name === s)).length}/{skills.length}
            </span>
          </div>
        </div>
        {skills.length === 0 && <EmptyState compact title="没有可用的技能" desc="技能随客户端打包，读取失败时重启客户端再试" />}
        <div className="grid" style={{ gap: 6 }}>
          {skills.map((s) => (
            <Checkbox
              key={s.name}
              variant="card"
              checked={bot.skills.includes(s.name)}
              ariaLabel={s.display_name}
              disabled={busy}
              onChange={() => void toggleSkill(s.name)}
              label={s.display_name}
              description={s.description || undefined}
            />
          ))}
        </div>
      </div>

      <div className="flex min-h-0 flex-col" style={{ padding: 16, gap: 10 }}>
        <div className="flex items-center" style={{ gap: 10 }}>
          <div style={{ fontWeight: 600, whiteSpace: "nowrap" }}>流程模板</div>
          <div className="flex-1" />
          {onGoTemplates && (
            <button type="button" className="btn btn-sm tr" onClick={() => onGoTemplates("")}>
              <Plus />
              新建模板
            </button>
          )}
        </div>
        <div
          className="grid"
          role="radiogroup"
          aria-label="流程模板"
          style={{
            gridTemplateColumns: "repeat(auto-fill, minmax(180px, 1fr))",
            gap: 8,
          }}
        >
          {templates.map((t) => (
            <button
              key={t.name}
              type="button"
              role="radio"
              aria-checked={t.name === bot.template}
              aria-label={titleOf(t)}
              disabled={busy}
              className={`opt tr ${t.name === bot.template ? "on" : ""}`}
              style={{ textAlign: "left" }}
              onClick={() => void useTemplate(t)}
            >
              <div className="flex items-center gap-1.5">
                <span className="truncate" style={{ fontWeight: 600 }}>
                  {titleOf(t)}
                </span>
                {t.name === bot.template && (
                  <Check
                    style={{
                      width: 14,
                      height: 14,
                      color: "var(--accent-text)",
                      flex: "none",
                    }}
                  />
                )}
              </div>
              <div
                style={{
                  color: "var(--muted)",
                  fontSize: 12,
                  marginTop: 4,
                  lineHeight: 1.5,
                }}
                className="line-clamp-2"
              >
                {t.description || (t.builtin ? "内置模板" : "自建模板")}
              </div>
            </button>
          ))}
        </div>
        <div className="flex items-center" style={{ gap: 8, color: "var(--muted)", fontSize: 12 }}>
          <span>
            正在用「{current ? titleOf(current) : bot.template}」· 生成到每个群工作目录的 <span className="mono">CLAUDE.md</span>
          </span>
          <div className="flex-1" />
          {onGoTemplates && (
            <button type="button" className="btn btn-sm tr" onClick={() => onGoTemplates(bot.template)}>
              <PencilLine />
              编辑这份模板
            </button>
          )}
        </div>
        {previewError ? (
          <div className="alert-err" role="alert" style={{ fontSize: 12 }}>
            {previewError}
          </div>
        ) : (
          <textarea className="code scroll flex-1" style={{ minHeight: 220 }} readOnly spellCheck={false} aria-label="模板预览" value={preview} />
        )}
      </div>
    </div>
  );
}
