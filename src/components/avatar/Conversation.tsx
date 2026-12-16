// 分身页中栏：原消息气泡 → AI 处理过程 → 草稿气泡（待确认）或已发出的气泡。
import { useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { CircleAlert, Clock, ExternalLink, GitMerge, PenLine, Send, Zap } from "lucide-react";
import type { AvatarCategory, AvatarItem, StepRecord } from "../../api";
import { hm } from "../../format";
import { Checkbox } from "../ui";
import ProcessTimeline from "./ProcessTimeline";
import { CatChip, catName, isLockedCat, processSpan, SenderAvatar, SenderName, sourceOf, StatusChip } from "./shared";

const PR_KIND: Record<string, string> = {
  merge: "审查已准入，等你合并",
  merged: "已合并",
  ask_review: "要先审查",
  blocked: "审查没过",
  note: "PR 情况",
};

export default function Conversation({
  item,
  steps,
  stepsLoading,
  cats,
  skill,
  busy,
  onSend,
  onMerge,
  onIgnore,
  onSelfReply,
  onToggleAuto,
}: {
  item: AvatarItem;
  steps: StepRecord[];
  stepsLoading: boolean;
  cats: AvatarCategory[];
  skill: string;
  busy: boolean;
  onSend: (text: string) => void;
  /** 合并审查准入的 PR 并发出回复 */
  onMerge: (text: string) => void;
  onIgnore: () => void;
  onSelfReply: () => void;
  onToggleAuto: (key: string, auto: boolean) => void;
}) {
  // 发送失败的条目优先带上次要发的正文
  const initial = item.final_text || item.draft;
  const [text, setText] = useState(initial);
  // 草稿在后台更新了（比如处理完才拟好）就跟着换
  useEffect(() => setText(initial), [initial]);

  const cat = item.category ? cats.find((c) => c.key === item.category) : undefined;
  const showAuto = !!cat && !isLockedCat(cat.key, cats);
  // 发出去了但回读不一致：不许再发，只提示到飞书核对
  const readbackMismatch = item.status === "send_error" && !!item.sent_msg_id;
  // 没发出去的发送失败
  const unsent = item.status === "send_error" && !item.sent_msg_id;
  // 待确认、处理失败、没发出去的发送失败：都可以改了再以我的名义发
  const editable = item.status === "pending" || item.status === "failed" || unsent;
  const sent = item.status === "auto_sent" || item.status === "sent" || readbackMismatch;
  const auto = item.status === "auto_sent";
  const prs = item.pr_actions ?? [];
  // 审查准入、等你点合并的 PR 个数
  const toMerge = prs.filter((p) => p.kind === "merge").length;
  const canMerge = editable && item.status === "pending" && toMerge > 0;

  return (
    <div className="av-chat">
      <div className="av-chat-h">
        <SenderAvatar item={item} small />
        <div style={{ minWidth: 0 }}>
          <div style={{ fontWeight: 600 }}>
            <SenderName item={item} />
          </div>
          <div className="av-dim" style={{ fontSize: 11.5 }}>
            {sourceOf(item)}
          </div>
        </div>
        <CatChip cat={item.category} cats={cats} />
        <StatusChip item={item} />
        <span style={{ flex: 1 }} />
        <button
          type="button"
          className="btn btn-sm tr"
          onClick={() => void openUrl(`https://applink.feishu.cn/client/chat/open?openChatId=${encodeURIComponent(item.chat_id)}`).catch(() => {})}
        >
          <ExternalLink />
          在飞书打开
        </button>
      </div>
      <div className="av-msgs scroll">
        <div className="av-m">
          <SenderAvatar item={item} small />
          <div style={{ minWidth: 0 }}>
            <div className="av-meta">
              <SenderName item={item} /> · {hm(item.received_at)}
            </div>
            <div className="av-bub" data-testid="avatar-incoming">
              {item.msg_text}
            </div>
          </div>
        </div>

        <ProcessTimeline steps={steps} writes={item.writes} span={processSpan(item, steps)} skill={skill} loading={stepsLoading} />

        {(item.status === "ignored" || item.status === "self_replied" || item.status === "failed" || unsent) && (
          <div className={`av-sys ${item.status === "failed" || unsent ? "bad" : ""}`}>
            {item.status === "failed" || unsent ? <CircleAlert /> : <Clock />}
            {item.reason ||
              (item.status === "ignored" ? "已忽略，没有回复" : item.status === "self_replied" ? "你自己回了" : unsent ? "发送失败，没有发出去" : "处理失败")}
          </div>
        )}

        {prs.map((pr) => (
          <div key={pr.url} className={`av-sys ${pr.kind === "blocked" ? "bad" : ""}`} data-testid="avatar-pr">
            <GitMerge />
            <span>
              <button type="button" className="av-link tr" onClick={() => void openUrl(pr.url).catch(() => {})}>
                {pr.label}
              </button>
              {" · "}
              {PR_KIND[pr.kind]}
              {pr.note ? `：${pr.note}` : ""}
            </span>
          </div>
        ))}

        {editable && (
          <div className="av-draft">
            <div className="hd">
              <PenLine />
              {item.status === "pending" ? "拟好的回复 · 待你确认" : item.status === "failed" ? "处理失败 · 可以自己写一条发出" : "没发出去 · 可以改一下再发"}
              <CatChip cat={item.category} cats={cats} />
            </div>
            <textarea aria-label="拟好的回复" value={text} placeholder="分身没有拟好回复，可以自己写一条" onChange={(e) => setText(e.target.value)} />
            <div className="act">
              {showAuto && cat && (
                <Checkbox checked={cat.auto} onChange={(v) => onToggleAuto(cat.key, v)} label={`以后「${catName(cat.key, cats)}」自动发`} />
              )}
              <span style={{ flex: 1 }} />
              {item.writes.length > 0 && <span className="av-undo-note">已做的 {item.writes.length} 个写操作不会撤回</span>}
              <button type="button" className="btn btn-sm btn-ghost tr" disabled={busy} onClick={onIgnore}>
                忽略
              </button>
              <button type="button" className="btn btn-sm tr" disabled={busy} onClick={onSelfReply}>
                我自己回
              </button>
              <button
                type="button"
                className={`btn btn-sm tr ${canMerge ? "" : "btn-pri"}`}
                disabled={busy || !text.trim()}
                onClick={() => onSend(text)}
              >
                <Send />
                {canMerge ? "只发回复" : "以我的名义发送"}
              </button>
              {canMerge && (
                <button type="button" className="btn btn-sm btn-pri tr" disabled={busy} onClick={() => onMerge(text)}>
                  <GitMerge />
                  {toMerge > 1 ? `合并 ${toMerge} 个并回复` : "合并并回复"}
                </button>
              )}
            </div>
          </div>
        )}

        {item.status === "processing" && (
          <div className="av-sys">
            <Clock />
            分身还在处理，拟好回复后按设置的规则发出或等你确认
          </div>
        )}

        {sent && (
          <div className={`av-m me ${auto ? "auto" : item.status === "send_error" ? "err" : "cf"}`}>
            <span className="av-ini av-t-me sm" aria-hidden>
              我
            </span>
            <div style={{ minWidth: 0 }}>
              <div className="av-meta">
                {auto ? (
                  <span className="av-tag ok">
                    <Zap />
                    分身自动发出
                  </span>
                ) : item.status === "send_error" ? (
                  <span className="av-tag bad">
                    <CircleAlert />
                    发送出错
                  </span>
                ) : (
                  <span className="av-tag info">你确认后发出{item.edited ? " · 改过" : ""}</span>
                )}{" "}
                · 以你的名义{item.decided_at ? ` · ${hm(item.decided_at)}` : ""}
              </div>
              <div className="av-bub" data-testid="avatar-outgoing">
                {item.final_text || item.draft}
              </div>
            </div>
          </div>
        )}

        {readbackMismatch && (
          <div className="av-sys bad">
            <CircleAlert />
            这条已经发出过，回读内容不一致，请到飞书核对
          </div>
        )}
      </div>
    </div>
  );
}
