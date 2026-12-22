"""写飞书多维表格：以机器人主人的用户身份调 lark-cli `base`，只用标准库。入口是 issue-record/scripts/record_bitable.py。

项目运行时配置里的 `bitable` 段（客户端项目页配置）：table_name、columns（每个字段一个来源，见 SOURCES）、dedup。
- 表格在第一次记录时自动新建（以机器人主人身份建在「我的空间」，按配置的字段建列），记在 <bitable_index_dir>/<项目名 hex>.json；
  之后每次写入前把配置里新加的列补上；
- 报告里的内容（标题、结论、复现步骤……）从 reports/ 下的报告 markdown 取；
- 提问人、提问时间、问题原文、消息链接按运行时配置里的 trigger_message_id 现取（lark-cli 读消息，发送人 id 能直接写进人员列）；
- `ai` 列由机器人判断后用 `--field 列名=值` 传进来（单选 / 多选从可选项里挑，人员从候选人里挑，多个用「、」隔开）；
- `fixed` 列写配置里的固定值；
- `meegle.*` 列（「同飞书项目工单」）取飞书项目脚本这次实际填进工单的值（字段、处理人、标题、链接），两边保证一致；
  单选列的选项用工单配置里的选项；所以要先建飞书项目工单再写表；
- 开了查重时，「标题」列已有同名记录就不新增，只更新出现次数、最近出现时间。

退出码：0 成功；2 参数 / 配置 / 报告格式不对；4 lark-cli 调用失败。
"""
import argparse
import json
import os
import re
import sys
import time
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

from bp_common import read_run_share
from bp_issue import parse_report, IssueError, EXIT_OK, EXIT_USAGE, EXIT_API

# 来源 key → (界面名称, 适用的列类型)。客户端 src/components/pages/BitableFields.tsx 里有同一份清单。
TEXT = ("text", "url", "phone", "email")
SOURCES = {
    "report.title": ("标题（一句话问题）", TEXT),
    "report.conclusion": ("结论 / 根因", TEXT),
    "report.locations": ("根因位置（文件:行号）", TEXT),
    "report.steps": ("复现步骤", TEXT),
    "report.fix": ("修复建议", TEXT),
    "report.evidence": ("数据依据", TEXT),
    "report.code_version": ("代码版本", TEXT),
    "report.body": ("报告全文", TEXT),
    "msg.asker": ("提问人", TEXT + ("user",)),
    "msg.asked_at": ("提问时间", TEXT + ("datetime",)),
    "msg.question": ("问题原文", TEXT),
    "msg.link": ("群消息链接", TEXT),
    "run.group": ("群名", TEXT + ("select",)),
    "run.project": ("项目", TEXT + ("select",)),
    "run.recorded_at": ("记录时间", TEXT + ("datetime",)),
    "run.links": ("其他记录的链接（飞书项目 / issue / 文档）", TEXT),
    "dedup.count": ("出现次数", ("number",)),
    "dedup.first_seen": ("首次出现时间", TEXT + ("datetime",)),
    "dedup.last_seen": ("最近出现时间", TEXT + ("datetime",)),
    "meegle.assignee": ("同飞书项目工单：处理人", TEXT + ("user",)),
    "meegle.url": ("同飞书项目工单：工单链接", TEXT),
    "meegle.title": ("同飞书项目工单：工单标题", TEXT),
    # 另有动态来源 `meegle.field:<字段名>`：同飞书项目工单的某个字段（选项名）
    "ai": ("AI 判断", None),
    "fixed": ("固定值", None),
}
NUMBER = ("number", "currency", "rating", "progress")
TEXT_MAX = 20000
LOC_RE = re.compile(r"[\w./\\-]+\.[A-Za-z]{1,8}:\d+")
SECTION_ALIASES = {
    "结论": "conclusion", "根因": "conclusion", "结论 / 根因": "conclusion", "原因": "conclusion",
    "根因位置": "locations", "复现步骤": "steps", "操作步骤": "steps", "修复建议": "fix",
    "数据依据": "evidence", "依据": "evidence", "代码版本": "code_version",
}


