// 机器人设置里的「私聊白名单」：默认只有主人能私聊机器人。在这里搜人直接加进白名单（立即生效，不用重启机器人），
// 也可以随时移出；别人私聊被拒时会收到提示并出现在「最近被拒的私聊」里，也能一键加入。
import { openUrl } from "@tauri-apps/plugin-opener";
import { UserMinus, UserPlus } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { addP2pUser, allowP2p, errText, getP2pAccess, larkUsers, revokeP2p, type P2pAccessView, type P2pRequest, type P2pUser } from "../../api";
import { useToast } from "../common";
import { PersonPicker, type PersonHit } from "../pages/PersonPicker";

const shortId = (id: string) => (id.length > 16 ? `${id.slice(0, 16)}…` : id);
const who = (u: { name: string; union_id: string; open_id: string }) => u.name || shortId(u.union_id || u.open_id);
const keyOf = (u: { union_id: string; open_id: string }) => u.union_id || u.open_id;
const fmt = (ms: number) => new Date(ms).toLocaleString();

function RequestRow({ req, busy, onAllow }: { req: P2pRequest; busy: boolean; onAllow: (name: string | null) => void }) {
  const [name, setName] = useState("");
  return (
    <div className="flex items-center" style={{ gap: 10, padding: "8px 0", borderTop: "1px solid var(--line)" }}>
      <div className="flex-1" style={{ minWidth: 0 }}>
        <div style={{ fontWeight: 500 }}>
          {req.name ? req.name : <span className="mono">{shortId(keyOf(req))}</span>}
          <span style={{ color: "var(--dim)", fontSize: 12, marginLeft: 8 }}>
            {fmt(req.at_ms)} · 私聊过 {req.count} 次
          </span>
        </div>
        {req.text && (
          <div style={{ color: "var(--muted)", fontSize: 12, marginTop: 2, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
            「{req.text}」
          </div>
        )}
      </div>
      {!req.name && (
        <input className="inp" style={{ width: 110 }} aria-label="备注名" placeholder="备注名（选填）" value={name} onChange={(e) => setName(e.target.value)} />
      )}
      <button
        type="button"
        className="btn btn-sm tr"
        disabled={busy}
        aria-label={`把 ${who(req)} 加入白名单`}
        onClick={() => onAllow(name.trim() || null)}
      >
        <UserPlus />
        加入白名单
      </button>
    </div>
  );
}

function AllowRow({ user, busy, onRevoke }: { user: P2pUser; busy: boolean; onRevoke: () => void }) {
  return (
    <div className="flex items-center" style={{ gap: 10, padding: "8px 0", borderTop: "1px solid var(--line)" }}>
      <div className="flex-1">
        <span style={{ fontWeight: 500 }}>{who(user)}</span>
        {user.added_at > 0 && <span style={{ color: "var(--dim)", fontSize: 12, marginLeft: 8 }}>{fmt(user.added_at)} 加入</span>}
      </div>
      <button type="button" className="btn btn-sm tr" disabled={busy} aria-label={`把 ${who(user)} 移出白名单`} onClick={onRevoke}>
        <UserMinus />
        移出
      </button>
    </div>
  );
}

export default function P2pAccessCard({ botId, appId }: { botId: string; appId: string }) {
  const toast = useToast();
  const [data, setData] = useState<P2pAccessView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let alive = true;
    getP2pAccess(botId)
      .then((v) => alive && setData(v))
      .catch((e) => alive && setError(errText(e)));
    return () => {
      alive = false;
    };
  }, [botId]);

  // 候选只列有邮箱的人（按邮箱换机器人应用下的用户 ID）；id 用邮箱
  const searchUsers = useCallback(
    async (q: string): Promise<PersonHit[]> =>
      (await larkUsers(q)).filter((u) => !!u.email).map((u) => ({ id: u.email as string, name: u.name, sub: [u.department, u.email].filter(Boolean).join(" · ") })),
    [],
  );

  const run = async (f: () => Promise<P2pAccessView>, ok: string) => {
    setBusy(true);
    try {
      setData(await f());
      toast(ok);
    } catch (e) {
      toast(errText(e), "err");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card" style={{ padding: 16, gridColumn: "1 / -1" }} data-testid="p2p-access">
      <div style={{ fontWeight: 600 }}>私聊白名单</div>
      <div style={{ color: "var(--muted)", fontSize: 12, margin: "2px 0 10px" }}>
        默认只有你能私聊这个机器人。搜人加进白名单后对方就能私聊使用（和你私聊自测一样，能查所有项目），立即生效，不用重启机器人。
        加人要机器人应用开通「通过手机号或邮箱获取用户 ID」权限：
        <button
          type="button"
          className="lnk"
          onClick={() => void openUrl(`https://open.feishu.cn/app/${appId}/auth?q=contact:user.id:readonly&op_from=openapi&token_type=tenant`)}
        >
          去开通
        </button>
      </div>
      <div style={{ maxWidth: 360, marginBottom: 6 }}>
        <PersonPicker
          id={`p2p-add-${botId}`}
          placeholder="搜索姓名、拼音或邮箱，选中即加入白名单"
          value={null}
          search={searchUsers}
          onChange={(v) => v && void run(() => addP2pUser(botId, v.id, v.name), `已把 ${v.name} 加入白名单`)}
        />
      </div>
      {error && <div style={{ color: "var(--danger-fg)", fontSize: 12 }}>读取私聊白名单失败：{error}</div>}
      {data && (
        <>
          <div style={{ fontSize: 12, color: "var(--dim)", margin: "4px 0" }}>白名单（{data.allow.length}）</div>
          {data.allow.length === 0 ? (
            <div style={{ color: "var(--dim)", fontSize: 12, padding: "6px 0" }}>白名单里还没有人</div>
          ) : (
            data.allow.map((u) => (
              <AllowRow key={keyOf(u)} user={u} busy={busy} onRevoke={() => void run(() => revokeP2p(botId, keyOf(u)), `已把 ${who(u)} 移出白名单`)} />
            ))
          )}
          <div style={{ fontSize: 12, color: "var(--dim)", margin: "12px 0 4px" }}>最近被拒的私聊（{data.requests.length}）</div>
          {data.requests.length === 0 ? (
            <div style={{ color: "var(--dim)", fontSize: 12, padding: "6px 0" }}>还没有人私聊被拒</div>
          ) : (
            data.requests.map((r) => (
              <RequestRow
                key={keyOf(r)}
                req={r}
                busy={busy}
                onAllow={(name) => void run(() => allowP2p(botId, keyOf(r), name), `已把 ${name || who(r)} 加入白名单`)}
              />
            ))
          )}
        </>
      )}
    </div>
  );
}
