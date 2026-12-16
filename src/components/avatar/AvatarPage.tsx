// 分身主页面（融合版，照原型 docs/mockups/avatar.html#v4）：
// 页头（分身名、skill 摘要、模式开关）→ 核心数字 5 张卡片 → 左 事项列表 / 中 会话流 / 右 处理依据。
import { useCallback, useEffect, useMemo, useState } from "react";
import { CheckCheck, Clock, Hand, KeyRound, MessagesSquare, PenLine, Settings, TriangleAlert, Zap } from "lucide-react";
import {
  avatarCheckIdentity,
  avatarGet,
  avatarGetConfig,
  avatarIgnore,
  avatarList,
  avatarSelfReply,
  avatarSend,
  avatarMerge,
  avatarSetCategoryAuto,
  avatarSetMode,
  avatarStats,
  avatarStatus,
  errText,
  onAvatarItem,
  onAvatarStatus,
  subscribe,
  type AvatarConfig,
  type AvatarItem,
  type AvatarMode,
  type AvatarStats,
  type AvatarStatus,
  type StepRecord,
} from "../../api";
import { fmtDur } from "../../format";
import { PageHead, useToast } from "../common";
import { EmptyState, LoadingState, Segmented, type SegOption } from "../ui";
import AvatarEmpty from "./AvatarEmpty";
import AvatarSettings from "./AvatarSettings";
import AvatarWizard from "./AvatarWizard";
import Conversation from "./Conversation";
import EvidencePane from "./EvidencePane";
import ItemList from "./ItemList";
import { catName, fmtWait, Initial, TABS, tabOf, useNow, type AvatarTab } from "./shared";

type Lists = Record<AvatarTab, AvatarItem[]>;
const emptyLists = (): Lists => ({ pending: [], running: [], done: [], ignored: [] });

const MODE_OPTIONS: SegOption<AvatarMode>[] = [
  { value: "off", label: <><span className="av-dot off" />关闭</>, title: "不看消息，也不回复" },
  { value: "assist", label: <><span className="av-dot assist" />辅助</>, title: "按类型：简单的直接发，其余等你确认" },
  { value: "auto", label: <><span className="av-dot auto" />托管</>, title: "除了一律确认的，处理完直接发" },
];

/** 把事项放进它现在该在的标签页（先从所有标签页里拿掉旧的），按收到时间倒序。 */
function upsertInto(prev: Lists, it: AvatarItem): Lists {
  const next = emptyLists();
  for (const t of TABS) next[t.key] = prev[t.key].filter((x) => x.id !== it.id);
  const t = tabOf(it.status);
  next[t] = [...next[t], it].sort((a, b) => b.received_at - a.received_at);
  return next;
}

function findItem(lists: Lists, id: string | null): AvatarItem | null {
  if (!id) return null;
  for (const t of TABS) {
    const hit = lists[t.key].find((x) => x.id === id);
    if (hit) return hit;
  }
  return null;
}

