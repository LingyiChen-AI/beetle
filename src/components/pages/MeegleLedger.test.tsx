import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import type { MeegleLedger } from "../../api";
import { callsOf, resetTauri, setHandlers } from "../../test/tauri";
import { emptyMeegle } from "./MeegleFields";
import { MeegleLedgerRow, ticketUrl } from "./MeegleLedger";

vi.mock("@tauri-apps/api/core", async () => (await import("../../test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("../../test/tauri")).eventMock);
const opened: string[] = [];
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: (u: string) => opened.push(u) }));

beforeEach(() => {
  resetTauri();
  opened.length = 0;
});

const target = { ...emptyMeegle(), project_key: "pk1", simple_name: "bot", work_item_type: "issue" };
const ledger: MeegleLedger = {
  path: "C:/data/meegle-index/jev-rpa.json",
  exists: true,
  synced_at: 1764812345,
  scope: "业务线=FreeClaw",
  projects: ["jev-rpa", "jev-rpa-agent"],
  items: [
    { id: "7200", name: "翻页漏单", where: ["flows/list.py:120"], seen: "2026-12-04 10:00" },
    { id: "7300", name: "别人手工建的", where: [], seen: null },
  ],
};

test("显示条数和范围，弹窗列出工单，点工单号打开飞书项目，能打开文件", async () => {
  setHandlers({ meegle_ledger: () => ledger, open_meegle_ledger: () => null });
  render(<MeegleLedgerRow project="jev-rpa" target={target} />);
  expect(await screen.findByText(/本机记着 2 条未关闭的缺陷.*范围 业务线=FreeClaw · 和 jev-rpa-agent 共用/)).toBeInTheDocument();
  expect(callsOf("meegle_ledger")[0]).toEqual({ project: "jev-rpa" });

  await userEvent.click(screen.getByRole("button", { name: "查看清单" }));
  const dlg = await screen.findByRole("dialog");
  expect(within(dlg).getByText("翻页漏单")).toBeInTheDocument();
  expect(within(dlg).getByText("flows/list.py:120")).toBeInTheDocument();
  await userEvent.click(within(dlg).getByRole("button", { name: "7200" }));
  expect(opened).toEqual(["https://project.feishu.cn/bot/issue/detail/7200"]);

  await userEvent.click(within(dlg).getByRole("button", { name: "打开文件" }));
  await waitFor(() => expect(callsOf("open_meegle_ledger")).toEqual([{ project: "jev-rpa" }]));
});

test("还没有清单时按钮不可点并给出说明", async () => {
  setHandlers({ meegle_ledger: () => ({ path: "", exists: false, synced_at: null, scope: "", projects: [], items: [] }) });
  render(<MeegleLedgerRow project="demo" target={target} />);
  expect(await screen.findByText(/还没有清单/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "查看清单" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "打开文件" })).toBeDisabled();
});

test("工单链接没有 simple_name 时用空间 key", () => {
  expect(ticketUrl({ simple_name: "", project_key: "pk9", work_item_type: "" }, "1")).toBe("https://project.feishu.cn/pk9/issue/detail/1");
});