def _default_runner(args, cwd=None):
    from bp_common import lark_cli
    return lark_cli(args, cwd=cwd)


INLINE_MAX = 8000  # Windows 命令行上限约 32K 字，JSON 太长就写临时文件用 @文件 传


def _json_call(runner, args, flag, data, what):
    """带一个 JSON 参数调 lark-cli：短的直接放命令行；长的写临时文件，用 `@文件名`（lark-cli 只认相对路径，所以在文件所在目录执行）。"""
    import tempfile
    text = json.dumps(data, ensure_ascii=False)
    if len(text) <= INLINE_MAX:
        return _call(runner, [*args, flag, text], what)
    with tempfile.TemporaryDirectory(prefix="beetle-bt-") as d:
        Path(d, "payload.json").write_text(text, encoding="utf-8")
        return _call(lambda a: runner(a, cwd=d), [*args, flag, "@payload.json"], what)


def _call(runner, args, what):
    code, o, e = runner(args)
    try:
        d = json.loads(o) if (o or "").strip() else {}
    except json.JSONDecodeError:
        d = {}
    if code != 0 or d.get("ok") is False or not d:
        err = d.get("error") or {}
        msg = err.get("message") if isinstance(err, dict) else None
        raise IssueError(f"{what}失败：{msg or (e or o or '').strip()[:300] or f'退出码 {code}'}", EXIT_API)
    return d.get("data") or {}


# ───────────────────────── 报告 ─────────────────────────

def sections(body):
    """报告正文 → {段名: 内容}。段落写法：`**复现步骤**` 换行接内容，或 `**数据依据**：一句话`；
    项目自定义的四段式写法用 `【操作步骤】` 这种标题，同样认。"""
    out, cur, buf = {}, None, []
    head = re.compile(r"^(?:\*\*(.+?)\*\*|【(.+?)】)\s*[：:]?\s*(.*)$")
    for line in body.splitlines():
        m = head.match(line.strip())
        if m:
            if cur:
                out[cur] = "\n".join(buf).strip()
            cur, buf = (m.group(1) or m.group(2)).strip(), ([m.group(3)] if m.group(3) else [])
        elif cur:
            buf.append(line)
    if cur:
        out[cur] = "\n".join(buf).strip()
    return out


def report_values(title, body):
    secs = sections(body)
    vals = {"report.title": title, "report.body": body}
    for name, text in secs.items():
        key = SECTION_ALIASES.get(name)
        if key and text:
            vals[f"report.{key}"] = text.replace("**", "")
    vals.setdefault("report.conclusion", title)
    if "report.locations" not in vals:
        locs = list(dict.fromkeys(LOC_RE.findall(body)))
        if locs:
            vals["report.locations"] = "\n".join(locs)
    return vals


# ───────────────────────── 触发消息 ─────────────────────────

def clean_question(content):
    t = re.sub(r"!\[[^\]]*\]\([^)]*\)", "[图片]", content or "")
    return t.strip()


def message_values(runner, message_id, notes):
    """提问人（open_id + 姓名）、提问时间、问题原文、消息链接。取不到时记一条注意，不中断。"""
    if not message_id:
        return {}
    try:
        d = _call(runner, ["im", "+messages-mget", "--as", "user", "--message-ids", message_id], "读取提问消息")
        m = (d.get("messages") or [{}])[0]
    except IssueError as e:
        notes.append(f"提问人 / 提问时间这几列没写：{e}")
        return {}
    sender = m.get("sender") or {}
    vals = {}
    if sender.get("id"):
        vals["msg.asker"] = {"open_id": sender["id"], "name": sender.get("name") or ""}
    if m.get("create_time"):
        vals["msg.asked_at"] = str(m["create_time"])
    if m.get("content"):
        vals["msg.question"] = clean_question(m["content"])
    if m.get("message_app_link"):
        vals["msg.link"] = m["message_app_link"]
    return vals


# ───────────────────────── 单元格 ─────────────────────────

def _split(v):
    if isinstance(v, (list, tuple)):
        return [str(x).strip() for x in v if str(x).strip()]
    return [x.strip() for x in re.split(r"[、,，;；/]", str(v)) if x.strip()]


