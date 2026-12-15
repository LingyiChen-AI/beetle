"""Beetle 内置技能公共函数：读运行时配置、以用户身份调 lark-cli。

运行时配置文件路径由环境变量 BEETLE_RUNTIME 给出（旧名 BUG_PATROL_RUNTIME 也认，客户端两个都设），客户端每次运行前按群生成。
字段：chat_id、group_name、doc_url、owner_open_id、code_root、projects（本次可查的项目）、dbs（这些项目关联的数据源，对象数组）、
preferred_projects（本群常用项目）、all_projects（true = 全部项目可查，由 AI 按问题定位项目；私聊固定为 true），
以及本次触发的 trigger_message_id、trigger_sender_open_id（机器人应用的 open_id，和 owner_open_id 不可比，只作记录）、
trigger_is_owner（客户端按 union_id 判定的「触发人是机器人主人」，p2p_context 要求为 true）。
owner_open_id 是 lark-cli 应用下的 open_id，只能和 lark-cli 读回的 id 比较。
"""
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

for _s in (sys.stdout, sys.stderr):
    try:
        _s.reconfigure(encoding="utf-8")
    except Exception:
        pass

# 机器人身份相关的环境变量：读群历史、写文档要用机器人主人本人的用户身份，
# 调用时去掉这些变量，回落到本机默认（用户身份）配置。
_BRIDGE_ENV_KEYS = ("LARK_CHANNEL", "LARK_CHANNEL_HOME", "LARK_CHANNEL_PROFILE", "LARKSUITE_CLI_CONFIG_DIR")


RUNTIME_ENVS = ("BEETLE_RUNTIME", "BUG_PATROL_RUNTIME")


def load_runtime():
    path = next((os.environ[k] for k in RUNTIME_ENVS if os.environ.get(k)), None)
    if not path:
        raise SystemExit("缺少环境变量 BEETLE_RUNTIME（旧名 BUG_PATROL_RUNTIME）：本脚本只能由 Beetle 客户端拉起的运行调用")
    p = Path(path)
    if not p.exists():
        raise SystemExit(f"找不到运行时配置 {p}，请让机器人主人在客户端里重新触发")
    try:
        return json.loads(p.read_text(encoding="utf-8-sig"))
    except json.JSONDecodeError as e:
        raise SystemExit(f"运行时配置 {p} 不是合法 JSON：{e}")


def expand(p):
    return Path(os.path.expanduser(p))


# 只读模式：分身没开「写」能力时，客户端给 Agent 进程注入 BEETLE_READONLY=1。
# Claude 的 deny 规则只拦 Bash 直接敲的命令，拦不住 skill 的 python 脚本，所以这里在脚本的统一入口再拦一次。
READONLY_ENV = "BEETLE_READONLY"

# 只读白名单（fail-closed）：lark-cli 命令只有命中下面的读动词 / 读 shortcut 才判读，其余一律判写。
# 命中规则：shortcut（`+xxx-yyy`）取整个名字查 _READ_SHORTCUTS，或首词在 _READ_FIRST、末词在 _READ_VERBS；
# typed 命令（`mail user_mailbox.messages list`）取最后一段按 . 拆开的末词查 _READ_VERBS。
# 注意：BEETLE_READONLY 是防误操作，不是防对抗：脚本绕开 bp_common 直接调用的不在拦截范围。
_READ_VERBS = {"get", "list", "search", "fetch", "mget", "query", "status", "view", "info", "detail", "diff",
               "download", "export", "help", "preview", "screenshot", "options", "history", "verify", "lint",
               "inspect", "batch-get"}
_READ_FIRST = {"get", "list", "search", "fetch", "query"}
# 已知的读 shortcut：skill 脚本里实际用到的，以及 lark-cli 各域 --help 里名字不带读动词的读命令。
_READ_SHORTCUTS = {"+search-user", "+search-event", "+messages-mget", "+chat-messages-list", "+record-list",
                   "+record-search", "+field-list", "+fetch", "+agenda", "+freebusy", "+triage", "+message",
                   "+messages", "+thread", "+room-find", "+url-resolve", "+title-resolve", "+get-my-tasks",
                   "+get-related-tasks", "+suggestion", "+media-download", "+media-preview", "+resource-download",
                   "+task_result", "+member-list", "+status", "+inspect"}
