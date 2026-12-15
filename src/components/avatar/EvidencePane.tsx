// 分身页右栏：结论、处理依据、写操作列表；自动发出的可以把这类改成要确认。
import { PenLine, ShieldAlert } from "lucide-react";
import type { AvatarCategory, AvatarItem, StepRecord } from "../../api";
import { catName, isLockedCat, processSpan } from "./shared";

export default function EvidencePane({
  item,
  steps,
  cats,
  skill,
  onRequireConfirm,
}: {
  item: AvatarItem;
  steps: StepRecord[];
  cats: AvatarCategory[];
  skill: string;
  /** 把这类事改成要确认 */
  onRequireConfirm: (key: string) => void;
}) {
  const hard = item.status === "pending" && isLockedCat(item.category, cats);
  const cat = item.category ? cats.find((c) => c.key === item.category) : undefined;
  return (
    <aside className="av-side scroll" aria-label="处理依据">
      {hard && item.reason && (
        <div className="av-warnbar">
          <ShieldAlert />
          <div>{item.reason}</div>
        </div>
      )}

      <h5>结论</h5>
      <div className="av-result">{item.conclusion || (item.status === "processing" ? "正在查…" : "没有结论")}</div>

      <h5>处理依据</h5>
      <div className="av-kv">
        <span className="k">类型</span>
        <span>{catName(item.category, cats)}</span>
        {item.confidence != null && (
          <>
            <span className="k">把握</span>
            <span>{Math.round(item.confidence * 100)}%</span>
          </>
        )}
        <span className="k">用的 skill</span>
        <span>{skill || "—"}</span>
        <span className="k">耗时</span>
        <span>{processSpan(item, steps)}</span>
        {item.reason && item.status !== "ignored" && item.status !== "self_replied" && (
          <>
            <span className="k">{item.status === "pending" ? "为啥没自动发" : "为啥这么发"}</span>
            <span>{item.reason}</span>
          </>
        )}
      </div>

      {item.writes.length > 0 && (
        <>
          <h5 className="av-write">做了 {item.writes.length} 个写操作</h5>
          <ul className="av-writes">
            {item.writes.map((w, i) => (
              <li key={i}>
                <PenLine />
                <span>{w}</span>
              </li>
            ))}
          </ul>
        </>
      )}

      {item.status === "auto_sent" && cat && !cat.locked && (
        <>
          <h5>对这类事</h5>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginBottom: 16 }}>
            <button type="button" className="btn btn-sm tr" disabled={!cat.auto} onClick={() => onRequireConfirm(cat.key)}>
              {cat.auto ? "以后这类改成要确认" : "这类已改成要确认"}
            </button>
          </div>
        </>
      )}
    </aside>
  );
}
