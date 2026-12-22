import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { AiOptionChips, TREE_SEP } from "./MeegleFields";

const opt = (id: string, name: string) => ({ id, name });

describe("AiOptionChips：AI 判断的可选项", () => {
  it("超过 8 个默认收起，可展开；下面一行说明 AI 从几项里选", async () => {
    const options = Array.from({ length: 12 }, (_, i) => opt(`o${i}`, `模块${i}`));
    const onToggle = vi.fn();
    render(<AiOptionChips options={options} isOn={(id) => id !== "o1"} onToggle={onToggle} tail="判断不出就不填" testId="chips" />);
    expect(screen.getAllByRole("button", { pressed: true }).length + screen.getAllByRole("button", { pressed: false }).length).toBe(8);
    expect(screen.getByTestId("chips")).toHaveTextContent("AI 从 11 项里选（已排除 1 项），判断不出就不填");
    await userEvent.click(screen.getByRole("button", { name: "展开全部 12 项" }));
    expect(screen.getByRole("button", { name: "模块11" })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "模块3" }));
    expect(onToggle).toHaveBeenCalledWith("o3");
    expect(screen.getByRole("button", { name: "收起" })).toBeInTheDocument();
  });

  it("树形选项按父级分组，按钮只显示末级名字", () => {
    const options = [
      opt("a", `平台与三方黑盒适配${TREE_SEP}平台DOM/组件库/灰测店铺差异`),
      opt("b", `平台与三方黑盒适配${TREE_SEP}平台风控`),
      opt("c", "非有效缺陷"),
    ];
    render(<AiOptionChips options={options} isOn={() => true} onToggle={() => {}} tail="判断不出就不填" />);
    expect(screen.getByText("平台与三方黑盒适配")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "平台DOM/组件库/灰测店铺差异" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "非有效缺陷" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /展开全部/ })).toBeNull();
  });
});
