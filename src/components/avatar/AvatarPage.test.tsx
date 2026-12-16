import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { AvatarItem } from "../../api";
import { callsOf, emitEvent, openerMock, resetTauri, setHandlers } from "../../test/tauri";
import { ToastProvider } from "../common";
import AvatarPage from "./AvatarPage";

vi.mock("@tauri-apps/api/core", async () => (await import("../../test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("../../test/tauri")).eventMock);
vi.mock("@tauri-apps/plugin-opener", async () => (await import("../../test/tauri")).openerMock);

type DevMock = typeof import("../../mock/devMock");
let mock: DevMock;

const AVATAR_CMDS = [
  "avatar_get_config",
  "avatar_status",
  "avatar_stats",
  "avatar_list",
  "avatar_get",
  "avatar_send",
  "avatar_ignore",
  "avatar_self_reply",
  "avatar_set_category_auto",
  "avatar_set_mode",
  "avatar_check_identity",
  "avatar_user_profile",
];

/** 分身命令全部转给开发桩 devMock（每个测试重新加载一份，互不影响）。 */
function routeToDevMock(extra: Record<string, (a: Record<string, unknown>) => unknown> = {}) {
  setHandlers({
    ...Object.fromEntries(AVATAR_CMDS.map((c) => [c, (a: Record<string, unknown>) => mock.mockInvoke(c, a)])),
    ...extra,
  });
}

beforeEach(async () => {
  resetTauri();
  vi.resetModules();
  mock = await import("../../mock/devMock");
  routeToDevMock();
});

const renderPage = () => render(<AvatarPage />, { wrapper: ToastProvider });
const listItems = () => screen.getAllByTestId(/^avatar-item-/);

describe("分身页面", () => {
  test("shows pending tab by default with 4 items", async () => {
    renderPage();
    await screen.findByTestId("avatar-item-a");
    expect(screen.getByRole("tab", { name: /待确认/ })).toHaveAttribute("aria-selected", "true");
    expect(listItems()).toHaveLength(4);
    expect(listItems().map((e) => e.dataset.testid)).toEqual(["avatar-item-a", "avatar-item-b", "avatar-item-c", "avatar-item-p"]);
    // 默认选中第一条，中间显示原消息和拟好的回复
    expect(screen.getByTestId("avatar-incoming")).toHaveTextContent("工单那个导出 excel 一直转圈");
    expect(screen.getByLabelText("拟好的回复")).toHaveValue(
      "后端没挂，是导出接口一次拉全量超时了（单次 3 万多行）。先让客户把时间范围缩到一个月内导，我这边今天改成分批导出哈",
    );
  });

  test("send uses edited text", async () => {
    renderPage();
    const box = await screen.findByLabelText("拟好的回复");
    await userEvent.clear(box);
    await userEvent.type(box, "后端没挂，我下午改好");
    await userEvent.click(screen.getByRole("button", { name: "以我的名义发送" }));
    await waitFor(() => expect(callsOf("avatar_send")).toHaveLength(1));
    expect(callsOf("avatar_send")[0]).toEqual({ id: "a", text: "后端没挂，我下午改好" });
    // 发出后这条离开「待确认」
    await waitFor(() => expect(screen.queryByTestId("avatar-item-a")).not.toBeInTheDocument());
  });

  test("auto-sent item shows process timeline", async () => {
    renderPage();
    await screen.findByTestId("avatar-item-a");
    await userEvent.click(screen.getByRole("tab", { name: /已处理/ }));
    await userEvent.click(await screen.findByTestId("avatar-item-e"));
    expect(await screen.findByTestId("avatar-outgoing")).toHaveTextContent("https://example.feishu.cn/base/TD8y");
    expect(screen.getByText("分身自动发出")).toBeInTheDocument();

    const head = screen.getByRole("button", { name: /AI 处理过程/ });
    // 默认收起：看不到步骤
    expect(head).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("找链接")).not.toBeInTheDocument();
    await waitFor(() => expect(head).toHaveTextContent("3 步"));
    await userEvent.click(head);
    expect(await screen.findByText("找链接")).toBeInTheDocument();
    expect(screen.getByText("以你的名义发出")).toBeInTheDocument();
    // 自动发出的，右侧可以改成要确认
    expect(screen.getByRole("button", { name: "以后这类改成要确认" })).toBeInTheDocument();
  });

  test("release item hides auto checkbox", async () => {
    renderPage();
    expect(await screen.findByRole("checkbox", { name: "以后「问 bug / 查问题」自动发" })).toBeInTheDocument();
    await userEvent.click(screen.getByTestId("avatar-item-b"));
    await waitFor(() => expect(screen.getByLabelText("拟好的回复")).toHaveValue("今晚发不了哈，导出的修复还没做完，明天下午给你个时间"));
    expect(screen.queryByRole("checkbox", { name: /自动发/ })).not.toBeInTheDocument();
    // 发版类在列表里标「要你拍板」
    expect(screen.getByTestId("avatar-item-b")).toHaveTextContent("要你拍板");
  });

  test("write steps flagged", async () => {
    routeToDevMock({
      avatar_list: async (a) =>
        ((await mock.mockInvoke("avatar_list", a)) as AvatarItem[]).map((x) =>
          x.id === "a" ? { ...x, writes: ["在飞书项目建了缺陷单"] } : x,
        ),
    });
    renderPage();
    const row = await screen.findByTestId("avatar-item-a");
    expect(row).toHaveTextContent("做了 1 个写操作");
    expect(screen.getByTestId("avatar-item-b")).not.toHaveTextContent("写操作");
    // 忽略按钮旁提示写操作不会撤回，右侧列出写操作
    expect(screen.getByText("已做的 1 个写操作不会撤回")).toBeInTheDocument();
    expect(within(screen.getByRole("complementary", { name: "处理依据" })).getByText("在飞书项目建了缺陷单")).toBeInTheDocument();
  });

  test("avatar-item-updated event moves item in place", async () => {
    renderPage();
    await screen.findByTestId("avatar-item-c");
    const got = (await mock.mockInvoke("avatar_get", { id: "c" })) as [AvatarItem, unknown[]];
    emitEvent("avatar-item-updated", { ...got[0], status: "sent", final_text: "下周排满了" });
    await waitFor(() => expect(screen.queryByTestId("avatar-item-c")).not.toBeInTheDocument());
    expect(listItems()).toHaveLength(3);
    await userEvent.click(screen.getByRole("tab", { name: /已处理/ }));
    expect(await screen.findByTestId("avatar-item-c")).toBeInTheDocument();
  });

  test("approved PR shows merge button and merges with reply", async () => {
    routeToDevMock({ avatar_merge: (a) => mock.mockInvoke("avatar_merge", a) });
    renderPage();
    await userEvent.click(await screen.findByTestId("avatar-item-p"));
    // 消息里两个 PR 各一条状态：一个能合、一个要先审查
    const prs = await screen.findAllByTestId("avatar-pr");
    expect(prs).toHaveLength(2);
    expect(prs[0]).toHaveTextContent("demo-service !84 · 审查已准入，等你合并");
    expect(prs[1]).toHaveTextContent("demo-service !85 · 要先审查：demo-service !85：审查的不是最新提交");
    // 有合并按钮时，发送降为次要的「只发回复」；只有一个能合，按钮不带个数
    expect(screen.getByRole("button", { name: "只发回复" })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "合并并回复" }));
    await waitFor(() => expect(callsOf("avatar_merge")).toHaveLength(1));
    expect(callsOf("avatar_merge")[0]).toEqual({ id: "p", text: "!84 合了，!85 推过新代码还没重审，再审一遍哈" });
    await waitFor(() => expect(screen.queryByTestId("avatar-item-p")).not.toBeInTheDocument());
  });

  test("items without PR action show no merge button", async () => {
    renderPage();
    await screen.findByLabelText("拟好的回复");
    expect(screen.queryByRole("button", { name: "合并并回复" })).not.toBeInTheDocument();
    expect(screen.queryByTestId("avatar-pr")).not.toBeInTheDocument();
  });

  test("open in feishu button opens chat applink", async () => {
    openerMock.openUrl.mockClear();
    renderPage();
    await screen.findByTestId("avatar-item-a");
    await userEvent.click(screen.getByTestId("avatar-item-b"));
    await userEvent.click(screen.getByRole("button", { name: "在飞书打开" }));
    expect(openerMock.openUrl).toHaveBeenCalledWith("https://applink.feishu.cn/client/chat/open?openChatId=oc_a1b2c3d4e5f60718");
  });

  test("mode switch calls avatarSetMode", async () => {
    renderPage();
    await screen.findByTestId("avatar-item-a");
    await userEvent.click(screen.getByRole("radio", { name: /托管/ }));
    await waitFor(() => expect(callsOf("avatar_set_mode")).toEqual([{ mode: "auto" }]));
    expect(screen.getByRole("radio", { name: /托管/ })).toHaveAttribute("aria-checked", "true");
  });

  test("poll error shows warning bar", async () => {
    routeToDevMock({
      avatar_status: () => ({ running: true, mode: "assist", bot_connected: true, poll_error: "lark-cli 未登录", missing_scopes: [] }),
    });
    renderPage();
    const bar = await screen.findByRole("alert");
    expect(bar).toHaveTextContent("lark-cli 未登录");
    expect(within(bar).getByRole("button", { name: "去授权" })).toBeInTheDocument();
  });

  /** 把列表里的 a 改成指定状态（仍放在「待确认」页，只为看会话栏怎么渲染）。 */
  const routeWithA = (patch: Partial<AvatarItem>, extra: Record<string, (a: Record<string, unknown>) => unknown> = {}) =>
    routeToDevMock({
      avatar_list: async (a) => ((await mock.mockInvoke("avatar_list", a)) as AvatarItem[]).map((x) => (x.id === "a" ? { ...x, ...patch } : x)),
      ...extra,
    });

  test("failed item can be edited and sent", async () => {
    routeWithA({ status: "failed", reason: "AI 处理超时" });
    renderPage();
    expect((await screen.findAllByText("AI 处理超时")).length).toBeGreaterThan(0);
    const box = screen.getByLabelText("拟好的回复");
    await userEvent.clear(box);
    await userEvent.type(box, "我看下");
    await userEvent.click(screen.getByRole("button", { name: "以我的名义发送" }));
    await waitFor(() => expect(callsOf("avatar_send")).toEqual([{ id: "a", text: "我看下" }]));
  });

  test("send_error without sent id can be resent with last text", async () => {
    routeWithA({ status: "send_error", sent_msg_id: null, final_text: "上次没发出去的", reason: "发送失败：网络断了" });
    renderPage();
    expect(await screen.findByLabelText("拟好的回复")).toHaveValue("上次没发出去的");
    expect(screen.getAllByText("发送失败：网络断了").length).toBeGreaterThan(0);
    expect(screen.getByRole("button", { name: "以我的名义发送" })).toBeEnabled();
  });

  test("send_error with sent id shows check note and no send button", async () => {
    routeWithA({ status: "send_error", sent_msg_id: "om_x", final_text: "发过的", reason: "回读内容不一致" });
    renderPage();
    expect(await screen.findByText("这条已经发出过，回读内容不一致，请到飞书核对")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "以我的名义发送" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("拟好的回复")).not.toBeInTheDocument();
  });

  test("send failure shows backend error text", async () => {
    routeToDevMock({ avatar_send: () => Promise.reject("发送失败：网络断了") });
    renderPage();
    await screen.findByLabelText("拟好的回复");
    await userEvent.click(screen.getByRole("button", { name: "以我的名义发送" }));
    expect(await screen.findByText("发送失败：网络断了")).toBeInTheDocument();
    // 失败后取回了事项最新状态
    await waitFor(() => expect(callsOf("avatar_get").some((c) => c.id === "a")).toBe(true));
  });

  test("no config shows empty state", async () => {
    routeToDevMock({ avatar_get_config: () => null });
    renderPage();
    expect(await screen.findByText("给自己建一个分身")).toBeInTheDocument();
    expect(callsOf("avatar_list")).toHaveLength(0);
  });
});
