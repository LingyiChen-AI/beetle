// 创建分身向导 5 步（照原型 docs/mockups/avatar.html#wz 的 WB）：
// ① 分身是什么 → ② 扫码建分身机器人 → ③ 授权你的飞书身份 → ④ 选 skill → ⑤ 盯哪些消息、先用什么模式；完成时保存配置。
import { openUrl } from "@tauri-apps/plugin-opener";
import { ArrowLeft, ArrowRight, Check, CircleCheck, Copy, ExternalLink, KeyRound, LoaderCircle, Smartphone } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  DEFAULT_SKILLS,
  avatarSaveConfig,
  cancelCreateFeishuApp,
  createErrorText,
  createFeishuApp,
  errText,
  type AvatarCategory,
  type AvatarConfig,
  type AvatarMode,
  type Bot,
} from "../../api";
import { QrCode } from "../ui";
import Steps from "../wizard/Steps";
import { IdentityStatus, ModeCards, SkillPick, uniqSkills, useIdentity, WatchFields } from "./AvatarSettings";

const STEP_NAMES = ["分身是什么", "创建分身机器人", "授权你的飞书身份", "选 skill", "盯哪些消息"];

/** 默认类型（和后端 store/avatar_config.rs default_categories 一致）。 */
export const DEFAULT_CATEGORIES: AvatarCategory[] = [
  { key: "prog", name: "问进度", desc: "问某件事做到哪了、什么时候好", auto: true, locked: false },
  { key: "link", name: "要文档 / 链接", desc: "要文档、链接、账号地址、表格", auto: true, locked: false },
  { key: "ok", name: "简单确认 / 打招呼", desc: "只需要「收到 / 好的 / 我看下」的", auto: true, locked: false },
  { key: "bug", name: "问 bug / 查问题", desc: "报 bug、问为啥报错、数据对不上", auto: false, locked: false },
  { key: "req", name: "需求 / 排期", desc: "提需求、问排期、加活", auto: false, locked: false },
  { key: "release", name: "发版 / 上线", desc: "发版、上线、回滚", auto: false, locked: true },
];
export const DEFAULT_HARD_KEYWORDS = ["发版", "上线", "回滚", "删除", "撤回", "审批", "合同", "金额", "付款", "报价"];

/** 分身机器人（id 固定 avatar，模板 avatar）。 */
function avatarBot(name: string, appId: string, skills: string[]): Bot {
  return {
    id: "avatar",
    name,
    app_id: appId,
    engine: "claude",
    start_with_client: false,
    timeout_minutes: 30,
    concurrency: 2,
    template: "avatar",
    skills,
    extra_deny: [],
    auto_onboard: false,
    groups: [],
    trigger_mode: "mention",
  };
}

const WIZARD_MODES = [
  { value: "off" as const, title: "先关着", desc: "建好了，稍后再开。" },
  { value: "assist" as const, title: "辅助（推荐）", desc: "默认「问进度、要链接、简单确认」自动发，其余等你确认。" },
  { value: "auto" as const, title: "托管", desc: "全部直接发，只有兜底规则会拦。" },
];

function Flow({ nodes }: { nodes: string[] }) {
  return (
    <div className="av-flow">
      {nodes.map((n, i) => (
        <span key={n} className="flex items-center" style={{ gap: 6 }}>
          {i > 0 && <ArrowRight className="ar" />}
          <span className="nd">{n}</span>
        </span>
      ))}
    </div>
  );
}

function Perm({ icon, title, why }: { icon: ReactNode; title: string; why: string }) {
  return (
    <div className="av-pi">
      {icon}
      <div>
        {title}
        <div className="why">{why}</div>
      </div>
    </div>
  );
}

