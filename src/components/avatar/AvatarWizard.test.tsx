import { render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { AvatarConfig } from "../../api";
import { callsOf, resetTauri, setHandlers } from "../../test/tauri";
import { ToastProvider } from "../common";
import { ConfirmProvider } from "../ui";
import AvatarSettings from "./AvatarSettings";
import AvatarWizard, { DEFAULT_CATEGORIES, DEFAULT_HARD_KEYWORDS } from "./AvatarWizard";

vi.mock("@tauri-apps/api/core", async () => (await import("../../test/tauri")).coreMock);
vi.mock("@tauri-apps/api/event", async () => (await import("../../test/tauri")).eventMock);
vi.mock("@tauri-apps/plugin-opener", async () => (await import("../../test/tauri")).openerMock);

const BUG_HUNT_DIR = "C:/Users/demo/.claude/skills/bug-hunt";
// 本机 skill：my-skill 已导入，bug-hunt 还没导入
const LOCAL_SKILLS = [
  { name: "my-skill", location: "claude", description: "你的说话口吻和做事习惯", dir: "C:/Users/demo/.claude/skills/my-skill" },
  { name: "bug-hunt", location: "claude", description: "查 bug", dir: BUG_HUNT_DIR },
  // 同名装在 Codex 里的只列一次
  { name: "bug-hunt", location: "codex", description: "查 bug", dir: "C:/Users/demo/.codex/skills/bug-hunt" },
];
type Skill = { name: string; display_name: string; description: string; requires: string[]; builtin: boolean };
/** listSkills()：内置 + 已导入；每个测试重置，导入会往里加。 */
let skillList: Skill[] = [];

let baseHandlers: Record<string, unknown> = {};

const Wrap = ({ children }: { children: ReactNode }) => (
  <ToastProvider>
    <ConfirmProvider>{children}</ConfirmProvider>
  </ToastProvider>
);

function config(abilities: Partial<AvatarConfig["abilities"]> = {}): AvatarConfig {
  return {
    bot: {
      id: "avatar",
      name: "小李助理",
      app_id: "cli_avatar1",
      engine: "claude",
      start_with_client: false,
      timeout_minutes: 30,
      concurrency: 2,
      template: "avatar",
      skills: ["my-skill", "db-query"],
      extra_deny: [],
      auto_onboard: false,
      groups: [],
    },
    main_skill: "my-skill",
    mode: "assist",
    watch_p2p: true,
    watch_at_me: true,
    groups: [],
    ignore_users: [],
    abilities: { write: false, code_mr: false, git_credentials: [], ...abilities },
    categories: DEFAULT_CATEGORIES.map((c) => ({ ...c })),
    hard_keywords: [...DEFAULT_HARD_KEYWORDS],
    min_confidence: 0.8,
  };
}

const renderSettings = (cfg: AvatarConfig, onBack: () => void = () => {}) =>
  render(<AvatarSettings config={cfg} status={null} onBack={onBack} onSaved={() => {}} />, { wrapper: Wrap });

beforeEach(() => {
  resetTauri();
  skillList = [
    { name: "my-skill", display_name: "my-skill", description: "你的说话口吻和做事习惯", requires: [], builtin: false },
    { name: "db-query", display_name: "查库（只读）", description: "只读查库", requires: [], builtin: true },
  ];
  baseHandlers = {
    list_local_skills: () => LOCAL_SKILLS,
    list_skills: () => skillList.map((x) => ({ ...x })),
    import_local_skill: (a: Record<string, unknown>) => {
      const s = { name: "bug-hunt", display_name: "bug-hunt", description: "查 bug", requires: [], builtin: false };
      expect(a.dir).toBe(BUG_HUNT_DIR);
      skillList.push(s);
      return s;
    },
    avatar_check_identity: () => ["李明", []],
    avatar_check_creds: () => [],
    avatar_save_config: () => null,
  };
  setHandlers(baseHandlers);
});

describe("创建分身向导", () => {
  test("wizard walks 5 steps and saves", async () => {
    setHandlers({
      ...baseHandlers,
      feishu_create_app: (a: Record<string, unknown>) => {
        (a.onUrl as { onmessage: (u: string) => void }).onmessage("https://open.feishu.cn/x");
        return { appId: "cli_avatar1", botName: "小李助理" };
      },
    });
    const onDone = vi.fn();
    render(<AvatarWizard onDone={onDone} />, { wrapper: Wrap });
    const next = () => screen.getByRole("button", { name: /下一步/ });

    // ① 说明
    expect(screen.getByRole("heading", { name: "分身是什么" })).toBeInTheDocument();
    await userEvent.click(next());

    // ② 扫码建机器人：没扫码不能下一步
    expect(screen.getByRole("heading", { name: "创建你的分身机器人" })).toBeInTheDocument();
    expect(next()).toBeDisabled();
    await userEvent.click(screen.getByRole("button", { name: "开始扫码创建" }));
    await screen.findByTestId("avatar-scan-done");
    expect(callsOf("feishu_create_app")[0].groupMsg).toBe(true);
    expect(screen.getByLabelText("机器人名字")).toHaveValue("小李助理");
    await userEvent.click(next());

    // ③ 身份：检查通过才能下一步
    expect(await screen.findByText("已授权：李明")).toBeInTheDocument();
    expect(callsOf("avatar_check_identity")).toHaveLength(1);
    await userEvent.click(next());

    // ④ 选主 skill：列表来自 listSkills；本机没导入的 bug-hunt 单独列一次，带「导入」
    expect(next()).toBeDisabled();
    await userEvent.click(await screen.findByRole("button", { name: "选择 skill" }));
    await userEvent.click(await screen.findByRole("radio", { name: "my-skill" }));
    expect(screen.getByRole("radio", { name: "my-skill" })).toHaveAttribute("aria-checked", "true");
    expect(screen.queryByRole("radio", { name: "bug-hunt" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("radio", { name: /本机可导入/ }));
    expect(screen.getAllByRole("button", { name: "导入 bug-hunt" })).toHaveLength(1);
    await userEvent.click(screen.getByRole("button", { name: "完成" }));
    expect(screen.getByTestId("avatar-skill-my-skill")).toBeInTheDocument();
    await userEvent.click(next());

    // ⑤ 范围和模式：默认辅助
    expect(screen.getByRole("radio", { name: "辅助（推荐）" })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("switch", { name: "私聊我的" })).toHaveAttribute("aria-checked", "true");
    await userEvent.click(screen.getByRole("button", { name: /完成，开始用/ }));

    await waitFor(() => expect(callsOf("avatar_save_config")).toHaveLength(1));
    const { cfg, attempt } = callsOf("avatar_save_config")[0] as { cfg: AvatarConfig; attempt: string };
    expect(cfg.mode).toBe("assist");
    expect(cfg.main_skill).toBe("my-skill");
    expect(cfg.bot.skills[0]).toBe("my-skill");
    expect(new Set(cfg.bot.skills).size).toBe(cfg.bot.skills.length);
    expect(attempt).toBe(callsOf("feishu_create_app")[0].attempt);
    expect(cfg.bot.app_id).toBe("cli_avatar1");
    expect(cfg.bot.name).toBe("小李助理");
    expect(cfg.abilities).toEqual({ write: false, code_mr: false, git_credentials: [] });
    expect(cfg.categories.find((c) => c.key === "release")).toMatchObject({ locked: true, auto: false });
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  });
});

describe("分身设置", () => {
  test("code_mr off hides credential rows", async () => {
    renderSettings(config({ git_credentials: [{ platform: "gitee", host: "gitee.com", source: { type: "env", name: "GITEE_TOKEN" } }] }));
    const box = screen.getByTestId("avatar-abilities");
    expect(within(box).getByRole("switch", { name: "写操作" })).toHaveAttribute("aria-checked", "false");
    expect(within(box).getByText("开了以后分身可以用你的身份建单、改文档、流转工单；关着时只读，做不了的写进结论当建议")).toBeInTheDocument();
    expect(screen.queryAllByTestId("avatar-cred-row")).toHaveLength(0);
    // 关着时不去查凭据
    expect(callsOf("avatar_check_creds")).toHaveLength(0);
    // 发版那一行锁定
    expect(within(screen.getByTestId("avatar-cat-release")).getByText("一律确认（不可改）")).toBeInTheDocument();

    await userEvent.click(within(box).getByRole("switch", { name: "代码 / MR" }));
    expect(screen.getAllByTestId("avatar-cred-row")).toHaveLength(1);
    expect(screen.getByLabelText("环境变量名")).toHaveValue("GITEE_TOKEN");
  });

  test("automations default to confirm and save chosen level", async () => {
    renderSettings(config());
    const row = screen.getByTestId("avatar-auto-merge_pr");
    expect(within(row).getByRole("radio", { name: "要确认" })).toHaveAttribute("aria-checked", "true");
    expect(within(screen.getByTestId("avatar-auto-ask_review")).getByRole("radio", { name: "要确认" })).toHaveAttribute("aria-checked", "true");
    await userEvent.click(within(row).getByRole("radio", { name: "自动" }));
    await userEvent.click(within(screen.getByTestId("avatar-auto-ask_review")).getByRole("radio", { name: "关" }));
    await userEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(callsOf("avatar_save_config")).toHaveLength(1));
    const { cfg } = callsOf("avatar_save_config")[0] as { cfg: AvatarConfig };
    expect(cfg.automations).toEqual({ merge_pr: "auto", ask_review: "off" });
  });

  test("ignore rules: defaults shown, phrases and rules editable and saved", async () => {
    renderSettings(config());
    const phrases = screen.getByTestId("avatar-ignore-phrases");
    expect(phrases).toHaveTextContent("好的");
    await userEvent.click(within(phrases).getByRole("button", { name: "删除短语 好" }));
    await userEvent.type(screen.getByLabelText("添加忽略短语"), "已阅{Enter}");
    // 第三条（群通知）默认不勾，勾上；再加一条自己的
    expect(screen.getAllByTestId("avatar-ignore-rule")).toHaveLength(3);
    await userEvent.click(screen.getByRole("checkbox", { name: "启用规则 3" }));
    await userEvent.click(screen.getByRole("button", { name: "加一条规则" }));
    await userEvent.type(screen.getByLabelText("规则 4"), "机器人发的日报");
    await userEvent.click(screen.getByRole("button", { name: "删除规则 1" }));
    await userEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(callsOf("avatar_save_config")).toHaveLength(1));
    const { cfg } = callsOf("avatar_save_config")[0] as { cfg: AvatarConfig };
    expect(cfg.ignore?.phrases).toContain("已阅");
    expect(cfg.ignore?.phrases).not.toContain("好");
    expect(cfg.ignore?.rules.map((r) => [r.text.slice(0, 8), r.enabled])).toEqual([
      ["对方只是告诉我一", true],
      ["群里的通知、播报", true],
      ["机器人发的日报", true],
    ]);
  });

  test("env credential shows check result", async () => {
    setHandlers({ ...baseHandlers, avatar_check_creds: () => ["Gitee 凭据：环境变量 GITEE_TOKEN 不存在"] });
    renderSettings(config({ code_mr: true }));
    await userEvent.click(screen.getByRole("button", { name: "加一条凭据" }));
    const row = screen.getByTestId("avatar-cred-row");
    await userEvent.click(within(row).getByRole("radio", { name: "环境变量" }));
    await userEvent.type(within(row).getByLabelText("环境变量名"), "GITEE_TOKEN");
    await userEvent.click(screen.getByRole("button", { name: "保存并检查" }));

    await waitFor(() => expect(callsOf("avatar_save_config")).toHaveLength(1));
    const { cfg } = callsOf("avatar_save_config")[0] as { cfg: AvatarConfig };
    expect(cfg.abilities.code_mr).toBe(true);
    expect(cfg.abilities.git_credentials).toEqual([{ platform: "gitee", host: "gitee.com", source: { type: "env", name: "GITEE_TOKEN" } }]);
    await waitFor(() => expect(callsOf("avatar_check_creds")).toHaveLength(1));
    expect(await within(row).findByText("环境变量 GITEE_TOKEN 不存在")).toBeInTheDocument();
  });

  test("identity not logged in shows login command and missing scopes", async () => {
    let calls = 0;
    setHandlers({
      ...baseHandlers,
      avatar_check_identity: () => (++calls === 1 ? Promise.reject("lark-cli 未登录") : ["李明", ["im:message.p2p_msg:readonly"]]),
    });
    renderSettings(config());
    expect(await screen.findByTestId("avatar-login-cmd")).toHaveTextContent("lark-cli auth login");
    expect(screen.getByTestId("avatar-identity")).toHaveTextContent("lark-cli 未登录");
    await userEvent.click(screen.getByRole("button", { name: "重新检查" }));
    expect(await screen.findByText("im:message.p2p_msg:readonly")).toBeInTheDocument();
    expect(screen.getByText("已授权：李明")).toBeInTheDocument();
  });

  test("import local skill refreshes list and checks it", async () => {
    renderSettings(config());
    await userEvent.click(await screen.findByRole("button", { name: "更换 / 添加 skill" }));
    await userEvent.click(screen.getByRole("radio", { name: /本机可导入/ }));
    await userEvent.click(await screen.findByRole("button", { name: "导入 bug-hunt" }));
    await waitFor(() => expect(callsOf("import_local_skill")).toEqual([{ dir: BUG_HUNT_DIR }]));
    // 刷新后进了可选列表并自动勾上，「本机还有」那块消失
    expect(await screen.findByRole("checkbox", { name: "用 bug-hunt" })).toHaveAttribute("aria-checked", "true");
    expect(screen.queryByTestId("avatar-local-skills")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "完成" }));
    await userEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(callsOf("avatar_save_config")).toHaveLength(1));
    const { cfg } = callsOf("avatar_save_config")[0] as { cfg: AvatarConfig };
    expect(cfg.main_skill).toBe("my-skill");
    expect(cfg.bot.skills).toEqual(["my-skill", "db-query", "bug-hunt"]);
  });

  test("skill picker pages and searches", async () => {
    const many = Array.from({ length: 10 }, (_, i) => ({ name: `sk-${i}`, display_name: `技能${i}`, description: i === 9 ? "查库专用" : "", requires: [], builtin: false }));
    setHandlers({ ...baseHandlers, list_skills: () => [{ name: "my-skill", display_name: "", description: "", requires: [], builtin: false }, ...many] });
    renderSettings(config());
    await userEvent.click(await screen.findByRole("button", { name: "更换 / 添加 skill" }));
    expect(within(screen.getByTestId("avatar-skills")).getAllByRole("checkbox")).toHaveLength(8);
    expect(screen.getByTestId("avatar-skill-pager")).toHaveTextContent("1 / 2");
    await userEvent.click(screen.getByRole("button", { name: "下一页" }));
    expect(within(screen.getByTestId("avatar-skills")).getAllByRole("checkbox")).toHaveLength(3);
    // 搜索说明里的字：回到第一页，只剩匹配的
    await userEvent.type(screen.getByLabelText("搜索 skill"), "查库");
    expect(within(screen.getByTestId("avatar-skills")).getAllByRole("checkbox")).toHaveLength(1);
    expect(screen.queryByTestId("avatar-skill-pager")).not.toBeInTheDocument();
  });

  test("back with unsaved changes asks to confirm", async () => {
    const onBack = vi.fn();
    renderSettings(config(), onBack);
    await userEvent.click(screen.getByRole("switch", { name: "写操作" }));
    await userEvent.click(screen.getByRole("button", { name: "返回" }));
    const dlg = await screen.findByTestId("confirm-dialog");
    await userEvent.click(within(dlg).getByRole("button", { name: "取消" }));
    expect(onBack).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "返回" }));
    await userEvent.click(within(await screen.findByTestId("confirm-dialog")).getByRole("button", { name: "不保存，返回" }));
    await waitFor(() => expect(onBack).toHaveBeenCalledTimes(1));
  });
});