def _truthy(v):
    return str(v).strip().lower() in ("true", "1", "yes", "y", "是", "对", "✓")


def cell(col, value):
    """把来源值转成 lark-cli 要的 CellValue；转不了返回 (None, 原因)。"""
    t = col.get("field_type") or "text"
    multiple = bool(col.get("multiple"))
    if value is None or value == "" or value == []:
        return None, None
    if t == "user":
        users = value if isinstance(value, list) else [value]
        ids = [{"id": u["open_id"]} for u in users if isinstance(u, dict) and u.get("open_id")]
        if not ids:
            return None, "没有可写的人员"
        return (ids if multiple else ids[:1]), None
    if t == "select":
        names = _split(value)
        opts = col.get("options") or []
        if opts:
            bad = [n for n in names if n not in opts]
            names = [n for n in names if n in opts]
            if bad and not names:
                return None, f"「{'、'.join(bad)}」不在可选项（{'/'.join(opts)}）里"
        return (names if multiple else names[:1]), None
    if t in NUMBER:
        try:
            return float(value), None
        except (TypeError, ValueError):
            return None, f"「{value}」不是数字"
    if t == "checkbox":
        return (value if isinstance(value, bool) else _truthy(value)), None
    if t == "datetime":
        s = str(value).strip()
        if re.match(r"^\d{4}-\d{2}-\d{2}( \d{2}:\d{2})?", s):
            return s[:16], None
        return None, f"「{s}」不是日期"
    if isinstance(value, dict):  # 人员写进文本列：写姓名
        value = value.get("name") or ""
    if isinstance(value, list):
        value = "、".join(v.get("name", "") if isinstance(v, dict) else str(v) for v in value)
    s = str(value)
    return (s if len(s) <= TEXT_MAX else s[:TEXT_MAX] + "\n……（过长已截断）"), None


def ai_value(col, raw, notes):
    """机器人传来的值：人员列按姓名换成候选人的 open_id。"""
    if (col.get("field_type") or "") == "user":
        users = col.get("users") or []
        picked, missing = [], []
        for n in _split(raw):
            u = next((u for u in users if u.get("name") == n.lstrip("@")), None)
            (picked.append(u) if u else missing.append(n))
        if missing:
            notes.append(f"「{col.get('field_name')}」的 {'、'.join(missing)} 不在候选人里，没写")
        return picked
    return raw


def fixed_value(col):
    if (col.get("field_type") or "") == "user":
        return col.get("users") or []
    return col.get("value")



MEEGLE_FIELD = "meegle.field:"


def source_label(src):
    if src.startswith(MEEGLE_FIELD):
        return f"同飞书项目工单：{src[len(MEEGLE_FIELD):]}"
    return SOURCES.get(src, (src,))[0]


def meegle_options(meegle_cfg, name):
    """工单配置里某个字段的选项名：AI 判断字段的可选项；固定字段就是它固定的那个值。"""
    for f in (meegle_cfg or {}).get("ai_fields") or []:
        if name in (f.get("field_name"), f.get("field_key")):
            return [o.get("name") for o in f.get("options") or [] if o.get("name")]
    for f in (meegle_cfg or {}).get("fields") or []:
        if name in (f.get("field_name"), f.get("field_key")):
            return [f.get("label") or str(f.get("value") or "")]
    return []


def find_user(runner, name, notes, col):
    """姓名 → lark-cli 应用下的 open_id（写人员列用）。同名取第一个完全对上的。"""
    try:
        d = _call(runner, ["contact", "+search-user", "--as", "user", "--query", name, "--page-size", "10"], "按姓名找人")
    except IssueError as e:
        notes.append(f"「{col}」没写：{e}")
        return None
    clean = lambda s: (s or "").replace("<h>", "").replace("</h>", "")  # noqa: E731
    for u in d.get("users") or []:
        if clean(u.get("localized_name") or u.get("name")) == name and u.get("open_id"):
            return {"open_id": u["open_id"], "name": name}
    notes.append(f"「{col}」没写：通讯录里没找到「{name}」")
    return None