# 与 lark-cli 写子命令无关的管理 / 查看命令。
_READ_DOMAINS = {"schema", "skills", "doctor", "help", "update"}


def readonly_enabled():
    return os.environ.get(READONLY_ENV) == "1"


def require_writable(what):
    """只读模式下抛出明确的中文错误，不执行写操作。what 是命令或动作的简述。"""
    if readonly_enabled():
        raise SystemExit(f"分身只读模式：不能执行写操作 {what}")


def _shortcut_is_read(name):
    n = name.lower()
    if n in _READ_SHORTCUTS:
        return True
    parts = [w for w in n.lstrip("+").split("-") if w]
    return bool(parts) and (parts[0] in _READ_FIRST or parts[-1] in _READ_VERBS)


def is_write_lark(args):
    """判断 lark-cli 参数是不是写操作（fail-closed：读白名单之外一律算写）。api 只有 GET / HEAD 算读。"""
    if not args:
        return False
    if "--help" in args or "-h" in args:
        return False
    if args[0] in _READ_DOMAINS:
        return False
    if args[0] == "api":
        return not (len(args) > 1 and args[1].upper() in ("GET", "HEAD"))
    pos = []
    for tok in args[1:]:
        if tok.startswith("-"):
            break
        pos.append(tok)
    if not pos:
        return False  # 只有域名：打印帮助
    if pos[0].startswith("+"):
        return not _shortcut_is_read(pos[0])
    last = pos[-1].lower().replace("-", "_").split(".")[-1]
    return last not in {v.replace("-", "_") for v in _READ_VERBS}


def lark_cli(args, cwd=None):
    """以用户身份调用 lark-cli，绕开 Windows 的 .cmd 壳（多行参数会被截断）。返回 (code, stdout, stderr)。"""
    if readonly_enabled() and is_write_lark(args):
        require_writable("lark-cli " + " ".join(args[:2]))
    lark = shutil.which("lark-cli")
    if not lark:
        raise SystemExit("找不到 lark-cli")
    run_js = os.path.join(os.path.dirname(lark), "node_modules", "@larksuite", "cli", "scripts", "run.js")
    env = {k: v for k, v in os.environ.items() if k not in _BRIDGE_ENV_KEYS}
    p = subprocess.run(["node", run_js, *args], capture_output=True, encoding="utf-8", env=env, cwd=cwd)
    return p.returncode, p.stdout or "", p.stderr or ""


def lark_json(args, cwd=None):
    code, out, err = lark_cli(args, cwd=cwd)
    if code != 0:
        raise SystemExit(f"lark-cli {' '.join(args[:2])} 失败 code={code}\n{err[:800]}\n{out[:800]}")
    return json.loads(out)


SHARE_KEEP_SECONDS = 2 * 24 * 3600


def run_share_path(rt, name):
    """同一次运行里几个记录脚本之间传值用的文件：<meegle_index_dir>/runs/<触发消息 id>.<name>.json。
    （如多维表格的「同飞书项目工单」字段读飞书项目脚本这次实际填的值，保证两边一致。）没有触发消息时返回 None。"""
    root, mid = rt.get("meegle_index_dir"), rt.get("trigger_message_id")
    if not root or not mid or not all(c.isalnum() or c in "_-" for c in mid):
        return None
    return Path(root) / "runs" / f"{mid}.{name}.json"


def write_run_share(rt, name, data):
    import time
    p = run_share_path(rt, name)
    if p is None:
        return
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    for old in p.parent.glob("*.json"):  # 顺手清掉两天前的
        try:
            if time.time() - old.stat().st_mtime > SHARE_KEEP_SECONDS:
                old.unlink()
        except OSError:
            pass


def read_run_share(rt, name):
    p = run_share_path(rt, name)
    if p is None or not p.exists():
        return None
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
