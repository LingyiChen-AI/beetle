// Beetle 取 dsh 模型列表用的插件，由 `dsh_models.yml` 这个 patch 挂进 dsh（同一个 patch 禁用 headless-runner，
// 所以不会真的执行任务、不调模型）。
//
// 用 dsh 自己的模型目录（和它界面里选模型用的同一套接口）列出每个提供方路由的模型，以及当前默认的提供方 / 模型，
// 打一行 `BEETLE_DSH_MODELS {...}` 到 stdout 后退出。官方 DeepSeek、腾讯云等自定义网关（llm-pi-ai 的 providers）
// 都按 dsh 实际生效的配置列出，Beetle 不写死任何提供方。
export const name = "beetle-models";
export const inject = ["llm", "agentDefaultModel"];

const MARK = "BEETLE_DSH_MODELS ";

async function collect(ctx) {
  const out = { default: null, providers: [] };
  try {
    const sel = ctx.agentDefaultModel.currentSelection();
    out.default = { provider: sel?.provider ?? null, model: sel?.model ?? null };
  } catch {}
  for (const p of ctx.llm.listProviders()) {
    const entry = { id: p.id, name: p.name ?? p.id, models: [], error: null };
    try {
      for (const m of await ctx.llm.listModels(p.id)) {
        entry.models.push({ id: m.id, name: m.name ?? m.id, description: m.description ?? null });
      }
    } catch (e) {
      entry.error = String(e?.message ?? e);
    }
    out.providers.push(entry);
  }
  return out;
}

export function apply(ctx) {
  // 撑住进程：headless-runner 被禁用后没有别的事要做，不撑着的话取完之前 dsh 就退出了
  const keep = setInterval(() => {}, 1000);
  setTimeout(() => {
    collect(ctx)
      .then((out) => process.stdout.write(MARK + JSON.stringify(out) + "\n", () => process.exit(0)))
      .catch((e) => {
        process.stderr.write(`beetle-models: ${e?.message ?? e}\n`);
        process.exit(3);
      })
      .finally(() => clearInterval(keep));
  }, 0);
}