def meegle_values(cfg, rt, runner, notes):
    cols = [c for c in cfg.get("columns") or [] if (c.get("source") or "").startswith("meegle.")]
    if not cols:
        return {}
    sh = read_run_share(rt, "meegle")
    if not sh:
        notes.append(f"这次没有建 / 追加飞书项目工单，「{'、'.join(c.get('field_name') for c in cols)}」没写")
        return {}
    vals = {f"{MEEGLE_FIELD}{k}": v for k, v in (sh.get("fields") or {}).items() if v not in (None, "")}
    vals["meegle.url"] = sh.get("url") or ""
    vals["meegle.title"] = sh.get("title") or ""
    who = sh.get("assignee") or ""
    if who:
        user_col = next((c for c in cols if c.get("source") == "meegle.assignee" and c.get("field_type") == "user"), None)
        vals["meegle.assignee"] = (find_user(runner, who, notes, user_col.get("field_name")) if user_col else None) or who
    missing = [c.get("field_name") for c in cols if c.get("source") not in vals]
    if missing:
        notes.append(f"飞书项目工单这次没有填「{'、'.join(missing)}」对应的值，这几列没写")
    return vals

# ───────────────────────── 表格：第一次写时自动新建，之后补列 ─────────────────────────

LOCK_STALE = 120
CREATE_FIELDS = 10  # 建表时一次带的列数上限（实测一次带 22 列会报 800004014），其余建好后再补


def index_path(rt, project):
    """建好的表格记在 <bitable_index_dir>/<项目名 UTF-8 十六进制>.json（客户端 bitable.rs 读同一个文件）。"""
    root = rt.get("bitable_index_dir")
    if not root:
        raise IssueError("运行时配置里没有 bitable_index_dir：请把客户端升级到最新版", EXIT_USAGE)
    return Path(root) / f"{project.encode('utf-8').hex()}.json"


