// 「AI 处理过程」折叠条：默认收起，标题显示「N 步 · 耗时 · skill」；展开后是时间线，写操作步骤标红。
import { useState } from "react";
import { Bot, ChevronDown } from "lucide-react";
import type { StepRecord } from "../../api";
import { hms } from "../../format";

/** 是不是写操作步骤：后端的 writedoc 步骤，或标题出现在事项的 writes 里。 */
export const isWriteStep = (s: StepRecord, writes: string[]) => s.kind === "writedoc" || writes.includes(s.title);

/** 时间线圆点的颜色：思考蓝、拦下黄、出错 / 写操作红，其余绿。 */
function dotClass(s: StepRecord, writes: string[]): string {
  if (isWriteStep(s, writes) || s.kind === "error") return "bad";
  if (s.kind === "think" || s.kind === "thinking") return "think";
  if (s.kind === "stop") return "stop";
  return "";
}

export default function ProcessTimeline({
  steps,
  writes,
  span,
  skill,
  loading,
}: {
  steps: StepRecord[];
  writes: string[];
  /** 处理耗时（已格式化） */
  span: string;
  skill: string;
  loading?: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div className={`av-proc ${open ? "open" : ""}`}>
      <button type="button" className="av-proc-h tr" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        <Bot className="ic" />
        <b>AI 处理过程</b>
        <span className="av-dim">
          · {loading ? "读取中…" : `${steps.length} 步`} · {span}
          {skill ? ` · ${skill}` : ""}
        </span>
        <ChevronDown className="tg" />
      </button>
      {open && (
        <div className="av-proc-b">
          {steps.length === 0 ? (
            <div className="av-dim" style={{ padding: "2px 0 10px" }}>
              {loading ? "读取中…" : "还没有记录到处理步骤"}
            </div>
          ) : (
            <div className="av-tl">
              {steps.map((s) => {
                const w = isWriteStep(s, writes);
                return (
                  <div key={s.seq} className={`av-st ${dotClass(s, writes)}`} data-testid="avatar-step" data-write={w ? "1" : undefined}>
                    <b className={w ? "av-write" : undefined}>{s.title}</b>
                    {w && <span className="chip c-err av-chip-xs" style={{ marginLeft: 6 }}>写操作</span>}
                    <span className="tm mono">{hms(s.at)}</span>
                    {s.detail && <div className={w ? "av-write" : "av-muted"}>{s.detail}</div>}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
