// 机器人设置：名称、引擎、模型、超时、并发、App ID / Secret、禁止清单追加、删除。
import { openUrl } from "@tauri-apps/plugin-opener";
import { ExternalLink, Eye, EyeOff, Lock, RefreshCw, Save, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { deleteBot, errText, listEngineModels, saveBot, startBot, stopBot, type Bot, type BotView, type ModelOption, type TriggerMode } from "../../api";
import { useToast } from "../common";
import { Checkbox, NumberInput, Segmented, Select, useConfirm, type SelectOption } from "../ui";
import P2pAccessCard from "./P2pAccessCard";

export const TRIGGER_MODES: [TriggerMode, string][] = [
  ["mention", "@ 机器人"],
  ["pr_link", "群里发 PR 链接自动触发"],
  ["both", "两者都可"],
];

/** 回复格式：[是否用卡片, 文案]；默认普通气泡。 */
export const REPLY_FORMATS: [boolean, string][] = [
  [false, "普通气泡"],
  [true, "卡片"],
];

/**
 * 模型下拉的选项：第一项「默认」（不指定），其后是实时取到的模型。后端给的显示名形如「名称 · 说明」，
 * 拆成选项标题和说明，说明末尾带上模型 ID。已保存的模型不在列表里（还在加载、换了账号）时也保留一项，免得显示成空。
 */
export function modelOptions(models: ModelOption[] | null, current: string | null | undefined): SelectOption<string>[] {
  const opts: SelectOption<string>[] = [{ value: "", label: "默认", description: "用引擎自己的默认模型" }];
  for (const m of models ?? []) {
    const [name, ...rest] = m.label.split(" · ");
    const desc = [...rest, name === m.id ? "" : m.id].filter(Boolean).join(" · ");
    opts.push({ value: m.id, label: name || m.id, description: desc || undefined });
  }
  const cur = current?.trim();
  if (cur && !opts.some((o) => o.value === cur)) opts.push({ value: cur, label: cur, description: "当前已保存的模型" });
  return opts;
}

export default function ConfigTab({
  view,
  onChanged,
  onDeleted,
}: {
  view: BotView;
  onChanged: () => Promise<void> | void;
  onDeleted: () => void;
}) {
  const toast = useToast();
  const confirm = useConfirm();
  const [form, setForm] = useState<Bot>(view.bot);
  const [deny, setDeny] = useState(view.bot.extra_deny.join("\n"));
  const [secret, setSecret] = useState("");
  const [showSecret, setShowSecret] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // 切换机器人时重置表单
  useEffect(() => {
    setForm(view.bot);
    setDeny(view.bot.extra_deny.join("\n"));
    setSecret("");
    setError(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view.bot.id]);

  const set = <K extends keyof Bot>(k: K, v: Bot[K]) => setForm((f) => ({ ...f, [k]: v }));

  // 模型候选：按当前选的引擎取（后端缓存 30 分钟；点刷新强制重新取）
  const [models, setModels] = useState<ModelOption[] | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  useEffect(() => {
    let alive = true;
    setModels(null);
    listEngineModels(form.engine)
      .then((m) => alive && setModels(m))
      .catch(() => alive && setModels([]));
    return () => {
      alive = false;
    };
  }, [form.engine]);
  const refreshModels = async () => {
    const engine = form.engine;
    setRefreshing(true);
    try {
      const m = await listEngineModels(engine, true);
      setModels(m);
      toast(m.length ? `已刷新，${m.length} 个模型可选` : "没取到模型列表（引擎没装或没登录）", m.length ? "ok" : "warn");
    } catch (e) {
      toast(`刷新失败：${errText(e)}`, "err");
    } finally {
      setRefreshing(false);
    }
  };

  const appIdChanged = form.app_id.trim() !== view.bot.app_id;

  const save = async () => {
    setError(null);
    if (appIdChanged && !secret.trim()) {
      setError("更换 App ID 需要同时填写新的 App Secret");
      return;
    }
    setSaving(true);
    try {
      const extra_deny = deny
        .split("\n")
        .map((s) => s.trim())
        .filter(Boolean);
      // 只覆盖本表单负责的字段，其余（随客户端启动、技能、模板、自动接入、群）以最新的机器人配置为准，
      // 避免设置页打开期间在别处做的修改被旧快照冲掉
      const latest = view.bot;
      const saved = await saveBot(
        {
          ...latest,
          name: form.name,
          engine: form.engine,
          model: form.model?.trim() || null,
          timeout_minutes: form.timeout_minutes,
          concurrency: form.concurrency,
          app_id: form.app_id,
          trigger_mode: form.trigger_mode ?? "mention",
          reply_card: !!form.reply_card,
          accept_bot_messages: !!form.accept_bot_messages,
          queue_notice: !!form.queue_notice,
          accept_media: !!form.accept_media,
          extra_deny,
        },
        secret.trim() || null,
      );
      setForm(saved);
      setSecret("");
      await onChanged();
      if (view.state.kind === "running") {
        toast("已保存，重启机器人后生效", "ok", {
          label: "立即重启",
          onClick: async () => {
            try {
              await stopBot(saved.id);
              await startBot(saved.id);
              await onChanged();
              toast("机器人已重启，新配置已生效");
            } catch (e) {
              toast(`重启失败：${errText(e)}`, "err");
            }
          },
        });
      } else {
        toast("已保存");
      }
    } catch (e) {
      setError(errText(e));
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    const ok = await confirm({
      title: "删除机器人",
      message: `确定删除机器人「${view.bot.name}」吗？只删除本机配置，不会删除飞书应用和记录文档。`,
      confirmText: "删除",
      danger: true,
    });
    if (!ok) return;
    try {
      await deleteBot(view.bot.id);
      toast(`已删除「${view.bot.name}」`, "warn");
      onDeleted();
    } catch (e) {
      setError(errText(e));
    }
  };

  return (
    <div className="scroll flex-1" style={{ padding: "18px 24px" }}>
      {error && (
        <div className="alert-err" role="alert" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}
      <div className="grid grid-cols-2" style={{ gap: 12 }}>
        <div className="card grid" style={{ padding: 16, gap: 14, alignContent: "start" }}>
          <div style={{ fontWeight: 600 }}>基本信息</div>
          <div>
            <label className="lbl" htmlFor="cfg-name">
              名称
            </label>
            <input id="cfg-name" className="inp" value={form.name} onChange={(e) => set("name", e.target.value)} />
          </div>
          <div>
            <span className="lbl">引擎</span>
            <Segmented
              ariaLabel="引擎"
              size="md"
              value={form.engine}
              onChange={(v) => setForm((f) => ({ ...f, engine: v, model: v === f.engine ? f.model : null }))}
              options={[
                { value: "claude", label: "Claude Code" },
                { value: "codex", label: "Codex" },
                { value: "agy", label: "Antigravity" },
                { value: "dsh", label: "DeepSeek" },
              ]}
            />
          </div>
          <div>
            <label className="lbl" htmlFor="cfg-model">
              模型
            </label>
            <Select
              id="cfg-model"
              ariaLabel="模型"
              testId="cfg-model"
              value={form.model ?? ""}
              disabled={models === null}
              placeholder="正在获取可用模型…"
              options={modelOptions(models, form.model)}
              onChange={(v) => set("model", v || null)}
            />
            <div className="flex items-center" style={{ gap: 6, marginTop: 4 }}>
              <span data-testid="cfg-model-hint" style={{ color: "var(--dim)", fontSize: 12 }}>
                {models === null
                  ? "正在从本机引擎获取当前账号可用的模型…"
                  : models.length
                    ? `当前账号 ${models.length} 个模型可选`
                    : "没取到模型列表（引擎没装或没登录），先用默认模型"}
              </span>
              <button
                type="button"
                className="btn btn-ghost btn-sm tr"
                aria-label="刷新模型列表"
                title="重新从本机引擎获取（列表会缓存 30 分钟）"
                disabled={models === null || refreshing}
                onClick={() => void refreshModels()}
              >
                <RefreshCw className={refreshing ? "spin" : ""} />
                刷新
              </button>
            </div>
          </div>
          <div>
            <span className="lbl">触发方式</span>
            <div className="seg" role="radiogroup" aria-label="触发方式">
              {TRIGGER_MODES.map(([k, t]) => {
                const on = (form.trigger_mode ?? "mention") === k;
                return (
                  <button key={k} type="button" role="radio" aria-checked={on} className={on ? "on" : ""} onClick={() => set("trigger_mode", k)}>
                    {t}
                  </button>
                );
              })}
            </div>
            {(form.trigger_mode ?? "mention") !== "mention" && (
              <div style={{ fontSize: 11, color: "var(--dim)", marginTop: 5 }}>
                群里任何消息带 Gitee / GitHub 的 PR 链接就会审查，同一 PR 正在审时不重复开审，审完再发链接即可复审；需要飞书应用开通「获取群组中所有消息」权限并发布版本，否则不 @ 的消息收不到
                {form.app_id && (
                  <>
                    {" · "}
                    <button
                      type="button"
                      className="lnk"
                      onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}/auth?q=im:message.group_msg&op_from=openapi&token_type=tenant`)}
                    >
                      去开通
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
          <div>
            <span className="lbl">回复格式</span>
            <div className="seg" role="radiogroup" aria-label="回复格式">
              {REPLY_FORMATS.map(([card, t]) => {
                const on = !!form.reply_card === card;
                return (
                  <button key={t} type="button" role="radio" aria-checked={on} className={on ? "on" : ""} onClick={() => set("reply_card", card)}>
                    {t}
                  </button>
                );
              })}
            </div>
            <div style={{ fontSize: 11, color: "var(--dim)", marginTop: 5 }}>
              {form.reply_card
                ? "用飞书卡片回复，标题、表格、代码块排版更好；卡片发送失败会自动改发普通消息"
                : "用普通消息回复（和以前一样）"}
              {form.template === "code-review" && "；代码审查机器人始终用审查卡片，不受这里影响"}
            </div>
          </div>
          <div>
            <Checkbox
              checked={!!form.accept_bot_messages}
              onChange={(v) => set("accept_bot_messages", v)}
              label="接收其他机器人的消息"
              description="打开后，群里其他机器人发的消息（如告警卡片）命中该群的「触发关键词」就自动处理，不用 @；关键词在「群」里按群设置"
            />
            {form.accept_bot_messages && (
              <div style={{ fontSize: 11, color: "var(--dim)", marginTop: 5 }}>
                需要飞书应用开通接收群里其他机器人消息的权限（权限管理里搜「机器人发送的消息」或「group_bot_msg」）；往「只用来发消息」的群发通知并 @ 人，还要开通「获取群成员」（im:chat.members:read）。开通后都要发布版本
                {form.app_id && (
                  <>
                    {" · "}
                    <button
                      type="button"
                      className="lnk"
                      onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}/auth?q=group_bot_msg&op_from=openapi&token_type=tenant`)}
                    >
                      开通收机器人消息
                    </button>
                    {" · "}
                    <button
                      type="button"
                      className="lnk"
                      onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}/auth?q=im:chat.members:read&op_from=openapi&token_type=tenant`)}
                    >
                      开通读群成员
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
          <div>
            <Checkbox
              checked={!!form.queue_notice}
              onChange={(v) => set("queue_notice", v)}
              label="排队 / 开始制作时在群里提示"
              description="同一时间只能做几条的机器人（如出视频）打开：排队时告诉对方前面还有几个，轮到时说一声「开始制作」"
            />
          </div>
          <div>
            <Checkbox
              checked={!!form.accept_media}
              onChange={(v) => set("accept_media", v)}
              label="接收图片和视频"
              description="打开后，@ 机器人时附带的图片、视频会下载到本机给它当素材：插在同一条消息里、回复那条图片再 @，或 10 分钟内先发图再 @ 都行；单个不超过 100 MB，一次最多 20 个"
            />
            {form.accept_media && (
              <div style={{ fontSize: 11, color: "var(--dim)", marginTop: 5 }}>
                需要飞书应用开通「获取与发送单聊、群组消息」或「读取消息」（im:message:readonly）；「先发图、再 @」这种还要开通「获取群组中所有消息」（im:message.group_msg）。开通后都要发布版本
                {form.app_id && (
                  <>
                    {" · "}
                    <button
                      type="button"
                      className="lnk"
                      onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}/auth?q=im:message:readonly&op_from=openapi&token_type=tenant`)}
                    >
                      开通读消息
                    </button>
                    {" · "}
                    <button
                      type="button"
                      className="lnk"
                      onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}/auth?q=im:message.group_msg&op_from=openapi&token_type=tenant`)}
                    >
                      开通读群里所有消息
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
          <div className="grid grid-cols-2" style={{ gap: 10 }}>
            <div>
              <label className="lbl" htmlFor="cfg-timeout">
                运行超时（分钟）
              </label>
              <NumberInput id="cfg-timeout" min={1} value={form.timeout_minutes} onChange={(v) => set("timeout_minutes", Number(v))} />
            </div>
            <div>
              <label className="lbl" htmlFor="cfg-conc">
                同时运行数
              </label>
              <NumberInput id="cfg-conc" min={1} value={form.concurrency} onChange={(v) => set("concurrency", Number(v))} />
              <div style={{ fontSize: 12, color: "var(--dim)", marginTop: 4 }}>同一个群的消息也一起跑；只有回复同一段对话的消息排队</div>
            </div>
          </div>
        </div>

        <div className="card grid" style={{ padding: 16, gap: 14, alignContent: "start" }}>
          <div style={{ fontWeight: 600 }}>飞书应用</div>
          <div>
            <label className="lbl" htmlFor="cfg-appid">
              App ID
            </label>
            <input id="cfg-appid" className="inp mono" value={form.app_id} onChange={(e) => set("app_id", e.target.value)} />
          </div>
          <div>
            <label className="lbl" htmlFor="cfg-secret">
              App Secret
            </label>
            <div className="flex gap-2">
              <input
                id="cfg-secret"
                className="inp mono"
                type={showSecret ? "text" : "password"}
                autoComplete="off"
                placeholder={appIdChanged ? "更换了 App ID，必须填写新的 App Secret" : "已保存；留空表示不修改"}
                aria-required={appIdChanged}
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
              />
              <button type="button" className="btn tr" aria-label={showSecret ? "隐藏" : "显示"} onClick={() => setShowSecret((v) => !v)}>
                {showSecret ? <EyeOff /> : <Eye />}
              </button>
            </div>
            <div className="flex items-center gap-1" style={{ fontSize: 11, color: "var(--dim)", marginTop: 5 }}>
              <Lock style={{ width: 11, height: 11 }} /> 保存在 Windows 凭据管理器，导出配置时不包含
            </div>
          </div>
          <div className="flex gap-2">
            <button
              type="button"
              className="btn btn-sm tr"
              disabled={!form.app_id}
              onClick={() => void openUrl(`https://open.feishu.cn/app/${form.app_id}`)}
            >
              <ExternalLink />
              飞书开发者后台
            </button>
          </div>
        </div>

        <P2pAccessCard botId={view.bot.id} appId={view.bot.app_id} />

        <div className="card" style={{ padding: 16, gridColumn: "1 / -1" }}>
          <div style={{ fontWeight: 600 }}>禁止清单（追加）</div>
          <div style={{ color: "var(--muted)", fontSize: 12, margin: "2px 0 10px" }}>
            在内置禁止规则之外，再禁止引擎执行的命令或工具，一行一条（例如 <span className="mono">Bash(git push:*)</span>）
          </div>
          <textarea
            className="inp mono"
            rows={4}
            aria-label="禁止清单"
            spellCheck={false}
            value={deny}
            onChange={(e) => setDeny(e.target.value)}
          />
        </div>

        <div
          className="card flex items-center"
          style={{ padding: 16, gridColumn: "1 / -1", gap: 12, borderColor: "color-mix(in srgb, var(--danger) 30%, transparent)" }}
        >
          <div className="flex-1">
            <div style={{ fontWeight: 600 }}>删除机器人</div>
            <div style={{ color: "var(--muted)", fontSize: 12, marginTop: 2 }}>只删除本机配置，不会删除飞书应用和记录文档</div>
          </div>
          <button type="button" className="btn btn-danger tr" onClick={() => void remove()}>
            <Trash2 />
            删除
          </button>
        </div>
      </div>
      <div className="flex justify-end" style={{ marginTop: 14 }}>
        <button type="button" className="btn btn-pri tr" disabled={saving} onClick={() => void save()}>
          <Save />
          保存
        </button>
      </div>
    </div>
  );
}