@contextmanager
def _lock(path):
    lock = path.with_suffix(".lock")
    lock.parent.mkdir(parents=True, exist_ok=True)
    for _ in range(300):
        try:
            fd = os.open(str(lock), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
            os.close(fd)
            break
        except FileExistsError:
            try:
                if time.time() - lock.stat().st_mtime > LOCK_STALE:
                    lock.unlink()
                    continue
            except OSError:
                pass
            time.sleep(0.2)
    else:
        raise IssueError("等别的运行建表格等太久了，稍后再试", EXIT_API)
    try:
        yield
    finally:
        try:
            lock.unlink()
        except OSError:
            pass


def ordered_columns(cfg):
    """建表时的列顺序：「标题」列（或第一个文本列）放最前面当主列。"""
    cols = [c for c in cfg.get("columns") or [] if (c.get("field_name") or "").strip()]
    main_col = next((c for c in cols if c.get("source") == "report.title"), None) or next((c for c in cols if (c.get("field_type") or "text") == "text"), None)
    if not main_col:
        raise IssueError("字段里至少要有一个文本列（一般是「问题标题」）当表格的主列", EXIT_USAGE)
    return [main_col] + [c for c in cols if c is not main_col]


def effective(col, meegle_cfg):
    """「同飞书项目工单」的单选列：选项换成工单配置里的；工单那边没有固定选项（如关联版本）的按文本列处理。建列和写值都用它。"""
    src = col.get("source") or ""
    if src.startswith(MEEGLE_FIELD) and (col.get("field_type") or "") == "select":
        opts = meegle_options(meegle_cfg, src[len(MEEGLE_FIELD):])
        return {**col, "options": opts} if opts else {**col, "field_type": "text", "multiple": False}
    return col


def field_schema(col, meegle_cfg=None):
    """一列 → lark-cli 建列 JSON。"""
    col = effective(col, meegle_cfg)
    name = col["field_name"].strip()
    t = col.get("field_type") or "text"
    f = {"name": name, "type": t}
    if t == "datetime":
        f["style"] = {"format": "yyyy/MM/dd HH:mm"}
    elif t == "user":
        f["multiple"] = bool(col.get("multiple"))
    elif t == "select":
        opts = [o.strip() for o in col.get("options") or [] if o.strip()]
        if not opts:
            raise IssueError(f"单选 / 多选列「{name}」还没有选项：请到客户端「项目」页补上", EXIT_USAGE)
        f["multiple"] = bool(col.get("multiple"))
        f["options"] = [{"name": o} for o in opts]
    elif t not in ("text", "number", "checkbox"):
        raise IssueError(f"不支持建「{t}」类型的列（{name}）", EXIT_USAGE)
    return f


def ensure_table(cfg, project, rt, runner, notes, now, meegle_cfg=None):
    """返回 {base_token, table_id, url, name}：没建过就新建（按配置的字段建列），建过就把配置里新加的列补上。"""
    path = index_path(rt, project)
    with _lock(path):
        tb = None
        if path.exists():
            try:
                tb = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError):
                tb = None
        cols = ordered_columns(cfg)
        created = False
        if not tb or not tb.get("base_token") or not tb.get("table_id"):
            name = (cfg.get("table_name") or "").strip() or f"{project} 问题记录"
            d = _json_call(runner, ["base", "+base-create", "--as", "user", "--name", name, "--time-zone", "Asia/Shanghai", "--table-name", "问题记录"],
                           "--fields", [field_schema(c, meegle_cfg) for c in cols[:CREATE_FIELDS]], "新建多维表格")
            base = d.get("base") or {}
            table = d.get("table") or {}
            if not base.get("base_token") or not table.get("id"):
                raise IssueError("新建多维表格后没拿到表格 / 数据表 id", EXIT_API)
            tb = {"base_token": base["base_token"], "table_id": table["id"], "url": base.get("url") or "", "name": name,
                  "created_at": f"{now:%Y-%m-%d %H:%M}"}
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(tb, ensure_ascii=False, indent=1), encoding="utf-8")
            notes.append(f"第一次记录，在你的「我的空间」新建了多维表格「{name}」：{tb['url']}")
            created = True
            if len(cols) <= CREATE_FIELDS:
                return tb
    d = _call(runner, ["base", "+field-list", "--as", "user", "--base-token", tb["base_token"], "--table-id", tb["table_id"]], "读多维表格的列")
    have = {f.get("name") for f in d.get("fields") or []}
    missing = [c for c in cols if c["field_name"].strip() not in have]
    if missing:
        _json_call(runner, ["base", "+field-create", "--as", "user", "--base-token", tb["base_token"], "--table-id", tb["table_id"]],
                   "--json", [field_schema(c, meegle_cfg) for c in missing], "给多维表格补列")
        if not created:
            notes.append(f"按项目配置给表格补了列：{'、'.join(c['field_name'] for c in missing)}")
    return tb


# ───────────────────────── 主流程 ─────────────────────────

def build_values(cfg, project, rt, title, body, given, links, runner, notes, now):
    vals = report_values(title, body)
    vals["run.group"] = rt.get("group_name") or ""
    vals["run.project"] = project
    vals["run.recorded_at"] = f"{now:%Y-%m-%d %H:%M}"
    vals["dedup.count"] = 1
    vals["dedup.first_seen"] = vals["dedup.last_seen"] = f"{now:%Y-%m-%d %H:%M}"
    if links:
        vals["run.links"] = "\n".join(f"{k}：{v}" if k else v for k, v in links)
    if any((c.get("source") or "").startswith("msg.") for c in cfg.get("columns") or []):
        vals.update(message_values(runner, rt.get("trigger_message_id"), notes))
    vals.update(meegle_values(cfg, rt, runner, notes))
    return vals


def row_for(cfg, vals, given, notes, meegle_cfg=None):
    row = {}
    used = set()
    for col in cfg.get("columns") or []:
        col = effective(col, meegle_cfg)
        src = (col.get("source") or "").strip()
        name = (col.get("field_name") or "").strip()
        if not src or not name:
            continue
        if src == "ai":
            if name not in given:
                continue
            used.add(name)
            value = ai_value(col, given[name], notes)
        elif src == "fixed":
            value = fixed_value(col)
        else:
            value = vals.get(src)
        # 同飞书项目工单的值以工单为准，不按表格选项拦（表格会自动加新选项）
        v, why = cell({**col, "options": []} if src.startswith("meegle.") else col, value)
        if why:
            notes.append(f"「{name}」没写：{why}")
        if v is not None:
            row[name] = v
    unknown = [k for k in given if k not in used]
    if unknown:
        ai_cols = [c.get("field_name") for c in cfg.get("columns") or [] if c.get("source") == "ai"]
        notes.append(f"--field 里的 {'、'.join(unknown)} 不是要判断的列（要判断的：{'、'.join(ai_cols) or '无'}），已忽略")
    return row


