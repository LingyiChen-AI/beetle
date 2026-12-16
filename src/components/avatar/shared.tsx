// 分身页面几个组件共用的小工具：分类标签、状态标签、头像首字、标签页归属、时长格式化。
import { useEffect, useState } from "react";
import { avatarUserProfile, type AvatarCategory, type AvatarItem, type ItemStatus, type StepRecord, type UserProfile } from "../../api";

export type AvatarTab = "pending" | "running" | "done" | "ignored";

export const TABS: { key: AvatarTab; label: string }[] = [
  { key: "pending", label: "待确认" },
  { key: "running", label: "处理中" },
  { key: "done", label: "已处理" },
  { key: "ignored", label: "已忽略" },
];

/** 事项状态落在哪个标签页（和后端 avatar_list 的分法一致）。 */
export function tabOf(status: ItemStatus): AvatarTab {
  switch (status) {
    case "pending":
      return "pending";
    case "processing":
      return "running";
    case "ignored":
    case "self_replied":
      return "ignored";
    default:
      return "done";
  }
}

/** 分类标签配色：只用 components.css 里的语义 chip 类。 */
const CAT_CHIP: Record<string, string> = {
  bug: "c-warn",
  link: "c-blue",
  prog: "c-ok",
  ok: "c-mut",
  req: "av-c-acc",
  release: "c-err",
};

export function catName(key: string | null, cats: AvatarCategory[]): string {
  if (!key) return "未归类";
  return cats.find((c) => c.key === key)?.name ?? key;
}

/** 这类事是不是「一律等你确认」（发版 / 上线等锁定的类型）。 */
export function isLockedCat(key: string | null, cats: AvatarCategory[]): boolean {
  if (!key) return false;
  return key === "release" || !!cats.find((c) => c.key === key)?.locked;
}

export function CatChip({ cat, cats }: { cat: string | null; cats: AvatarCategory[] }) {
  if (!cat) return null;
  return <span className={`chip ${CAT_CHIP[cat] ?? "c-mut"}`}>{catName(cat, cats)}</span>;
}

/** 状态标签：自动发出（绿）/ 你确认后发出（蓝）/ 处理中 / 失败等。待确认不显示。 */
export function StatusChip({ item }: { item: AvatarItem }) {
  switch (item.status) {
    case "auto_sent":
      return <span className="chip c-ok">自动发出</span>;
    case "sent":
      return <span className="chip c-blue">你确认后发出{item.edited ? " · 改过" : ""}</span>;
    case "processing":
      return <span className="chip c-mut">处理中…</span>;
    case "failed":
      return <span className="chip c-err">处理失败</span>;
    case "send_error":
      return <span className="chip c-err">发送出错</span>;
    case "ignored":
      return <span className="chip c-mut">已忽略</span>;
    case "self_replied":
      return <span className="chip c-mut">你自己回了</span>;
    default:
      return null;
  }
}

/** 发送人资料查询结果，按 id 缓存整个会话（失败记 null，不反复查）。 */
const profiles = new Map<string, Promise<UserProfile | null>>();
function loadProfile(id: string): Promise<UserProfile | null> {
  let p = profiles.get(id);
  if (!p) {
    p = avatarUserProfile(id).catch(() => null);
    profiles.set(id, p);
  }
  return p;
}

/** 发送人的显示名和头像：记录里的名字 → 飞书查到的名字 → 私聊会话名；头像取飞书头像。 */
export function useSender(it: Pick<AvatarItem, "sender_union_id" | "sender_name" | "chat_type" | "chat_name">) {
  const [p, setP] = useState<UserProfile | null>(null);
  const id = it.sender_union_id;
  useEffect(() => {
    setP(null);
    if (!id) return;
    let alive = true;
    void loadProfile(id).then((x) => {
      if (alive) setP(x);
    });
    return () => {
      alive = false;
    };
  }, [id]);
  const name = it.sender_name || p?.name || (it.chat_type === "p2p" ? it.chat_name : "") || "";
  return { name, avatar: p?.avatar ?? "" };
}

type SenderFields = Pick<AvatarItem, "sender_union_id" | "sender_name" | "chat_type" | "chat_name">;

/** 发送人头像（飞书头像，没有就显示名字首字）。 */
export function SenderAvatar({ item, small }: { item: SenderFields; small?: boolean }) {
  const s = useSender(item);
  return <Initial name={s.name} src={s.avatar} small={small} />;
}

/** 发送人名字。 */
export function SenderName({ item }: { item: SenderFields }) {
  return <>{useSender(item).name}</>;
}

/** 头像底色：按名字固定取一种语义色，同一个人每次颜色一样。有飞书头像时显示头像，加载失败退回首字。 */
const AV_TONES = ["info", "warning", "success", "accent", "danger"] as const;
export function Initial({ name, small, src }: { name: string; small?: boolean; src?: string }) {
  const [broken, setBroken] = useState(false);
  useEffect(() => setBroken(false), [src]);
  if (src && !broken) {
    return <img className={`av-ini av-img ${small ? "sm" : ""}`} src={src} alt="" aria-hidden onError={() => setBroken(true)} />;
  }
  let h = 0;
  for (const ch of name) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
  const tone = AV_TONES[h % AV_TONES.length];
  return (
    <span className={`av-ini av-t-${tone} ${small ? "sm" : ""}`} aria-hidden>
      {Array.from(name.trim())[0] ?? "?"}
    </span>
  );
}

/** 消息来源：私聊 / 群名 · @你 */
export const sourceOf = (it: AvatarItem) => (it.chat_type === "group" ? `${it.chat_name || "群聊"} · @你` : "私聊");

/** 41 秒 / 1 分 40 秒 / 2 小时 5 分 */
export function fmtSpan(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m} 分 ${String(s % 60).padStart(2, "0")} 秒` : `${m} 分钟`;
  const h = Math.floor(m / 60);
  return m % 60 ? `${h} 小时 ${m % 60} 分` : `${h} 小时`;
}

/** 等了多久（分钟粒度）：12 分钟 / 1 小时 5 分 */
export function fmtWait(ms: number): string {
  const m = Math.max(1, Math.round(ms / 60_000));
  if (m < 60) return `${m} 分钟`;
  const h = Math.floor(m / 60);
  return m % 60 ? `${h} 小时 ${m % 60} 分` : `${h} 小时`;
}

/** 处理耗时：从收到消息到最后一步；还在处理的显示「进行中」。 */
export function processSpan(it: AvatarItem, steps: StepRecord[]): string {
  if (it.status === "processing") return "进行中";
  const last = steps.length ? Math.max(...steps.map((s) => s.at)) : null;
  const end = last ?? it.decided_at;
  return end != null ? fmtSpan(end - it.received_at) : "—";
}

/** 每 30 秒刷新一次的「现在」，用来算等待时长。 */
export function useNow(intervalMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(t);
  }, [intervalMs]);
  return now;
}
