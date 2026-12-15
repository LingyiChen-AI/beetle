// 56px 图标栏：机器人 / 分身（待确认数红色角标）/ 统计 / 项目 / 数据源 / 流程模板 / 技能中心 / 环境检查（异常时红色角标）/ 设置。
import { BarChart3, Bot, Database, FolderGit2, LayoutTemplate, Puzzle, Settings, Stethoscope, UsersRound, type LucideIcon } from "lucide-react";

export type Page = "bots" | "avatar" | "stats" | "projects" | "datasources" | "templates" | "skills" | "env" | "settings";

const ITEMS: { id: Page; label: string; Icon: LucideIcon }[] = [
  { id: "bots", label: "机器人", Icon: Bot },
  { id: "avatar", label: "分身", Icon: UsersRound },
  { id: "stats", label: "统计", Icon: BarChart3 },
  { id: "projects", label: "项目", Icon: FolderGit2 },
  { id: "datasources", label: "数据源", Icon: Database },
  { id: "templates", label: "流程模板", Icon: LayoutTemplate },
  { id: "skills", label: "技能中心", Icon: Puzzle },
  { id: "env", label: "环境检查", Icon: Stethoscope },
  { id: "settings", label: "设置", Icon: Settings },
];

export default function Rail({
  page,
  envIssues,
  avatarPending = 0,
  onGo,
}: {
  page: Page;
  envIssues: number;
  /** 分身待确认条数（角标） */
  avatarPending?: number;
  onGo: (p: Page) => void;
}) {
  return (
    <nav className="rail" aria-label="主导航">
      {ITEMS.map(({ id, label, Icon }) => {
        const n = id === "env" ? envIssues : id === "avatar" ? avatarPending : 0;
        const what = id === "avatar" ? "条待确认" : "项异常";
        return (
          <button
            key={id}
            type="button"
            className={`rail-btn tr ${page === id ? "on" : ""}`}
            aria-label={n ? `${label}（${n} ${what}）` : label}
            aria-current={page === id ? "page" : undefined}
            onClick={() => onGo(id)}
          >
            <Icon style={{ width: 20, height: 20 }} />
            {n > 0 && (
              <span className="badge" data-testid={`${id}-badge`}>
                {n}
              </span>
            )}
            <span className="tip">{n ? `${label} · ${n} ${id === "avatar" ? "条待确认" : "项需处理"}` : label}</span>
          </button>
        );
      })}
    </nav>
  );
}