SEARCH_KEYWORD_MAX = 50


def find_same(cfg, tb, title, runner):
    """查重：标题列里完全同名的记录 → (record_id, 当前出现次数)。"""
    tcol = next((c for c in cfg.get("columns") or [] if c.get("source") == "report.title"), None)
    if not tcol:
        return None
    ccol = next((c for c in cfg.get("columns") or [] if c.get("source") == "dedup.count"), None)
    # 搜索接口的关键词最多 50 个字（超了报 800010701），长标题只拿前 50 个字搜，下面再按全文精确比对
    keyword = title.strip()[:SEARCH_KEYWORD_MAX]
    args = ["base", "+record-search", "--as", "user", "--base-token", tb["base_token"], "--table-id", tb["table_id"],
            "--keyword", keyword,"--search-field", tcol["field_name"], "--field-id", tcol["field_name"], "--limit", "20", "--format", "json"]
    if ccol:
        args += ["--field-id", ccol["field_name"]]
    d = _call(runner, args, "查同名记录")
    for rid, row in zip(d.get("record_id_list") or [], d.get("data") or []):
        cell0 = row[0] if row else None
        text = cell0 if isinstance(cell0, str) else "".join(x.get("text", "") for x in cell0 or [] if isinstance(x, dict))
        if text.strip() == title.strip():
            n = row[1] if ccol and len(row) > 1 and isinstance(row[1], (int, float)) else 0
            return rid, int(n or 0)
    return None


def share_link(tb, rid, runner):
    try:
        d = _call(runner, ["base", "+record-share-link-create", "--as", "user", "--base-token", tb["base_token"],
                           "--table-id", tb["table_id"], "--record-id", rid], "生成记录链接")
        return (d.get("record_share_links") or {}).get(rid)
    except IssueError:
        return None


def upsert(tb, row, runner, rid=None):
    args = ["base", "+record-upsert", "--as", "user", "--base-token", tb["base_token"], "--table-id", tb["table_id"]]
    if rid:
        args += ["--record-id", rid]
    d = _json_call(runner, args, "--json", row, "写多维表格")
    ids = ((d.get("record") or {}).get("record_id_list")) or []
    return rid or (ids[0] if ids else None)


def describe_plan(project, cfg, tb=None):
    where = f"「{tb.get('name')}」{tb.get('url') or ''}" if tb else f"「{(cfg.get('table_name') or '').strip() or project + ' 问题记录'}」（还没建，第一次记录时自动新建）"
    lines = [f"项目 {project} 写飞书多维表格{where}，各列来源："]
    for c in cfg.get("columns") or []:
        src = c.get("source") or ""
        if not src:
            continue
        label = source_label(src)
        extra = ""
        if src == "ai":
            if c.get("options"):
                extra = f"，可选：{'/'.join(c['options'])}{'（可多选，用、隔开）' if c.get('multiple') else ''}"
            elif c.get("users"):
                extra = f"，候选人：{'、'.join(u.get('name', '') for u in c['users'])}"
            if c.get("hint"):
                extra += f"，说明：{c['hint']}"
            extra += f"  → 用 --field {c.get('field_name')}=<值> 传"
        elif src == "fixed":
            v = "、".join(u.get("name", "") for u in c.get("users") or []) or c.get("value") or ""
            extra = f"：{v}"
        lines.append(f"- {c.get('field_name')}：{label}{extra}")
    if any((c.get("source") or "").startswith("meegle.") for c in cfg.get("columns") or []):
        lines.append("「同飞书项目工单」的列取这次飞书项目工单实际填的值，不用传；要先建飞书项目工单再写表。")
    if cfg.get("dedup"):
        lines.append("开了查重：标题列已有同名记录时只更新出现次数 / 最近出现时间，不新增。")
    return "\n".join(lines)


