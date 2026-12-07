import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { view } from "../test/fixtures";
import BotList from "./BotList";

const renderList = (views: ReturnType<typeof view>[]) =>
  render(
    <BotList
      views={views}
      kindOf={() => "running"}
      selected={null}
      blockedOf={() => false}
      onSelect={() => {}}
      onGoEnv={() => {}}
      onAdd={() => {}}
    />,
  );

test("有会话在运行时显示数量气泡，没有时不显示", () => {
  renderList([
    view({ id: "b1", name: "BUG纠察队" }, { kind: "running" }, 23, true, 2),
    view({ id: "b2", name: "CodeReview" }, { kind: "running" }, 20, true, 0),
  ]);
  const bubbles = screen.getAllByRole("status");
  expect(bubbles).toHaveLength(1);
  expect(bubbles[0]).toHaveAccessibleName("2 个会话正在运行");
  expect(bubbles[0]).toHaveTextContent("2");
});
