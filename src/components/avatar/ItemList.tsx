// 分身页左栏：待确认 / 处理中 / 已处理 / 已忽略 四个标签页 + 事项列表。
import { Clock, PenLine, ShieldAlert } from "lucide-react";
import type { AvatarCategory, AvatarItem } from "../../api";
import { relTime } from "../../format";
import { CatChip, isLockedCat, SenderAvatar, SenderName, sourceOf, StatusChip, TABS, fmtWait, type AvatarTab } from "./shared";

const EMPTY_TEXT: Record<AvatarTab, string> = {
  pending: "没有要你确认的消息",
  running: "没有正在处理的消息",
  done: "今天还没有处理完的消息",
  ignored: "没有已忽略的消息",
};

export default function ItemList({
  tab,
  counts,
  items,
  selected,
  cats,
  now,
  onTab,
  onSelect,
}: {
  tab: AvatarTab;
  counts: Record<AvatarTab, number>;
  items: AvatarItem[];
  selected: string | null;
  cats: AvatarCategory[];
  now: number;
  onTab: (t: AvatarTab) => void;
  onSelect: (id: string) => void;
}) {
  return (
    <div className="card av-list">
      <div className="av-tabs" role="tablist" aria-label="分身事项">
        {TABS.map(({ key, label }) => (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={tab === key}
            className={`tr ${tab === key ? "on" : ""}`}
            onClick={() => onTab(key)}
          >
            {label}
            {counts[key] > 0 && <span className={`av-n ${key === "pending" ? "hot" : ""}`}>{counts[key]}</span>}
          </button>
        ))}
      </div>
      <div className="av-items scroll" role="tabpanel">
        {items.length === 0 ? (
          <div className="av-none">{EMPTY_TEXT[tab]}</div>
        ) : (
          items.map((it) => (
            <button
              key={it.id}
              type="button"
              className={`av-it tr ${it.id === selected ? "on" : ""}`}
              data-testid={`avatar-item-${it.id}`}
              aria-current={it.id === selected ? "true" : undefined}
              onClick={() => onSelect(it.id)}
            >
              <SenderAvatar item={it} />
              <span className="av-it-b">
                <span className="av-l1">
                  <span className="nm">
                    <SenderName item={it} />
                  </span>
                  {it.status === "pending" && isLockedCat(it.category, cats) && (
                    <span className="chip c-err av-chip-xs">
                      <ShieldAlert />
                      要你拍板
                    </span>
                  )}
                  <span className="tm">{relTime(it.received_at, now)}</span>
                </span>
                <span className="av-src">{sourceOf(it)}</span>
                <span className="av-msg">{it.msg_text}</span>
                <span className="av-l3">
                  <CatChip cat={it.category} cats={cats} />
                  {it.status === "pending" && (
                    <span className="chip c-mut">
                      <Clock />
                      等了 {fmtWait(now - it.received_at)}
                    </span>
                  )}
                  <StatusChip item={it} />
                  {it.writes.length > 0 && (
                    <span className="chip c-err">
                      <PenLine />
                      做了 {it.writes.length} 个写操作
                    </span>
                  )}
                </span>
              </span>
            </button>
          ))
        )}
      </div>
    </div>
  );
}