export default function AvatarPage({ onCreate }: { onCreate?: () => void } = {}) {
  const toast = useToast();
  const now = useNow();
  /** undefined = 读取中；null = 还没有分身 */
  const [config, setConfig] = useState<AvatarConfig | null | undefined>(undefined);
  const [status, setStatus] = useState<AvatarStatus | null>(null);
  const [stats, setStats] = useState<AvatarStats | null>(null);
  const [lists, setLists] = useState<Lists>(emptyLists);
  const [tab, setTab] = useState<AvatarTab>("pending");
  const [selected, setSelected] = useState<string | null>(null);
  const [steps, setSteps] = useState<{ id: string; list: StepRecord[] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  /** main = 主页面；settings = 设置页；wizard = 创建向导 */
  // 支持 #page=avatar&av=settings 直接打开设置页（便于截图核对）
  const [view, setView] = useState<"main" | "settings" | "wizard">(() =>
    new URLSearchParams(window.location.hash.replace(/^#/, "")).get("av") === "settings" ? "settings" : "main",
  );
  /** 建好分身后加一，重新读取 */
  const [reload, setReload] = useState(0);

  const upsert = useCallback((it: AvatarItem) => setLists((prev) => upsertInto(prev, it)), []);
  const refreshStats = useCallback(() => {
    avatarStats()
      .then(setStats)
      .catch(() => {});
  }, []);

  // 首次读取：配置 → 状态、数字、四个标签页
  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const cfg = await avatarGetConfig();
        if (!alive) return;
        setConfig(cfg);
        if (!cfg) return;
        const [st, sts] = await Promise.all([avatarStatus().catch(() => null), avatarStats().catch(() => null)]);
        const tabs = await Promise.all(TABS.map((t) => avatarList(t.key)));
        if (!alive) return;
        setStatus(st);
        setStats(sts);
        const next = emptyLists();
        TABS.forEach((t, i) => {
          next[t.key] = tabs[i];
        });
        setLists(next);
        setSelected((cur) => cur ?? next.pending[0]?.id ?? null);
      } catch (e) {
        if (alive) setLoadError(errText(e));
      }
    })();
    return () => {
      alive = false;
    };
  }, [reload]);

  // 后端推送：事项更新就地改列表和当前选中项，状态变化更新页头
  useEffect(
    () =>
      subscribe(
        onAvatarItem((it) => {
          upsert(it);
          refreshStats();
        }),
        onAvatarStatus(setStatus),
      ),
    [upsert, refreshStats],
  );

  const item = findItem(lists, selected);
  const itemStatus = item?.status;
  // 选中项变了（或它的状态变了）就重新取处理步骤
  useEffect(() => {
    if (!selected) return;
    let alive = true;
    avatarGet(selected)
      .then((r) => {
        if (!alive || !r) return;
        setSteps({ id: selected, list: r[1] });
      })
      .catch(() => {
        if (alive) setSteps({ id: selected, list: [] });
      });
    return () => {
      alive = false;
    };
  }, [selected, itemStatus]);

  const counts = useMemo(
    () => ({ pending: lists.pending.length, running: lists.running.length, done: lists.done.length, ignored: lists.ignored.length }),
    [lists],
  );
  const cats = config?.categories ?? [];
  const skill = config?.main_skill ?? "";
  const mode: AvatarMode = status?.mode ?? config?.mode ?? "assist";

  const goTab = (t: AvatarTab) => {
    setTab(t);
    setSelected(lists[t][0]?.id ?? null);
  };

  /** 处理完一条后：它离开了当前标签页就跳到本页的下一条。 */
  const afterAct = (id: string, updated: AvatarItem | null) => {
    if (updated) upsert(updated);
    const stillHere = updated ? tabOf(updated.status) === tab : false;
    if (!stillHere) {
      const rest = lists[tab].filter((x) => x.id !== id);
      setSelected(rest[0]?.id ?? null);
    }
    refreshStats();
  };

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      toast(errText(e), "err");
    } finally {
      setBusy(false);
    }
  };

  const send = (it: AvatarItem, text: string) =>
    run(async () => {
      // 后端只在真正发成功时返回事项；发送失败 / 回读不一致返回 Err（原因是中文），事项已存成「发送异常」
      let updated: AvatarItem;
      try {
        updated = await avatarSend(it.id, text);
      } catch (e) {
        const r = await avatarGet(it.id).catch(() => null);
        if (r) afterAct(it.id, r[0]);
        throw e;
      }
      afterAct(it.id, updated);
      toast("已以你的名义发出");
    });
  const merge = (it: AvatarItem, text: string) =>
    run(async () => {
      let updated: AvatarItem;
      try {
        updated = await avatarMerge(it.id, text);
      } catch (e) {
        const r = await avatarGet(it.id).catch(() => null);
        if (r) afterAct(it.id, r[0]);
        throw e;
      }
      afterAct(it.id, updated);
      toast(text.trim() ? "已合并，并以你的名义回复" : "已合并");
    });
  const ignore = (it: AvatarItem) =>
    run(async () => {
      await avatarIgnore(it.id);
      const r = await avatarGet(it.id).catch(() => null);
      afterAct(it.id, r ? r[0] : { ...it, status: "ignored" });
      toast("已忽略，不会回复");
    });
  const selfReply = (it: AvatarItem) =>
    run(async () => {
      await avatarSelfReply(it.id);
      const r = await avatarGet(it.id).catch(() => null);
      afterAct(it.id, r ? r[0] : { ...it, status: "self_replied" });
      toast("好的，这条你自己回");
    });

  const setCategoryAuto = async (key: string, auto: boolean) => {
    try {
      await avatarSetCategoryAuto(key, auto);
      setConfig((c) => (c ? { ...c, categories: c.categories.map((x) => (x.key === key ? { ...x, auto } : x)) } : c));
      toast(auto ? `以后「${catName(key, cats)}」会自动发` : `以后「${catName(key, cats)}」要你确认`);
    } catch (e) {
      toast(errText(e), "err");
    }
  };

  const changeMode = async (m: AvatarMode) => {
    const prev = status;
    setStatus((s) => (s ? { ...s, mode: m } : s));
    setConfig((c) => (c ? { ...c, mode: m } : c));
    try {
      await avatarSetMode(m);
    } catch (e) {
      setStatus(prev);
      toast(errText(e), "err");
    }
  };

  const checkAuth = async () => {
    try {
      const [, missing] = await avatarCheckIdentity();
      if (missing.length) toast(`还缺权限：${missing.join("、")}。在终端运行 lark-cli auth login 授权后再点一次`, "warn");
      else toast("飞书身份授权正常");
      setStatus(await avatarStatus());
    } catch (e) {
      toast(`${errText(e)}。在终端运行 lark-cli auth login 登录后再点一次`, "err");
    }
  };

  if (loadError) {
    return (
      <div className="av-page">
        <div className="alert-err" role="alert" style={{ margin: "16px 24px" }}>
          读取分身失败：{loadError}
        </div>
      </div>
    );
  }
  if (config === undefined) return <LoadingState text="正在读取分身…" />;
  if (config === null) {
    if (view === "wizard")
      return (
        <AvatarWizard
          onCancel={() => setView("main")}
          onDone={() => {
            setView("main");
            setConfig(undefined);
            setReload((n) => n + 1);
            toast("分身建好了");
          }}
        />
      );
    return <AvatarEmpty onCreate={onCreate ?? (() => setView("wizard"))} />;
  }
  if (view === "settings") {
    return (
      <AvatarSettings
        config={config}
        status={status}
        onBack={() => setView("main")}
        onSaved={(cfg) => {
          setConfig(cfg);
          setStatus((s) => (s ? { ...s, mode: cfg.mode } : s));
        }}
      />
    );
  }

  const watch = [config.watch_p2p && "私聊", config.watch_at_me && "@我", config.groups.length > 0 && `${config.groups.length} 个群`].filter(Boolean).join(" + ");
  const warn = [
    status?.poll_error ? `读取消息失败：${status.poll_error}` : "",
    status?.missing_scopes.length ? `飞书身份缺少权限：${status.missing_scopes.join("、")}` : "",
  ].filter(Boolean);
  const autoSplit = (stats?.auto_by_category ?? []).map(([k, n]) => `${catName(k, cats)} ${n}`).join(" · ");

  return (
    <div className="av-page">
      <PageHead
        title="分身"
        sub="替你看私聊和 @你 的消息，用你的 skill 处理，以你的名义回复"
        right={
          <>
            <div className="av-who">
              <Initial name={config.bot.name} />
              <div>
                <div className="n">{config.bot.name}</div>
                <div className="s">
                  skill：{config.main_skill || "未选"}
                  {watch ? ` · 盯 ${watch}` : ""}
                </div>
              </div>
            </div>
            <Segmented value={mode} options={MODE_OPTIONS} onChange={(m) => void changeMode(m)} ariaLabel="分身模式" size="md" testId="avatar-mode" />
            <button type="button" className="btn tr" onClick={() => setView("settings")}>
              <Settings />
              设置
            </button>
          </>
        }
      />
      {warn.length > 0 && (
        <div className="av-warnbar av-headwarn" role="alert">
          <TriangleAlert />
          <div style={{ flex: 1 }}>{warn.join("；")}</div>
          <button type="button" className="btn btn-sm btn-warn tr" onClick={() => void checkAuth()}>
            <KeyRound />
            去授权
          </button>
        </div>
      )}

      <div className="av-body scroll">
        <div className="av-stats">
          <div className="card av-stat hot" data-testid="avatar-stat-pending">
            <div className="k">
              <Hand />
              待你确认
            </div>
            <div className="v">{stats?.pending ?? counts.pending}</div>
            <div className="d">{stats?.oldest_pending_ms != null ? `最早一条等了 ${fmtWait(stats.oldest_pending_ms)}` : "没有在等你的"}</div>
          </div>
          <div className="card av-stat">
            <div className="k">
              <Zap />
              今天自动发出
            </div>
            <div className="v">{stats?.auto_sent_today ?? 0}</div>
            <div className="d">{autoSplit || "今天还没有自动发出"}</div>
          </div>
          <div className="card av-stat">
            <div className="k">
              <CheckCheck />
              今天已处理
            </div>
            <div className="v">{stats?.done_today ?? 0}</div>
            <div className="d">
              确认后发出 {stats?.sent_after_confirm_today ?? 0} · 忽略 {stats?.ignored_today ?? 0}
            </div>
          </div>
          <div className="card av-stat">
            <div className="k">
              <Clock />
              平均处理
            </div>
            <div className="v">{fmtDur(stats?.avg_process_ms)}</div>
            <div className="d">从收到消息到拟好回复</div>
          </div>
          <div className="card av-stat">
            <div className="k">
              <PenLine />
              你改过的回复
            </div>
            <div className="v">
              {stats?.edited_today ?? 0} / {stats?.sent_after_confirm_today ?? 0}
            </div>
            <div className="d">确认发出的里有 {stats?.edited_today ?? 0} 条改过</div>
          </div>
        </div>

        <div className="av-mix">
          <ItemList tab={tab} counts={counts} items={lists[tab]} selected={selected} cats={cats} now={now} onTab={goTab} onSelect={setSelected} />
          {item ? (
            <>
              <Conversation
                key={item.id}
                item={item}
                steps={steps?.id === item.id ? steps.list : []}
                stepsLoading={steps?.id !== item.id}
                cats={cats}
                skill={skill}
                busy={busy}
                onSend={(text) => void send(item, text)}
                onMerge={(text) => void merge(item, text)}
                onIgnore={() => void ignore(item)}
                onSelfReply={() => void selfReply(item)}
                onToggleAuto={(k, v) => void setCategoryAuto(k, v)}
              />
              <EvidencePane
                item={item}
                steps={steps?.id === item.id ? steps.list : []}
                cats={cats}
                skill={skill}
                onRequireConfirm={(k) => void setCategoryAuto(k, false)}
              />
            </>
          ) : (
            <div className="av-chat av-blank">
              <EmptyState icon={MessagesSquare} title="选择左侧的一条消息" desc="查看原消息、AI 的处理过程和拟好的回复" compact />
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
