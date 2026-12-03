import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { callsOf, emitEvent, resetTauri, setHandlers } from "../test/tauri";
import UpdateBanner from "./UpdateBanner";

vi.mock("@tauri-apps/api/core", async () => (await import("../test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("../test/tauri")).eventMock);
vi.mock("@tauri-apps/plugin-opener", async () => (await import("../test/tauri")).openerMock);

beforeEach(() => {
  resetTauri();
  setHandlers({
    update_status: { current: "0.1.20", available: "0.1.21", notes: null, checked_at: 1, error: null },
    // 下载完在等任务：一直不返回
    install_update: () => new Promise(() => {}),
    install_update_now: undefined,
  });
});

test("下载完还有任务在跑：提示等任务结束再重启，可以点立即重启", async () => {
  render(<UpdateBanner />);
  await userEvent.click(await screen.findByRole("button", { name: /立即更新/ }));
  expect(callsOf("install_update")).toHaveLength(1);
  emitEvent("update-progress", { downloaded: 100, total: 100 });
  emitEvent("update-waiting", { active: 2 });
  expect(screen.getByTestId("update-banner")).toHaveTextContent("新版本已下载，还有 2 个任务在跑，全部完成后自动安装并重启");
  await userEvent.click(screen.getByTestId("update-now"));
  expect(callsOf("install_update_now")).toHaveLength(1);
  // 任务跑完开始安装
  emitEvent("update-waiting", { active: 0 });
  expect(screen.getByTestId("update-banner")).toHaveTextContent("下载完成，正在安装，稍后自动重启");
  expect(screen.queryByTestId("update-now")).toBeNull();
});
