"""建飞书项目工单的公共逻辑：调用飞书项目 CLI（meegle），只用标准库。入口是 issue-record/scripts/create_work_item.py。

- 空间、工单类型、固定带上的字段（必填下拉等）、默认处理人和角色，都来自运行时配置里项目的 `meegle` 段
  （客户端项目页登录 meegle 后从 CLI 拉出来让用户选的），这里不猜。
- 名称取报告标题，描述取报告正文；人员类必填字段（如「报告人」）填当前登录的飞书项目用户。
- 配置里 `ai_fields` 的字段（优先级、涉及端等）由机器人按问题判断，用 `--field 字段名=选项名` 传进来，这里换成选项 id；
  没传的用空间默认值兜底，连默认值也没有就报错（退出码 2），错误信息里列出可选项。
- 关联工作项类字段（如「工单发现版本」关联「工单缺陷版本号」工作项）：值是那个工作项的 id。建单时现查可选工作项，
  按机器人传的名称换成 id；没传或对不上就填最新的（按名称里的版本号），在输出和工单描述里注明请人工核对。
- 处理人：机器人按项目的分派规则从候选处理人里选，用 `--assignee 姓名` 传进来；没传、或不在候选名单里，派给默认处理人
  （不在名单时输出里注明「已改派给默认处理人」）。
- 去重：同空间同类型里已有同名工单就追加评论（正文 + 「再次复现」时间），否则新建。
- Windows 上 `meegle` 是 npm 的 .cmd 壳，中文和 JSON 参数经它转发不可靠，直接 `node <包>/bin/meegle.js` 调用。

退出码：0 成功；2 参数 / 配置 / 报告格式不对；3 没装或没登录飞书项目 CLI；4 接口或网络失败。
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import datetime
from pathlib import Path

from bp_issue import parse_report, IssueError, EXIT_OK, EXIT_USAGE, EXIT_API

EXIT_NO_AUTH = 3
TIMEOUT = 60
DEFAULT_HOST = "project.feishu.cn"
USER_TYPES = ("user", "multi_user")
RELATED_LIMIT = 200


class MeegleError(IssueError):
    pass


def meegle_cmd():
    """返回调用前缀：Windows 上 [node, meegle.js]，其它平台 [meegle]；没装返回 None。"""
    bin_ = shutil.which("meegle")
    if not bin_:
        return None
    script = Path(bin_).parent / "node_modules" / "@lark-project" / "meegle" / "bin" / "meegle.js"
    if os.name == "nt" and script.is_file():
        return [shutil.which("node") or "node", str(script)]
    return [bin_]


def _parse(out):
    i = min([x for x in (out.find("{"), out.find("[")) if x >= 0], default=-1)
    if i < 0:
        return None
    try:
        return json.loads(out[i:])
    except json.JSONDecodeError:
        return None


def _error_line(text):
    """CLI 失败时的输出压成一行：能解析出 JSON 报错就只留原因和 logid，免得多行 JSON 被 `tail` 之类截掉原因。"""
    d = _parse(text)
    e = (d or {}).get("error") if isinstance(d, dict) else None
    if isinstance(e, dict) and (e.get("message") or e.get("code")):
        logid = ((d.get("meta") or {}).get("logid")) or ""
        return f"{e.get('message') or e.get('code')}" + (f"（logid {logid}）" if logid else "")
    return " ".join(text.split())[:300]


def _looks_unauthed(text):
    t = text.lower()
    return any(k in t for k in ("not logged", "unauthenticated", "auth login", "token expired"))


def run_cli(args):
    """执行 meegle 子命令，返回解析后的 JSON。"""
    base = meegle_cmd()
    if not base:
        raise MeegleError("没有安装飞书项目 CLI（meegle）：请在客户端「环境检测」里安装并登录", EXIT_NO_AUTH)
    try:
        p = subprocess.run([*base, *args], capture_output=True, timeout=TIMEOUT)
    except subprocess.TimeoutExpired:
        raise MeegleError(f"飞书项目 CLI 超过 {TIMEOUT} 秒没有返回", EXIT_API)
    out = (p.stdout or b"").decode("utf-8", "replace")
    err = (p.stderr or b"").decode("utf-8", "replace")
    if p.returncode != 0:
        msg = _error_line(err.strip() or out.strip())
        if _looks_unauthed(msg):
            raise MeegleError("飞书项目 CLI 未登录或登录已过期：请在客户端「环境检测」里点「去登录」", EXIT_NO_AUTH)
        raise MeegleError(f"飞书项目 CLI 执行失败：{msg or f'退出码 {p.returncode}'}", EXIT_API)
    d = _parse(out)
    if d is None:
        raise MeegleError(f"飞书项目 CLI 返回的不是 JSON：{out.strip()[:200]}", EXIT_API)
    return d


def _items(d, *keys):
    if isinstance(d, list):
        return d
    for k in keys:
        v = (d or {}).get(k)
        if isinstance(v, list):
            return v
    return []


class Client:
    """对 meegle 子命令的薄封装；`run` 可注入（单测用假的）。"""

    def __init__(self, run=run_cli):
        self.run = run

    def host(self):
        try:
            d = self.run(["auth", "status"])
        except MeegleError as e:
            if e.code == EXIT_NO_AUTH:
                raise
            return DEFAULT_HOST
        if not d.get("authenticated"):
            raise MeegleError("飞书项目 CLI 未登录或登录已过期：请在客户端「环境检测」里点「去登录」", EXIT_NO_AUTH)
        return d.get("host") or DEFAULT_HOST

    def me(self):
        d = self.run(["user", "me"])
        key = d.get("user_key")
        if not key:
            raise MeegleError("取不到当前飞书项目用户（user me 没有 user_key）", EXIT_API)
        return str(key)

    def required_fields(self, pk, wt):
        d = self.run(["workitem", "meta-create-fields", "--project-key", pk, "--work-item-type", wt])
        return _items(d, "FieldConfList", "list")

    def role_ids(self, pk, wt):
        d = self.run(["workitem", "meta-roles", "--project-key", pk, "--work-item-type", wt])
        return [r.get("role_id") for r in _items(d, "list") if r.get("role_id")]

    def find_same_name(self, pk, wt, title):
        """同名工单的 id；标题里有引号 / 反斜杠时不查（MQL 转义规则不明，宁可新建）。"""
        if any(c in title for c in "'`\\"):
            return None
        mql = f"SELECT `工作项id`, `名称` FROM `{pk}`.`{wt}` WHERE `名称` = '{title}' LIMIT 5"
        try:
            d = self.run(["workitem", "query", "--project-key", pk, "--mql", mql])
        except MeegleError as e:
            if e.code == EXIT_NO_AUTH:
                raise
            return None  # 查不了就当没有，直接建
        for rows in (d.get("data") or {}).values():
            for row in rows or []:
                for f in row.get("moql_field_list") or []:
                    if f.get("key") == "work_item_id":
                        v = (f.get("value") or {}).get("long_value")
                        if v:
                            return str(v)
        return None

    def related_candidates(self, pk, wt, field_key):
        """关联工作项字段（如「工单发现版本」）当前能选的工作项：[{"id": 工作项 id, "name": 名称}]。
        先从字段配置取关联的空间 + 类型，再用 MQL 查这些工作项；每次建单现查，新建的版本马上能用。"""
        d = self.run(["workitem", "meta-fields", "--project-key", pk, "--work-item-type", wt])
        meta = next((f for f in _items(d, "list", "fields") if f.get("field_key") == field_key), None)
        out = []
        for rel in (meta or {}).get("related_work_item_info") or []:
            rpk, rwt = rel.get("project_key") or pk, rel.get("work_item_type")
            if not rwt:
                continue
            # 带上状态：已结束 / 已关闭的版本飞书界面里选不到，这里也排除（见 _closed）；没有状态字段的类型退回只查名称
            try:
                q = self.run(["workitem", "query", "--project-key", rpk, "--mql",
                              f"SELECT `工作项id`, `名称`, `状态` FROM `{rpk}`.`{rwt}` LIMIT {RELATED_LIMIT}"])
            except MeegleError:
                q = self.run(["workitem", "query", "--project-key", rpk, "--mql",
                              f"SELECT `工作项id`, `名称` FROM `{rpk}`.`{rwt}` LIMIT {RELATED_LIMIT}"])
            items = []
            for rows in (q.get("data") or {}).values():
                for row in rows or []:
                    item = {}
                    for f in row.get("moql_field_list") or []:
                        v = f.get("value") or {}
                        if f.get("key") == "work_item_id" and v.get("long_value"):
                            item["id"] = int(v["long_value"])
                        elif f.get("key") == "name" and v.get("string_value"):
                            item["name"] = v["string_value"]
                        elif f.get("key") == "work_item_status":
                            item["closed"] = any(_closed(x) for x in v.get("key_label_value_list") or [])
                    if item.get("id") and item.get("name"):
                        items.append(item)
            open_items = [i for i in items if not i.get("closed")]
            out.extend({"id": i["id"], "name": i["name"]} for i in (open_items or items))
        return out

    def create(self, pk, wt, fields):
        params = json.dumps({"fields": fields}, ensure_ascii=False)
        d = self.run(["workitem", "create", "--project-key", pk, "--work-item-type", wt, "--params", params])
        wid = d.get("work_item_id") or (d.get("data") or {}).get("work_item_id") or d.get("id")
        if not wid:
            raise MeegleError(f"建单没有返回工单 id：{json.dumps(d, ensure_ascii=False)[:300]}", EXIT_API)
        return str(wid)

    def comment(self, pk, wid, content):
        self.run(["comment", "add", "--project-key", pk, "--work-item-id", wid, "--content", content])


_CLOSED_KEYS = {"finished", "closed", "done", "terminated", "archived"}
_CLOSED_LABELS = {"已结束", "已关闭", "已完成", "已终止", "已归档"}


def _closed(status):
    """关联工作项（版本）的状态是否已结束：飞书界面下拉里不列这些，建单也不该选。"""
    return str(status.get("key") or "").strip().lower() in _CLOSED_KEYS or str(status.get("label") or "").strip() in _CLOSED_LABELS


def parse_field_args(items):
    """`--field 名称=值` 列表 → {名称: 值}。"""
    out = {}
    for it in items or []:
        k, sep, v = it.partition("=")
        if not sep or not k.strip() or not v.strip():
            raise MeegleError(f"--field 格式应为 字段名=选项名：{it}", EXIT_USAGE)
        out[k.strip()] = v.strip()
    return out


def _is_multi(ty):
    return (ty or "").startswith("multi") and ty != "multi_text"


def is_related(ty):
    """关联工作项类字段（work_item_related_select / workitem_related_multi_select 等）：值是另一个工作项的 id，不是下拉选项。"""
    t = (ty or "").lower()
    return "related" in t and ("work_item" in t or "workitem" in t)


def _norm_name(s):
    s = (s or "").strip().lower()
    return s[1:].strip() if s.startswith("v") and s[1:2].isdigit() else s


def _version_key(item):
    """按名称里的数字排（2.4.10 > 2.4.9），数字一样再按工作项 id。"""
    return [int(x) for x in re.findall(r"\d+", item["name"])], item["id"]


def match_related(cands, raw):
    """按名称找关联工作项：忽略大小写、前缀 v、首尾空格；也接受直接给工作项 id。"""
    if raw is None:
        return None
    w = _norm_name(str(raw))
    return next((c for c in cands if _norm_name(c["name"]) == w or str(c["id"]) == w), None)


def _pick(f):
    """关联工作项字段的自动选法：min = 最小版本（线上版本），max = 最新版本，空 = AI 判断。"""
    p = (f.get("pick") or "").strip()
    return p if p in ("min", "max") else ""


def resolve_related_fields(client, cfg, given, notes, labels=None):
    """关联工作项字段：现查可选工作项，换成 id。
    配了自动选（pick=min / max）的直接按名称里的版本号取最小 / 最新，不看 AI 给的值；
    AI 判断的按名称匹配，没给值或对不上时填最新的一个，并记一条说明。选中的名称写进 labels（标题格式用）。"""
    values = {}
    labels = labels if labels is not None else {}
    pk, wt = cfg["project_key"], cfg.get("work_item_type") or "issue"
    for f in cfg.get("ai_fields") or []:
        if not is_related(f.get("field_type")):
            continue
        key, name = f.get("field_key"), f.get("field_name") or f.get("field_key")
        pick = _pick(f)
        raw = None if pick else given.get(name, given.get(key))
        if raw is None and not pick and f.get("optional"):
            continue  # 手动加的非必填字段：没给值就不填
        cands = client.related_candidates(pk, wt, key)
        if not cands:
            raise MeegleError(f"「{name}」要关联的工作项在飞书项目里一个都没有，请先在飞书项目里建好再建单", EXIT_USAGE)
        if pick == "min":
            hit = min(cands, key=_version_key)
        elif pick == "max":
            hit = max(cands, key=_version_key)
        else:
            hit = match_related(cands, raw)
            if not hit:
                hit = max(cands, key=_version_key)
                why = "没有给值" if raw is None else f"填的「{raw}」在飞书项目里没有"
                notes.append(f"「{name}」{why}，先填了最新的 {hit['name']}，请人工核对")
        values[key] = _related_value([hit["id"]], f.get("field_type"))
        labels[name] = hit["name"]
    return values


def _is_multi_related(ty):
    return "multi" in (ty or "").lower()


def _related_value(ids, ty):
    """关联工作项字段的值：接口要求 field_value 一律是字符串——单选传 id 字符串，多选传 id 数组的 JSON 字符串。"""
    return json.dumps([str(i) for i in ids]) if _is_multi_related(ty) else str(ids[0])


def _fixed_value(f):
    """固定值字段：关联工作项（界面里选了某个版本）统一整理成 `_related_value` 的格式。"""
    v = f["value"]
    if not is_related(f.get("field_type")):
        return v
    try:
        ids = json.loads(v) if str(v).startswith("[") else [v]
        ids = [int(x) for x in ids]
    except (ValueError, TypeError):
        return v
    return _related_value(ids, f.get("field_type"))


def resolve_ai_fields(cfg, given, labels=None):
    """AI 判断的字段：按字段名 / key 取机器人给的值，换成选项 id；没给的用默认值；都没有的列进错误。
    关联工作项类字段不在这里处理（要联网现查，见 `resolve_related_fields`）。"""
    values, problems = {}, []
    for f in cfg.get("ai_fields") or []:
        if is_related(f.get("field_type")):
            continue
        key, name = f.get("field_key"), f.get("field_name") or f.get("field_key")
        opts = f.get("options") or []
        raw = given.get(name, given.get(key))
        if raw is None:
            if f.get("optional"):
                continue  # 手动加的非必填字段：没给值就不填
            if f.get("fallback"):
                values[key] = json.dumps([f["fallback"]]) if _is_multi(f.get("field_type")) else f["fallback"]
                if labels is not None:
                    labels[name] = next((o["name"] for o in opts if str(o["id"]) == str(f["fallback"])), str(f["fallback"]))
            else:
                problems.append(f"{name} 没有给值（可选：{'/'.join(o['name'] for o in opts) or '任意文字'}）")
            continue
        if not opts:
            values[key] = raw
            if labels is not None:
                labels[name] = raw
            continue
        hit = next((o for o in opts if raw.lower() in (o["name"].lower(), str(o["id"]).lower())), None)
        if not hit:
            problems.append(f"{name}={raw} 不是可选项（可选：{'/'.join(o['name'] for o in opts)}）")
            continue
        values[key] = json.dumps([hit["id"]]) if _is_multi(f.get("field_type")) else hit["id"]
        if labels is not None:
            labels[name] = hit["name"]
    # 自动选的字段 AI 传了也不算错（不用它的值）
    unknown = [k for k in given if not any(k in (f.get("field_name"), f.get("field_key")) for f in cfg.get("ai_fields") or [])]
    if unknown:
        problems.append(f"这些字段不需要传：{'、'.join(unknown)}")
    if problems:
        raise MeegleError("--field 有问题：" + "；".join(problems), EXIT_USAGE)
    return values


def candidates(cfg):
    """候选处理人，默认处理人排第一，按 user_key 去重。"""
    out = []
    for u in [cfg.get("assignee")] + list(cfg.get("assignees") or []):
        if u and u.get("user_key") and not any(x["user_key"] == u["user_key"] for x in out):
            out.append(u)
    return out


def pick_assignee(cfg, wanted):
    """按 --assignee（姓名或 user_key）在候选里找；返回 (处理人 或 None, 说明 或 None)。"""
    cands = candidates(cfg)
    default = cfg.get("assignee") if (cfg.get("assignee") or {}).get("user_key") else None
    if not wanted:
        return default, None
    w = wanted.strip()
    hit = next((u for u in cands if w in (u.get("name"), u.get("user_key"))), None)
    if hit:
        return hit, None
    names = "、".join(u.get("name") or u["user_key"] for u in cands) or "无"
    if default:
        return default, f"指定的处理人「{w}」不在候选名单（{names}），已改派给默认处理人 {default.get('name')}"
    return None, f"指定的处理人「{w}」不在候选名单（{names}），没有默认处理人，未指派"


_LEADING_TAGS = re.compile(r"^(\s*【[^】]*】)+\s*")
_PLACEHOLDER = re.compile(r"\{([^{}]+)\}")


def format_title(cfg, title, labels):
    """按 `title_format` 生成工单标题：`{标题}` 换成报告标题，`{字段名}` 换成这张单实际填的值（选项名 / 关联工作项名称 / 固定字段的名称）。
    报告标题开头已经带的【…】前缀先去掉，免得重复；值为空的【】整段去掉。没配格式就原样返回。"""
    fmt = (cfg.get("title_format") or "").strip()
    if not fmt:
        return title
    plain = _LEADING_TAGS.sub("", title).strip() or title.strip()
    vals = {**{(f.get("field_name") or f.get("field_key")): (f.get("label") or str(f.get("value") or "")) for f in cfg.get("fields") or []}, **labels}
    out = _PLACEHOLDER.sub(lambda m: plain if m.group(1).strip() == "标题" else str(vals.get(m.group(1).strip(), "")), fmt)
    return re.sub(r"【\s*】", "", out).strip()


def build_fields(cfg, title, body, me_key, required, role_ids, given=None, assignee=None, related=None):
    """建单字段：名称 / 描述 + 配置里固定的字段 + AI 判断的字段（含已换成 id 的关联工作项字段 `related`）
    + 人员类必填填自己 + 处理人角色。缺配置的必填字段报错（退出码 2）。"""
    values = {"name": title, "description": body}
    for f in cfg.get("fields") or []:
        if f.get("field_key") and f.get("value") not in (None, ""):
            values[f["field_key"]] = _fixed_value(f)
    values.update(resolve_ai_fields(cfg, given or {}))
    values.update(related or {})
    missing = []
    for rf in required:
        key = rf.get("field_key")
        if not key or key in values:
            continue
        ty = rf.get("field_type_key") or ""
        if ty in USER_TYPES:
            values[key] = json.dumps([me_key]) if ty == "multi_user" else me_key
        else:
            missing.append(rf.get("field_name") or key)
    if missing:
        raise MeegleError(
            f"必填字段没有配置：{'、'.join(missing)}。请到客户端「项目」页重新打开这个项目的飞书项目工单配置，选好后保存",
            EXIT_USAGE,
        )
    owners = []
    assignee = (assignee or {}).get("user_key")
    role = (cfg.get("role") or {}).get("role_id")
    if assignee and role:
        owners.append({"role": role, "owners": [assignee]})
    if "reporter" in role_ids and role != "reporter":
        owners.append({"role": "reporter", "owners": [me_key]})
    fields = [{"field_key": k, "field_value": v} for k, v in values.items()]
    if owners:
        fields.append({"field_key": "role_owners", "field_value": json.dumps(owners)})
    return fields


def detail_url(host, cfg, wid):
    space = cfg.get("simple_name") or cfg["project_key"]
    return f"https://{host}/{space}/{cfg.get('work_item_type') or 'issue'}/detail/{wid}"


def record_work_item(client, cfg, title, body, now=None, given=None, wanted=None, notes=None):
    """同名工单存在 → 追加评论；否则新建。返回 ("created" | "commented", url)。
    配了标题格式时先定字段值（关联工作项要现查），再按格式生成标题，查同名也按最终标题查。"""
    pk, wt = cfg["project_key"], cfg.get("work_item_type") or "issue"
    host = client.host()
    labels = {}
    resolve_ai_fields(cfg, given or {}, labels)  # 先校验 --field，追加评论前也别放过写错的参数
    notes = notes if notes is not None else []
    rel_notes = []
    related = None
    if (cfg.get("title_format") or "").strip():
        related = resolve_related_fields(client, cfg, given or {}, rel_notes, labels)
        title = format_title(cfg, title, labels)
    existing = client.find_same_name(pk, wt, title)
    if existing:
        client.comment(pk, existing, f"{body}\n\n---\n再次复现：{(now or datetime.now()):%Y-%m-%d %H:%M}")
        return "commented", detail_url(host, cfg, existing)
    me_key = client.me()
    if related is None:
        related = resolve_related_fields(client, cfg, given or {}, rel_notes, labels)
    if rel_notes:
        notes.extend(rel_notes)
        body = body + "\n\n---\n" + "\n".join(f"注意：{n}" for n in rel_notes)
    who, note = pick_assignee(cfg, wanted)
    if note:
        notes.append(note)
    fields = build_fields(cfg, title, body, me_key, client.required_fields(pk, wt), client.role_ids(pk, wt), given, who, related)
    return "created", detail_url(host, cfg, client.create(pk, wt, fields))


def _plan_choices(f, related):
    if is_related(f.get("field_type")):
        names = (related or {}).get(f.get("field_key"))
        if names:
            return "/".join(names) + "（关联工作项，填名称；对不上时填最新的）"
        return "关联工作项名称，建单时现查换成 id，对不上时填最新的"
    return "/".join(o["name"] for o in f.get("options") or []) or "文字"


def _auto_pick_name(f, related):
    """--plan 里自动选的字段现在会选到哪个（related 里的名称按版本号从新到旧）。"""
    names = (related or {}).get(f.get("field_key")) or []
    if not names:
        return ""
    return names[-1] if _pick(f) == "min" else names[0]


def _plan_field(f, related):
    opt = "；选填，不确定就不传" if f.get("optional") else ""
    return f"--field {f.get('field_name') or f.get('field_key')}=<{_plan_choices(f, related)}{opt}>"


def plan_related(client, project):
    """--plan 时现查关联工作项字段的可选名称（按版本号从新到旧）；查不了就不列，不影响 --plan。"""
    cfg = project.get("meegle") or {}
    out = {}
    if not cfg.get("project_key"):
        return out
    for f in cfg.get("ai_fields") or []:
        if not is_related(f.get("field_type")):
            continue
        try:
            cands = client.related_candidates(cfg["project_key"], cfg.get("work_item_type") or "issue", f.get("field_key"))
        except MeegleError:
            continue
        out[f.get("field_key")] = [c["name"] for c in sorted(cands, key=_version_key, reverse=True)]
    return out


def describe_plan(name, project, related=None):
    rec = project.get("record") or {}
    cfg = project.get("meegle") or {}
    if not rec.get("meegle"):
        return f"项目 {name} 没有勾选「建飞书项目工单」"
    if not cfg.get("project_key"):
        return f"项目 {name} 勾选了「建飞书项目工单」，但还没选空间"
    cands = candidates(cfg)
    default = (cfg.get("assignee") or {}).get("name")
    who = "、".join((u.get("name") or u["user_key"]) + ("（默认）" if u.get("name") == default else "") for u in cands) or "不指定"
    role = (cfg.get("role") or {}).get("role_name") or "—"
    fields = "、".join(f"{f.get('field_name') or f.get('field_key')}={f.get('label') or f.get('value')}" for f in cfg.get("fields") or [])
    judge = "；".join(
        _plan_field(f, related) for f in cfg.get("ai_fields") or [] if not _pick(f))
    auto = "、".join(
        f"{f.get('field_name') or f.get('field_key')}（{'最小版本' if _pick(f) == 'min' else '最新版本'}"
        + (f"，当前 {_auto_pick_name(f, related)}" if _auto_pick_name(f, related) else "") + "）"
        for f in cfg.get("ai_fields") or [] if _pick(f))
    title_fmt = (cfg.get("title_format") or "").strip()
    return (f"项目 {name}：飞书项目空间 {cfg.get('space_name') or cfg['project_key']}，"
            f"类型 {cfg.get('work_item_type_name') or cfg.get('work_item_type') or 'issue'}，处理人 {who}（{role}）"
            + (f"，固定字段 {fields}" if fields else "")
            + (f"。建单时按问题判断并传：{judge}" if judge else "")
            + (f"。自动填、不用传：{auto}" if auto else "")
            + (f"。工单标题按「{title_fmt}」自动生成，报告的 ## 标题只写缺陷简要说明，不要自己加【】前缀" if title_fmt else "")
            + (f"。分派规则：{cfg['assign_rule'].strip()}（选好用 --assignee 姓名 传）" if (cfg.get("assign_rule") or "").strip() and len(cands) > 1 else "")
            + (f"。优先级规则：{cfg['priority_rule'].strip()}" if (cfg.get("priority_rule") or "").strip() else ""))


def main(argv=None, *, load_runtime, client=None, out=None, err=None, now=None):
    out = out or sys.stdout
    err = err or sys.stderr
    ap = argparse.ArgumentParser(description="把 bug 报告建成飞书项目工单；同名工单已存在就追加评论")
    ap.add_argument("--project", required=True, help="项目名（客户端里登记的）")
    ap.add_argument("--file", help="报告 markdown，第一行 '## <标题>'")
    ap.add_argument("--plan", action="store_true", help="只打印本项目的飞书项目工单配置，不建单")
    ap.add_argument("--field", action="append", default=[], help="AI 判断的字段，格式 字段名=选项名，可重复")
    ap.add_argument("--assignee", help="按分派规则选的处理人姓名（必须在候选名单里，否则派给默认处理人）")
    a = ap.parse_args(argv)
    try:
        rt = load_runtime()
        projects = rt.get("projects") or {}
        project = projects.get(a.project)
        if project is None:
            raise MeegleError(f"未登记的项目：{a.project}（可用：{'、'.join(projects) or '无'}）", EXIT_USAGE)
        if a.plan:
            related = {}
            if (project.get("record") or {}).get("meegle"):
                try:
                    related = plan_related(client or Client(), project)
                except MeegleError:
                    related = {}
            print(describe_plan(a.project, project, related), file=out)
            return EXIT_OK
        cfg = project.get("meegle") or {}
        if not cfg.get("project_key"):
            raise MeegleError("这个项目还没配置飞书项目空间：请到客户端「项目」页选好空间和工单类型", EXIT_USAGE)
        if not a.file:
            raise MeegleError("缺少 --file <报告 markdown>", EXIT_USAGE)
        try:
            text = Path(a.file).read_text(encoding="utf-8")
        except OSError as e:
            raise MeegleError(f"读不了报告文件 {a.file}：{e.strerror or e}", EXIT_USAGE)
        title, body = parse_report(text)
        given = parse_field_args(a.field)
        notes = []
        action, url = record_work_item(client or Client(), cfg, title, body, now=now, given=given, wanted=a.assignee, notes=notes)
    except IssueError as e:
        print(f"[失败] {e}", file=err)
        return e.code
    except Exception as e:
        print(f"[失败] {type(e).__name__}: {e}", file=err)
        return EXIT_API
    for n in notes:
        print(f"[注意] {n}", file=out)
    if action == "created":
        print(f"已创建飞书项目工单：{url}", file=out)
    else:
        print(f"已在飞书项目工单 {url} 追加评论", file=out)
    return EXIT_OK
