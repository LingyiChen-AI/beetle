// Beetle 的 dsh（DeepSeek Harness）工具调用守卫插件，由 Beetle 每次运行前写到群工作目录 `.agents/beetle-dsh-guard.mjs`，
// 经 `.agents/beetle-dsh.yml` 这个 patch 挂进 dsh。
//
// 每次工具调用前（`ctx.tools.guard`：同步、只能拒绝不能放行，后面的监听器翻不了盘）把调用翻译成 agy 钩子的格式，
// 交给 `beetle --agy-guard <规则文件>` 判定，禁止清单和受保护目录与 agy 共用一份规则（见 src-tauri/src/agy_guard.rs）：
// - `pwsh` / `bash`：命令 → `run_command.CommandLine`
// - `write` / `edit`：`file_path`；`apply_patch`：补丁里 `*** Add/Update/Delete File:`、`*** Move to:` 的路径 → 写文件
// - 其余工具（读文件、搜索、子代理、网页……）不判定；子代理里的命令同样会经过这里。
// 守卫没配置好、程序起不来、输出看不懂时一律拒绝（失败即拒绝）。
import { spawnSync } from "node:child_process";

export const name = "beetle-guard";
export const inject = ["tools"];

const SHELLS = new Set(["pwsh", "bash"]);
const WRITERS = new Set(["write", "edit"]);

function patchPaths(text) {
  const out = [];
  for (const line of String(text ?? "").split(/\r?\n/)) {
    const m = /^\*\*\* (?:Add File|Update File|Delete File|Move to):\s*(.+)$/.exec(line.trim());
    if (m) out.push(m[1].trim());
  }
  return out;
}

export function translate(exec) {
  const a = exec.arguments ?? {};
  if (SHELLS.has(exec.name)) return { name: "run_command", args: { CommandLine: String(a.command ?? "") } };
  if (exec.name === "apply_patch") return { name: "write_file", args: { Paths: patchPaths(a.patch) } };
  if (WRITERS.has(exec.name)) return { name: "write_file", args: { Path: String(a.file_path ?? "") } };
  return null;
}

export function apply(ctx, config) {
  const exe = config?.exe;
  const rules = config?.rules;
  const cwd = config?.cwd || process.cwd();
  ctx.tools.guard((exec) => {
    const call = translate(exec);
    if (!call) return undefined;
    if (!exe || !rules) return "Beetle 守卫没有配置好，已拒绝";
    const r = spawnSync(exe, ["--agy-guard", rules], {
      input: JSON.stringify({ cwd, toolCall: call }),
      encoding: "utf8",
      timeout: 15000,
      windowsHide: true,
    });
    if (r.error || r.status !== 0) {
      return `Beetle 守卫出错，已拒绝：${r.error?.message ?? (r.stderr || `退出码 ${r.status}`)}`;
    }
    try {
      const lines = String(r.stdout ?? "").trim().split(/\r?\n/);
      const d = JSON.parse(lines[lines.length - 1]);
      return d.decision === "allow" ? undefined : d.reason || "Beetle 禁止清单不允许这次调用";
    } catch {
      return "Beetle 守卫的输出看不懂，已拒绝";
    }
  });
}
