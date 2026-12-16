// 分身设置 ›「自动忽略」：整条就是这些短语的消息直接忽略；另配几条让 AI 判断的「不用回复」规则。
import { Plus, Trash2, X } from "lucide-react";
import { useState } from "react";
import type { AvatarIgnore } from "../../api";
import { Checkbox } from "../ui";

/** 和后端 AvatarIgnore::default 保持一致（老配置没有这一项时显示用）。 */
export const DEFAULT_IGNORE: AvatarIgnore = {
  phrases: ["好的", "好", "收到", "谢谢", "感谢", "ok", "嗯", "嗯嗯", "了解", "👍", "[赞]", "[OK]"],
  rules: [
    { text: "对方只是回「收到 / 好的 / 谢谢」或发了个表情，不需要我再说什么", enabled: true },
    { text: "对方只是告诉我一个结果或进展，没在问我、也不需要我做什么或表态", enabled: true },
    { text: "群里的通知、播报、转发类消息，不是在跟我说话", enabled: false },
  ],
};

export default function IgnoreFields({ value, onChange }: { value: AvatarIgnore; onChange: (v: AvatarIgnore) => void }) {
  const [phrase, setPhrase] = useState("");

  const addPhrase = () => {
    const w = phrase.trim();
    if (w && !value.phrases.includes(w)) onChange({ ...value, phrases: [...value.phrases, w] });
    setPhrase("");
  };
  const setRule = (i: number, patch: Partial<AvatarIgnore["rules"][number]>) =>
    onChange({ ...value, rules: value.rules.map((r, j) => (j === i ? { ...r, ...patch } : r)) });

  return (
    <div className="flex flex-col" style={{ gap: 14 }}>
      <div>
        <div className="av-muted" style={{ fontSize: 12, marginBottom: 6 }}>
          整条消息就是这些（不管结尾的标点、「哈」「呢」，群里开头的 @ 也不算）就直接忽略，不跑 AI
        </div>
        <div className="flex flex-wrap items-center gap-2" data-testid="avatar-ignore-phrases">
          {value.phrases.map((w) => (
            <span key={w} className="chip">
              {w}
              <button
                type="button"
                className="lnk av-x"
                aria-label={`删除短语 ${w}`}
                onClick={() => onChange({ ...value, phrases: value.phrases.filter((x) => x !== w) })}
              >
                <X />
              </button>
            </span>
          ))}
          <input
            className="inp ui-sm"
            style={{ width: 160 }}
            aria-label="添加忽略短语"
            placeholder="输入后回车添加"
            value={phrase}
            onChange={(e) => setPhrase(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                addPhrase();
              }
            }}
          />
        </div>
      </div>

      <div>
        <div className="av-muted" style={{ fontSize: 12, marginBottom: 6 }}>
          让 AI 判断，符合勾选的任一条就忽略（对方在问你、请你做事的不算；提到兜底关键词的、请你合并 PR 的不忽略）
        </div>
        <div className="flex flex-col gap-2" data-testid="avatar-ignore-rules">
          {value.rules.map((r, i) => (
            <div key={i} className="flex items-center gap-2" data-testid="avatar-ignore-rule">
              <Checkbox checked={r.enabled} onChange={(v) => setRule(i, { enabled: v })} ariaLabel={`启用规则 ${i + 1}`} />
              <input
                className="inp ui-sm"
                style={{ flex: 1 }}
                aria-label={`规则 ${i + 1}`}
                placeholder="一句话说明什么样的消息不用回"
                value={r.text}
                onChange={(e) => setRule(i, { text: e.target.value })}
              />
              <button
                type="button"
                className="btn btn-ghost btn-sm tr"
                aria-label={`删除规则 ${i + 1}`}
                onClick={() => onChange({ ...value, rules: value.rules.filter((_, j) => j !== i) })}
              >
                <Trash2 />
              </button>
            </div>
          ))}
        </div>
        <div style={{ marginTop: 10 }}>
          <button type="button" className="btn btn-sm tr" onClick={() => onChange({ ...value, rules: [...value.rules, { text: "", enabled: true }] })}>
            <Plus />
            加一条规则
          </button>
        </div>
      </div>
    </div>
  );
}
