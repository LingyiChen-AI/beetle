import { beforeEach, expect, test, vi } from "vitest";
import { avatarGet, avatarSend, avatarSetCategoryAuto, onAvatarItem } from "./api";
import { callsOf, emitEvent, resetTauri, setHandlers } from "./test/tauri";

vi.mock("@tauri-apps/api/core", async () => (await import("./test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("./test/tauri")).eventMock);

beforeEach(() => {
  resetTauri();
});

test("avatarSend calls invoke with id and text", async () => {
  setHandlers({ avatar_send: { id: "a" } });
  await avatarSend("a", "x");
  expect(callsOf("avatar_send")).toEqual([{ id: "a", text: "x" }]);
});

test("avatarSetCategoryAuto passes key and auto", async () => {
  setHandlers({ avatar_set_category_auto: undefined });
  await avatarSetCategoryAuto("prog", true);
  expect(callsOf("avatar_set_category_auto")).toEqual([{ key: "prog", auto: true }]);
});

test("avatarGet returns the item and steps tuple", async () => {
  setHandlers({ avatar_get: [{ id: "a" }, [{ seq: 1 }]] });
  const r = await avatarGet("a");
  expect(callsOf("avatar_get")).toEqual([{ id: "a" }]);
  expect(r?.[1]).toHaveLength(1);
});

test("onAvatarItem forwards the event payload", async () => {
  const cb = vi.fn();
  await onAvatarItem(cb);
  emitEvent("avatar-item-updated", { id: "z" });
  expect(cb).toHaveBeenCalledWith({ id: "z" });
});
