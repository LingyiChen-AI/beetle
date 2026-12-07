import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import App from "../../App";
import { baseHandlers } from "../../test/fixtures";
import { callsOf, resetTauri, setHandlers } from "../../test/tauri";

vi.mock("@tauri-apps/api/core", async () => (await import("../../test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("../../test/tauri")).eventMock);
vi.mock("@tauri-apps/api/window", async () => (await import("../../test/tauri")).windowMock);
vi.mock("@tauri-apps/api/app", async () => (await import("../../test/tauri")).appMock);
vi.mock("@tauri-apps/plugin-opener", async () => (await import("../../test/tauri")).openerMock);

beforeEach(() => resetTauri());

test("回复格式默认普通气泡，切到卡片后保存带上 reply_card", async () => {
  setHandlers(baseHandlers({ save_bot: (a: Record<string, unknown>) => a.bot }));
  render(<App />);
  await userEvent.click(await screen.findByRole("tab", { name: /设置/ }));
  const group = screen.getByRole("radiogroup", { name: "回复格式" });
  expect(within(group).getByRole("radio", { name: "普通气泡" })).toHaveAttribute("aria-checked", "true");
  await userEvent.click(within(group).getByRole("radio", { name: "卡片" }));
  expect(screen.getByText(/用飞书卡片回复/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "保存" }));
  await waitFor(() => expect(callsOf("save_bot")).toHaveLength(1));
  expect(callsOf("save_bot")[0]).toMatchObject({ bot: { id: "b1", reply_card: true } });
});