export default function AvatarWizard({ onDone, onCancel }: { onDone: (cfg: AvatarConfig) => void; onCancel?: () => void }) {
  const [step, setStep] = useState(1);
  // 第 2 步：扫码
  const [scanning, setScanning] = useState<string | null>(null);
  const [scanUrl, setScanUrl] = useState<string | null>(null);
  const [attempt, setAttempt] = useState<string | null>(null);
  const [appId, setAppId] = useState("");
  const [name, setName] = useState("");
  const [copied, setCopied] = useState(false);
  // 第 4 步：skill
  const [main, setMain] = useState("");
  const [others, setOthers] = useState<string[]>([...DEFAULT_SKILLS]);
  // 第 5 步：范围和模式
  const [watch, setWatch] = useState<Pick<AvatarConfig, "watch_p2p" | "watch_at_me" | "groups" | "ignore_users">>({
    watch_p2p: true,
    watch_at_me: true,
    groups: [],
    ignore_users: [],
  });
  const [mode, setMode] = useState<AvatarMode>("assist");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // 第 3 步进来时才查身份
  const identity = useIdentity(false);
  const checkIdentity = identity.check;
  const checkedOnce = useRef(false);
  useEffect(() => {
    if (step === 3 && !checkedOnce.current) {
      checkedOnce.current = true;
      void checkIdentity();
    }
  }, [step, checkIdentity]);

  // 关掉向导时取消还在等待的扫码创建
  const scanningRef = useRef<string | null>(null);
  scanningRef.current = scanning;
  useEffect(
    () => () => {
      const id = scanningRef.current;
      if (id) void cancelCreateFeishuApp(id).catch(() => {});
    },
    [],
  );

  const scan = async () => {
    setError(null);
    const id = crypto.randomUUID();
    setScanning(id);
    setScanUrl(null);
    setCopied(false);
    try {
      // 分身要收群里 @你 的消息，申请「获取群组中所有消息」权限
      const app = await createFeishuApp(id, setScanUrl, true);
      setAppId(app.appId);
      setName((n) => n || app.botName || "");
      setAttempt(id);
    } catch (e) {
      setError(createErrorText(e));
    } finally {
      setScanning(null);
      setScanUrl(null);
    }
  };

  const canNext =
    step === 1 ||
    (step === 2 && !!appId && !!attempt && !!name.trim()) ||
    (step === 3 && identity.state.kind === "ok") ||
    (step === 4 && !!main.trim()) ||
    step === 5;

  const finish = async () => {
    setError(null);
    setBusy(true);
    const cfg: AvatarConfig = {
      bot: avatarBot(name.trim(), appId, uniqSkills([main.trim(), ...others])),
      main_skill: main.trim(),
      mode,
      ...watch,
      abilities: { write: false, code_mr: false, git_credentials: [] },
      categories: DEFAULT_CATEGORIES.map((c) => ({ ...c })),
      hard_keywords: [...DEFAULT_HARD_KEYWORDS],
      min_confidence: 0.8,
    };
    try {
      await avatarSaveConfig(cfg, attempt);
      onDone(cfg);
    } catch (e) {
      setError(`保存失败：${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  let body: ReactNode = null;
  if (step === 1)
    body = (
      <>
        <h2>分身是什么</h2>
        <div className="av-lead">
          分身是一个替你回消息的助手。别人私聊你、在群里 @你，它先用你选的 skill 去查、去处理，再用你的口吻拟好回复，<b>以你本人的名义</b>
          发出去。发不发、怎么发，由你定的模式决定。
        </div>
        <Flow nodes={["有人私聊你 / @你", "分身归类（问 bug、要链接、问进度…）", "用你的 skill 处理", "拟好回复", "按模式：等你点发送 / 直接发"]} />
        <div className="av-feat">
          <div className="card">
            <b>
              <span className="av-dot off" />
              关闭
            </b>
            <p>不看消息、不处理。随时在「分身」页头切换。</p>
          </div>
          <div className="card">
            <b>
              <span className="av-dot assist" />
              辅助（半自动）
            </b>
            <p>处理完给你看结论和拟好的回复，你可以改，点发送才发。你勾成「自动发」的类型（比如要链接、问进度）直接发。</p>
          </div>
          <div className="card">
            <b>
              <span className="av-dot auto" />
              托管
            </b>
            <p>全部直接发。提到发版、删除、审批、金额，或拿不准的，还是会停下来等你。</p>
          </div>
        </div>
        <h4 className="av-h4">怎么用</h4>
        <div className="av-result" style={{ lineHeight: 1.9 }}>
          1. 在电脑上：「分身」页能看到等你确认的事、处理过的事和每天的数字。
          <br />
          2. 在手机上：分身机器人会私聊你一张卡片，点「发送 / 改一下 / 忽略」就行。
          <br />
          3. 你自己正在某个会话里回消息时，分身会让开，不抢答。
        </div>
      </>
    );
  if (step === 2)
    body = (
      <>
        <h2>创建你的分身机器人</h2>
        <div className="av-lead">分身需要一个属于你自己的飞书机器人。用飞书扫下面的码，在打开的页面里点「创建」，Beetle 会自动拿到应用信息，不用手动复制。</div>
        <div className="flex items-start" style={{ gap: 20 }}>
          <div style={{ flex: "none" }}>
            {appId ? (
              <div className="av-scan-done" data-testid="avatar-scan-done">
                <CircleCheck />
                <div>已创建</div>
                <div className="mono av-dim" style={{ fontSize: 11 }}>
                  {appId}
                </div>
              </div>
            ) : scanning ? (
              <div className="qr-box" data-testid="avatar-scan-pending">
                {scanUrl ? (
                  <QrCode text={scanUrl} size={168} label="飞书授权二维码" />
                ) : (
                  <div className="qr-placeholder">
                    <LoaderCircle className="spin" style={{ width: 18, height: 18 }} />
                    正在生成二维码…
                  </div>
                )}
              </div>
            ) : (
              <button type="button" className="btn btn-pri tr" onClick={() => void scan()}>
                <Smartphone />
                开始扫码创建
              </button>
            )}
            {scanning && (
              <div className="flex flex-wrap gap-2" style={{ marginTop: 10, maxWidth: 200 }}>
                {scanUrl && (
                  <>
                    <button type="button" className="btn btn-sm tr" onClick={() => void openUrl(scanUrl)}>
                      <ExternalLink />
                      在浏览器打开
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm tr"
                      onClick={() =>
                        void navigator.clipboard
                          ?.writeText(scanUrl)
                          .then(() => setCopied(true))
                          .catch(() => {})
                      }
                    >
                      <Copy />
                      {copied ? "已复制" : "复制链接"}
                    </button>
                  </>
                )}
                <button type="button" className="btn btn-ghost btn-sm tr" onClick={() => void cancelCreateFeishuApp(scanning)}>
                  取消创建
                </button>
              </div>
            )}
          </div>
          <div className="av-perm min-w-0 flex-1">
            <div style={{ fontWeight: 600 }}>这个机器人会申请这些权限，各自用来干嘛：</div>
            <Perm
              icon={<Check className="ok" />}
              title="收群里的全部消息"
              why="在你盯的群里实时看到 @你、回复你的消息。这是敏感权限，可能要管理员审批，审批前只能收到直接 @机器人的消息。"
            />
            <Perm icon={<Check className="ok" />} title="给你发消息、发卡片" why="把待确认的回复用卡片发到你手机上。" />
            <Perm icon={<Check className="ok" />} title="卡片按钮回调" why="你在卡片上点「发送 / 忽略」时，Beetle 能收到。" />
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-3" style={{ marginTop: 18 }}>
          <label className="av-muted" htmlFor="av-bot-name">
            机器人名字
          </label>
          <input id="av-bot-name" className="inp" style={{ width: 220 }} placeholder="例如：小李助理" value={name} onChange={(e) => setName(e.target.value)} />
          <span className="av-dim" style={{ fontSize: 12 }}>
            只有你能看到它发来的确认卡片，别人看到的回复都是你本人发的
          </span>
        </div>
      </>
    );
  if (step === 3)
    body = (
      <>
        <h2>授权你的飞书身份</h2>
        <div className="av-lead">
          机器人只能收群消息。<b>查你的私聊、以你的名义发消息</b>，要用你本人的飞书登录（lark-cli 的用户身份）。
        </div>
        <div className="av-perm" style={{ marginBottom: 16 }}>
          <Perm icon={<KeyRound className="key" />} title="读你的私聊消息" why="飞书不会主动推送你的私聊，分身定时去查：有人在聊时 15 秒一次，平时 2 分钟一次。" />
          <Perm icon={<KeyRound className="key" />} title="以你的名义发消息" why="对方看到的就是你本人发的。每一条发出的消息都记在「已处理」里，能随时翻。" />
        </div>
        <IdentityStatus state={identity.state} onRecheck={() => void identity.check()} />
      </>
    );
  if (step === 4)
    body = (
      <>
        <h2>选 skill</h2>
        <div className="av-lead">
          分身按这些 skill 的习惯和流程处理消息。<b>主 skill</b> 决定回复的口吻，一般是写你本人习惯的那个；其余是它能用的工具，比如查 bug、查工单。没有自己的 skill？去「技能中心」导入或新建一个。
        </div>
        <SkillPick main={main} others={others} onMain={setMain} onOthers={setOthers} />
      </>
    );
  if (step === 5)
    body = (
      <>
        <h2>盯哪些消息，先用什么模式</h2>
        <div className="av-lead">
          建议先用<b>辅助</b>跑几天，看它拟的回复靠不靠谱，再把放心的类型改成自动发。
        </div>
        <WatchFields wizard value={watch} onChange={(p) => setWatch((w) => ({ ...w, ...p }))} />
        <div style={{ marginTop: 14 }}>
          <ModeCards value={mode} options={WIZARD_MODES} onChange={setMode} />
        </div>
      </>
    );

  return (
    <div className="av-page">
      <div className="av-body scroll">
        <div className="av-wz">
          <div className="card" style={{ padding: "14px 20px" }}>
            <Steps cur={step} names={STEP_NAMES} />
          </div>
          <div className="card av-wz-card" data-testid={`avatar-wizard-step-${step}`}>
            {error && (
              <div className="alert-err" role="alert" style={{ marginBottom: 12 }}>
                {error}
              </div>
            )}
            {body}
            <div className="av-wz-foot">
              {step > 1 ? (
                <button type="button" className="btn tr" disabled={busy} onClick={() => setStep(step - 1)}>
                  <ArrowLeft />
                  上一步
                </button>
              ) : onCancel ? (
                <button type="button" className="btn btn-ghost tr" onClick={onCancel}>
                  取消
                </button>
              ) : (
                <span />
              )}
              <span className="av-dim">
                第 {step} / {STEP_NAMES.length} 步
              </span>
              {step < STEP_NAMES.length ? (
                <button type="button" className="btn btn-pri tr" disabled={!canNext} onClick={() => setStep(step + 1)}>
                  下一步
                  <ArrowRight />
                </button>
              ) : (
                <button type="button" className="btn btn-pri tr" disabled={busy} onClick={() => void finish()}>
                  {busy ? <LoaderCircle className="spin" /> : <Check />}
                  完成，开始用
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