def parse_kv(items, what):
    out = []
    for it in items or []:
        if "=" not in it:
            raise IssueError(f"{what} 要写成 名称=值：{it}", EXIT_USAGE)
        k, v = it.split("=", 1)
        out.append((k.strip(), v.strip()))
    return out


def main(argv=None, *, load_runtime, runner=None, out=None, err=None, now=None):
    out = out or sys.stdout
    err = err or sys.stderr
    runner = runner or _default_runner
    ap = argparse.ArgumentParser(description="把 bug 分析写进飞书多维表格（一行）")
    ap.add_argument("--project", required=True, help="项目名（客户端里登记的）")
    ap.add_argument("--file", help="报告 markdown，第一行 '## <标题>'")
    ap.add_argument("--field", action="append", default=[], help="AI 判断的列：列名=值（多个值用、隔开）")
    ap.add_argument("--link", action="append", default=[], help="别的记录方式产生的链接：名称=链接，如 飞书项目=https://...")
    ap.add_argument("--plan", action="store_true", help="只看各列来源和要传的 --field，不写")
    a = ap.parse_args(argv)
    notes = []
    now = now or datetime.now()
    try:
        rt = load_runtime()
        projects = rt.get("projects") or {}
        project = projects.get(a.project)
        if project is None:
            raise IssueError(f"未登记的项目：{a.project}（可用：{'、'.join(projects) or '无'}）", EXIT_USAGE)
        cfg = project.get("bitable") or {}
        if not cfg.get("columns"):
            raise IssueError("这个项目还没配置多维表格要记录的字段：请到客户端「项目」页配置", EXIT_USAGE)
        if a.plan:
            path = index_path(rt, a.project)
            tb = json.loads(path.read_text(encoding="utf-8")) if path.exists() else None
            print(describe_plan(a.project, cfg, tb), file=out)
            return EXIT_OK
        if not a.file:
            raise IssueError("缺少 --file <报告 markdown>", EXIT_USAGE)
        try:
            text = Path(a.file).read_text(encoding="utf-8")
        except OSError as e:
            raise IssueError(f"读不了报告文件 {a.file}：{e.strerror or e}", EXIT_USAGE)
        title, body = parse_report(text)
        given = dict(parse_kv(a.field, "--field"))
        links = parse_kv(a.link, "--link")
        tb = ensure_table(cfg, a.project, rt, runner, notes, now, project.get("meegle"))
        same = find_same(cfg, tb, title, runner) if cfg.get("dedup") else None
        if same:
            rid, n = same
            stats = {}
            for c in cfg.get("columns") or []:
                if c.get("source") == "dedup.count":
                    stats[c["field_name"]] = n + 1
                elif c.get("source") == "dedup.last_seen":
                    v, _ = cell(c, f"{now:%Y-%m-%d %H:%M}")
                    stats[c["field_name"]] = v
            if stats:
                upsert(tb, stats, runner, rid)
            url = share_link(tb, rid, runner)
            result = f"已更新飞书多维表格里的同名记录（第 {n + 1} 次出现）：{url or rid}" if stats else f"飞书多维表格里已有同名记录：{url or rid}"
        else:
            vals = build_values(cfg, a.project, rt, title, body, given, links, runner, notes, now)
            row = row_for(cfg, vals, given, notes, project.get("meegle"))
            if not row:
                raise IssueError("没有一列能写：请到客户端「项目」页给多维表格的字段选写什么", EXIT_USAGE)
            rid = upsert(tb, row, runner)
            url = share_link(tb, rid, runner) if rid else None
            result = f"已写入飞书多维表格：{url or rid or '（没有返回记录 id）'}"
    except IssueError as e:
        print(f"[失败] {e}", file=err)
        return e.code
    except Exception as e:
        print(f"[失败] {type(e).__name__}: {e}", file=err)
        return EXIT_API
    for n in notes:
        print(f"[注意] {n}", file=out)
    print(result, file=out)
    return EXIT_OK
