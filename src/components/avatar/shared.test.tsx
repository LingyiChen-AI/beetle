import { render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { resetTauri, setHandlers } from "../../test/tauri";
import { SenderAvatar, SenderName } from "./shared";

vi.mock("@tauri-apps/api/core", async () => (await import("../../test/tauri")).coreMock);

beforeEach(() => resetTauri());

const base = { sender_union_id: "", sender_name: "", chat_type: "p2p", chat_name: "" };

describe("发送人头像和名字", () => {
  test("fills empty name and avatar from feishu profile", async () => {
    setHandlers({ avatar_user_profile: () => ({ name: "贺六", avatar: "https://s1-imfile.feishucdn.com/a72" }) });
    const it = { ...base, sender_union_id: "ou_p1" };
    const { container } = render(
      <>
        <SenderAvatar item={it} />
        <span data-testid="nm">
          <SenderName item={it} />
        </span>
      </>,
    );
    await waitFor(() => expect(screen.getByTestId("nm")).toHaveTextContent("贺六"));
    expect(container.querySelector("img")).toHaveAttribute("src", "https://s1-imfile.feishucdn.com/a72");
  });

  test("falls back to p2p chat name and initial when lookup fails", async () => {
    setHandlers({
      avatar_user_profile: () => {
        throw new Error("查不到");
      },
    });
    const it = { ...base, sender_union_id: "ou_p2", chat_name: "王五" };
    const { container } = render(
      <>
        <SenderAvatar item={it} />
        <span data-testid="nm">
          <SenderName item={it} />
        </span>
      </>,
    );
    expect(screen.getByTestId("nm")).toHaveTextContent("王五");
    await waitFor(() => expect(container.querySelector(".av-ini")).toHaveTextContent("王"));
    expect(container.querySelector("img")).toBeNull();
  });
});
