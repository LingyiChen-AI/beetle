// 项目「建飞书项目工单」配置里的「查重清单」：机器人建单前用来判断是不是老问题的本机未关闭工单清单
// （技能脚本 bp_meegle.py 维护，按项目一份）。这里只读：看列表、点工单号打开飞书项目、打开清单文件。
import { openUrl } from "@tauri-apps/plugin-opener";
import { FileText, ListChecks, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { errText, meegleLedger, openMeegleLedger, type MeegleLedger, type MeegleTarget } from "../../api";
import { Modal } from "../ui";

const fmtTime = (ts: number | null) => {
  if (!ts) return "未同步";
  const d = new Date(ts * 1000);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
};

export const ticketUrl = (t: Pick<MeegleTarget, "simple_name" | "project_key" | "work_item_type">, id: string) =>
  `https://project.feishu.cn/${t.simple_name || t.project_key}/${t.work_item_type || "issue"}/detail/${id}`;

export function MeegleLedgerRow({ project, target }: { project: string; target: MeegleTarget }) {
  const [view, setView] = useState<MeegleLedger | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);

  const load = useCallback(() => {
    setError(null);
    meegleLedger(project)
      .then(setView)
      .catch((e) => setError(errText(e)));
  }, [project]);
  useEffect(load, [load]);

  const openFile = () => {
    setError(null);
    openMeegleLedger(project).catch((e) => setError(errText(e)));
  };

  const shared = (view?.projects ?? []).filter((x) => x !== project);
  const sharedText = shared.length ? ` · 和 ${shared.join("、")} 共用` : "";
  const summary = !view
    ? "读取中…"
    : !view.exists
      ? "还没有清单：机器人第一次给这个项目建飞书项目工单时自动生成"
      : `本机记着 ${view.items.length} 条未关闭的缺陷 · 同步于 ${fmtTime(view.synced_at)}${view.scope ? ` · 范围 ${view.scope}` : ""}${sharedText}`;

  return (
    <div data-testid={`ledger-${project}`}>
      <div className="flex flex-wrap items-center" style={{ gap: 8 }}>
        <span className="lbl" style={{ margin: 0 }}>
          查重清单
        </span>
        <span style={{ fontSize: 12, color: "var(--dim)" }}>{summary}</span>
        <span className="flex-1" />
        <button type="button" className="btn btn-sm tr" disabled={!view?.exists} onClick={() => setOpen(true)}>
          <ListChecks />
          查看清单
        </button>
        <button type="button" className="btn btn-sm tr" disabled={!view?.exists} onClick={openFile}>
          <FileText />
          打开文件
        </button>
        <button type="button" className="btn btn-ghost btn-sm tr" aria-label="重新读取清单" title="重新读取清单" onClick={load}>
          <RefreshCw />
        </button>
      </div>
      <div style={{ fontSize: 12, color: "var(--dim)", marginTop: 4 }}>
        机器人建单前先看这份清单：判断是同一个 bug 就在老单子上追加评论，老单子已关闭才新建。清单只含本项目范围内的单（范围相同的项目共用一份），超过 4 小时才联网刷新一次。
      </div>
      {error && <div style={{ fontSize: 12, color: "var(--danger-fg)", marginTop: 4 }}>{error}</div>}
      {open && view && (
        <Modal
          title={`查重清单 · ${project}`}
          icon={ListChecks}
          subtitle={`${view.items.length} 条未关闭的缺陷 · 同步于 ${fmtTime(view.synced_at)}${view.scope ? ` · 范围 ${view.scope}` : ""}${sharedText}`}
          width={860}
          onClose={() => setOpen(false)}
          footer={
            <>
              <span className="mono truncate" style={{ fontSize: 11, color: "var(--dim)", marginRight: "auto", maxWidth: 480 }} title={view.path}>
                {view.path}
              </span>
              <button type="button" className="btn tr" onClick={openFile}>
                <FileText />
                打开文件
              </button>
              <button type="button" className="btn btn-pri tr" onClick={() => setOpen(false)}>
                关闭
              </button>
            </>
          }
        >
          {view.items.length === 0 ? (
            <div style={{ color: "var(--dim)", fontSize: 13, padding: "12px 0" }}>清单是空的：本项目范围内没有未关闭的缺陷。</div>
          ) : (
            <table className="t" style={{ width: "100%", fontSize: 12 }}>
              <thead>
                <tr>
                  <th style={{ width: 110 }}>工单号</th>
                  <th>标题</th>
                  <th style={{ width: 200 }}>根因位置</th>
                  <th style={{ width: 120 }}>最近出现</th>
                </tr>
              </thead>
              <tbody>
                {view.items.map((i) => (
                  <tr key={i.id}>
                    <td>
                      <button type="button" className="lnk mono" onClick={() => void openUrl(ticketUrl(target, i.id))}>
                        {i.id}
                      </button>
                    </td>
                    <td style={{ wordBreak: "break-all" }}>{i.name}</td>
                    <td className="mono" style={{ wordBreak: "break-all", whiteSpace: "pre-line", color: "var(--muted)" }}>
                      {i.where.join("\n") || "—"}
                    </td>
                    <td style={{ color: "var(--muted)" }}>{i.seen ?? "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Modal>
      )}
    </div>
  );
}
