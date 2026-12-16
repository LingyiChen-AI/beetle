import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, test } from "vitest";
import { ProjectChips } from "./OverviewTab";

describe("所在群的负责项目", () => {
  test("many projects collapse to +N and hover shows all", async () => {
    render(<ProjectChips projects={["demo-service", "web-console", "worker"]} />);
    const box = screen.getByTestId("group-projects");
    expect(box).toHaveTextContent("demo-service+2");
    expect(box).not.toHaveTextContent("web-console");
    await userEvent.hover(box);
    const tip = await screen.findByRole("tooltip");
    expect(tip).toHaveTextContent("demo-serviceweb-consoleworker");
  });

  test("single project shows as is, none shows dash", () => {
    const { rerender } = render(<ProjectChips projects={["billing"]} />);
    expect(screen.getByTestId("group-projects")).toHaveTextContent("billing");
    expect(screen.queryByText(/^\+/)).not.toBeInTheDocument();
    rerender(<ProjectChips projects={[]} />);
    expect(screen.getByText("—")).toBeInTheDocument();
  });
});
