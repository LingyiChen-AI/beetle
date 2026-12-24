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
- 去重（见 `Ledger`）：本机存未关闭工单清单（只含本项目业务线 / 缺陷类型范围内的单，范围相同的项目共用一份）（运行时配置 `meegle_index_dir`），超过 4 小时才联网刷新一次。
  机器人建单前用 `--candidates` 看清单，判断是同一个 bug 就带 `--same-as <工单号>`；没带时按清单里的同名工单兜底。
  命中的老单子只现查这一张的状态：没关闭就追加评论（正文 + 「再次复现」时间），已关闭就新建一张并在描述里注明原单。
- 截图（`--image`）：富文本里的图片要先有工单 id 才能上传（resource-type 16，字段 description），所以新建时先建单、
  逐张上传拿 `file_url`、再把「原始截图」一节补进描述；追加评论时上传成评论图片（14）嵌进评论。上传失败只记注意，不影响建单。
- Windows 上 `meegle` 是 npm 的 .cmd 壳，中文和 JSON 参数经它转发不可靠，直接 `node <包>/bin/meegle.js` 调用。

退出码：0 成功；2 参数 / 配置 / 报告格式不对；3 没装或没登录飞书项目 CLI；4 接口或网络失败。
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

from bp_common import require_writable, write_run_share
from bp_issue import parse_report, IssueError, EXIT_OK, EXIT_USAGE, EXIT_API

EXIT_NO_AUTH = 3
TIMEOUT = 60
DEFAULT_HOST = "project.feishu.cn"
USER_TYPES = ("user", "multi_user")
RELATED_LIMIT = 200
PAGE_SIZE = 50  # MQL 每页最多 50 条（LIMIT 只能截断，不能超过 50），多的要带 session_id 翻页
OPEN_LIMIT = 500  # 刷新清单时最多拉多少张未完成的单
SYNC_SECONDS = 4 * 3600  # 清单超过这么久才联网刷新
CANDIDATE_LIMIT = 80  # --candidates 最多列多少条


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


def _exec(base, args):
    try:
        p = subprocess.run([*base, *args], capture_output=True, timeout=TIMEOUT)
    except subprocess.TimeoutExpired:
        raise MeegleError(f"飞书项目 CLI 超过 {TIMEOUT} 秒没有返回", EXIT_API)
    return p, (p.stdout or b"").decode("utf-8", "replace"), (p.stderr or b"").decode("utf-8", "replace")


def _unknown_command(text):
    return "unknown command" in text.lower()


def run_cli(args):
    """执行 meegle 子命令，返回解析后的 JSON。"""
    base = meegle_cmd()
    if not base:
        raise MeegleError("没有安装飞书项目 CLI（meegle）：请在客户端「环境检测」里安装并登录", EXIT_NO_AUTH)
    p, out, err = _exec(base, args)
    if p.returncode != 0 and _unknown_command(err + out) and args[:1] != ["auth"]:
        # 登录 token 过期时 meegle 只加载基础命令，workitem 等会报 unknown command 而不是「未登录」：
        # 先用 auth status 刷新登录，再强制重新拉命令列表重试一次
        _exec(base, ["auth", "status"])
        p, out, err = _exec(base, [*args, "--refresh"])
        if p.returncode != 0 and _unknown_command(err + out):
            raise MeegleError("飞书项目 CLI 登录已过期（命令列表加载不出来）：请在客户端「环境检测」里点「去登录」", EXIT_NO_AUTH)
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

    def _query_rows(self, pk, mql, max_rows=PAGE_SIZE):
        """跑 MQL，按需翻页，最多取 max_rows 行（moql_field_list 行）。
        第一页返回 session_id 和总数 list[0].count；后面的页只传 session_id + group_pagination_list，不再传 mql。"""
        d = self.run(["workitem", "query", "--project-key", pk, "--mql", mql])

        def rows_of(x):
            return [r for rs in (x.get("data") or {}).values() for r in rs or []]

        rows = rows_of(d)
        head = ((d.get("list") or [{}])[0]) or {}
        total = int(head.get("count") or 0)
        gid = str((((head.get("group_infos") or [{}])[0]) or {}).get("group_id") or "1")
        sid, page = d.get("session_id"), 2
        while sid and len(rows) < min(total, max_rows):
            params = {"project_key": pk, "session_id": sid,
                      "group_pagination_list": [{"group_id": gid, "page_num": page, "page_size": PAGE_SIZE}]}
            more = rows_of(self.run(["workitem", "query", "--params", json.dumps(params, ensure_ascii=False)]))
            if not more:
                break
            rows.extend(more)
            page += 1
        return rows[:max_rows]

    def _query_items(self, pk, mql, max_rows=PAGE_SIZE):
        out = []
        for row in self._query_rows(pk, mql, max_rows):
            item = {"closed": False}
            for f in row.get("moql_field_list") or []:
                v = f.get("value") or {}
                if f.get("key") == "work_item_id" and v.get("long_value"):
                    item["id"] = str(v["long_value"])
                elif f.get("key") == "name":
                    item["name"] = v.get("string_value") or ""
                elif f.get("key") == "archiving_status" and v.get("bool_value"):
                    item["closed"] = True
                elif f.get("key") == "work_item_status" and any(_closed(x) for x in v.get("key_label_value_list") or []):
                    item["closed"] = True
            if item.get("id"):
                out.append(item)
        return out

    def open_items(self, pk, wt, conds=()):
        """空间里没完成的工单：[{"id", "name"}]，新的在前。按「是否完成」过滤（各空间的状态名不一样，不按状态名查），
        conds 是项目范围的附加条件（见 `ledger_scope`）。"""
        where = " AND ".join(["`是否完成` = false", *conds])
        items = self._query_items(pk, f"SELECT `工作项id`, `名称`, `状态`, `是否完成` FROM `{pk}`.`{wt}` WHERE {where}", OPEN_LIMIT)
        items = [{"id": i["id"], "name": i.get("name") or ""} for i in items if not i["closed"]]
        return sorted(items, key=lambda i: int(i["id"]), reverse=True)

    def status(self, pk, wt, wid):
        """单张工单的 {"id", "name", "closed"}；查不到返回 None。"""
        if not str(wid).isdigit():
            return None
        items = self._query_items(pk, f"SELECT `工作项id`, `名称`, `状态`, `是否完成` FROM `{pk}`.`{wt}` WHERE `工作项id` = {wid}")
        return items[0] if items else None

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
                rows = self._query_rows(rpk, f"SELECT `工作项id`, `名称`, `状态` FROM `{rpk}`.`{rwt}`", RELATED_LIMIT)
            except MeegleError:
                rows = self._query_rows(rpk, f"SELECT `工作项id`, `名称` FROM `{rpk}`.`{rwt}`", RELATED_LIMIT)
            items = []
            for row in rows:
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
        require_writable("meegle workitem create")
        params = json.dumps({"fields": fields}, ensure_ascii=False)
        d = self.run(["workitem", "create", "--project-key", pk, "--work-item-type", wt, "--params", params])
        wid = d.get("work_item_id") or (d.get("data") or {}).get("work_item_id") or d.get("id")
        if not wid:
            raise MeegleError(f"建单没有返回工单 id：{json.dumps(d, ensure_ascii=False)[:300]}", EXIT_API)
        return str(wid)

    def comment(self, pk, wid, content):
        require_writable("meegle comment add")
        self.run(["comment", "add", "--project-key", pk, "--work-item-id", wid, "--content", content])

    def upload_image(self, pk, wid, path, field_key=None):
        """上传一张图到工单：给了 field_key 是富文本字段里的图（16），否则是评论图片（14）。返回能嵌进 Markdown 的 file_url。"""
        require_writable("meegle attachment +upload")
        args = ["attachment", "+upload", str(path), "--project-key", pk, "--work-item-id", wid]
        args += ["--resource-type", "16", "--field-key", field_key] if field_key else ["--resource-type", "14"]
        url = (self.run(args) or {}).get("file_url")
        if not url:
            raise MeegleError("上传后没有返回图片地址", EXIT_API)
        return url

    def update_field(self, pk, wid, key, value):
        require_writable("meegle workitem update")
        params = json.dumps({"fields": [{"field_key": key, "field_value": value}]}, ensure_ascii=False)
        self.run(["workitem", "update", "--project-key", pk, "--work-item-id", wid, "--params", params])


_CLOSED_KEYS = {"finished", "closed", "done", "terminated", "archived"}
_CLOSED_LABELS = {"已结束", "已关闭", "关闭", "已完成", "已终止", "已归档"}


def _closed(status):
    """工作项状态是否已结束 / 关闭：版本下拉里不列这些，缺陷关了也不再往上追加评论。"""
    return str(status.get("key") or "").strip().lower() in _CLOSED_KEYS or str(status.get("label") or "").strip() in _CLOSED_LABELS


_WHERE = re.compile(r"[\w./\\-]+\.[A-Za-z]{1,8}:\d+")


def code_locations(body, limit=3):
    """报告里出现的「文件:行号」，去重保序，最多 limit 个：清单里给 AI 对照根因用。"""
    out = []
    for m in _WHERE.findall(body or ""):
        m = m.replace("\\", "/")
        if m not in out:
            out.append(m)
        if len(out) >= limit:
            break
    return out


_SCOPE_KEYS = {"business": "业务线", "template": "缺陷类型"}


def ledger_scope(cfg):
    """项目的查重范围：同一个空间常有好几个项目（VOC / FreeClaw / 质检……），只看和本项目相关的单。
    用项目配置里能区分项目的字段：固定的「业务线」「缺陷类型」取等于，AI 判断的「业务线」取它的可选项。
    返回 (MQL 条件列表, 给人看的说明)。别的字段（优先级、涉及端……）会被人改，不拿来过滤。"""
    conds, desc = [], []
    for f in cfg.get("fields") or []:
        key, val = f.get("field_key"), f.get("value")
        if key in _SCOPE_KEYS and val not in (None, "") and re.fullmatch(r"[\w-]+", str(val)):
            name = f.get("field_name") or _SCOPE_KEYS[key]
            conds.append(f"`{name}` = '<id:{val}>'")
            desc.append(f"{name}={f.get('label') or val}")
    for f in cfg.get("ai_fields") or []:
        opts = [o for o in f.get("options") or [] if re.fullmatch(r"[\w-]+", str(o.get("id") or ""))]
        if f.get("field_key") == "business" and opts and not any(c.startswith("`" + (f.get("field_name") or "业务线") + "`") for c in conds):
            name = f.get("field_name") or "业务线"
            conds.append(f"`{name}` in (" + ", ".join(f"'<id:{o['id']}>'" for o in opts) + ")")
            desc.append(f"{name}={'/'.join(o['name'] for o in opts)}")
    return conds, "、".join(desc)


def _safe_name(project):
    return re.sub(r"[^A-Za-z0-9._-]", "_", project or "") or "_"


@contextmanager
def _file_lock(path, wait=15.0):
    """<path>.lock 独占锁；超过 60 秒没释放的当成崩溃残留删掉。"""
    path.parent.mkdir(parents=True, exist_ok=True)
    lock = path.with_suffix(".lock")
    deadline = time.time() + wait
    while True:
        try:
            fd = os.open(str(lock), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
            break
        except FileExistsError:
            try:
                if time.time() - lock.stat().st_mtime > 60:  # 上一个进程崩了留下的锁
                    lock.unlink()
                    continue
            except OSError:
                pass
            if time.time() > deadline:
                raise MeegleError(f"工单清单被占用超过 {int(wait)} 秒：{lock}", EXIT_API)
            time.sleep(0.2)
    try:
        yield
    finally:
        os.close(fd)
        try:
            lock.unlink()
        except OSError:
            pass


PROJECT_MAP = "projects.json"  # 项目名 → 清单文件名，客户端「查重清单」按它找文件


class Ledger:
    """本机的未关闭工单清单。查重范围相同（同空间、同类型、同样的缺陷类型 / 业务线条件，见 `ledger_scope`）的项目共用一份：
    <dir>/<空间>__<类型>__<范围哈希>.json，比如同一个产品拆成几个仓库登记的项目自然共用，
    在哪个仓库建的单、记下的根因位置，其它仓库查重时都看得到。<dir>/projects.json 记「项目名 → 清单文件」。
    {"projects": [共用的项目], "project_key", "work_item_type", "scope": 范围说明, "conds": MQL 条件, "synced_at": 时间戳,
     "items": [{"id", "name", "where": [文件:行号], "project": 建单的项目, "seen": "YYYY-MM-DD HH:MM"}]}，新的在前。
    同步只拉范围内的未完成单；超过 SYNC_SECONDS 才联网刷新，本机记的位置等信息按 id 保留。
    读改写加文件锁，几个机器人同时建单不会互相覆盖。"""

    def __init__(self, root, project, cfg):
        self.root = Path(root)
        self.project = project
        self.pk, self.wt = cfg["project_key"], cfg.get("work_item_type") or "issue"
        self.conds, self.scope = ledger_scope(cfg)
        key = hashlib.sha1(json.dumps([self.pk, self.wt, self.conds], ensure_ascii=False).encode("utf-8")).hexdigest()[:10]
        self.path = self.root / f"{_safe_name(self.pk)}__{_safe_name(self.wt)}__{key}.json"

    def register(self):
        """在 projects.json 里记下本项目用的是哪份清单（客户端按项目名找文件）。"""
        m = self.root / PROJECT_MAP
        with _file_lock(m):
            try:
                d = json.loads(m.read_text(encoding="utf-8"))
                d = d if isinstance(d, dict) else {}
            except (OSError, ValueError):
                d = {}
            if d.get(self.project) != self.path.name:
                d[self.project] = self.path.name
                tmp = m.with_suffix(".tmp")
                tmp.write_text(json.dumps(d, ensure_ascii=False, indent=1), encoding="utf-8")
                os.replace(tmp, m)

    @contextmanager
    def _lock(self, wait=15.0):
        with _file_lock(self.path, wait):
            yield

    def load(self):
        try:
            d = json.loads(self.path.read_text(encoding="utf-8"))
            if isinstance(d, dict) and isinstance(d.get("items"), list):
                return d
        except (OSError, ValueError):
            pass
        return {"synced_at": 0, "items": []}

    def _save(self, d):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        d = {**d, **self._head(), "projects": sorted({*(self.load().get("projects") or []), *(d.get("projects") or []), self.project})}
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(d, ensure_ascii=False, indent=1), encoding="utf-8")
        os.replace(tmp, self.path)

    def _head(self):
        return {"project_key": self.pk, "work_item_type": self.wt, "scope": self.scope, "conds": self.conds}

    def stale(self, now_ts=None):
        d = self.load()
        if (d.get("project_key"), d.get("work_item_type"), d.get("conds")) != (self.pk, self.wt, self.conds):
            return True  # 换了空间 / 类型 / 范围，按新配置重拉
        return (now_ts or time.time()) - float(d.get("synced_at") or 0) > SYNC_SECONDS

    def sync(self, client, now_ts=None):
        """联网拉本项目范围内未完成的单，覆盖清单（本机记过的 where / project / seen 按 id 带过来）。"""
        remote = client.open_items(self.pk, self.wt, self.conds)
        with self._lock():
            old = {i["id"]: i for i in self.load()["items"]}
            items = [{**old.get(r["id"], {}), "id": r["id"], "name": r["name"] or (old.get(r["id"]) or {}).get("name", "")} for r in remote]
            d = {**self._head(), "synced_at": now_ts or time.time(), "items": items}
            self._save(d)
        return d

    def refresh(self, client, notes=None):
        """过期才刷新；刷新失败用旧清单，并记一条说明（登录失效照常抛出）。"""
        if not self.stale():
            return self.load()
        try:
            return self.sync(client)
        except MeegleError as e:
            if e.code == EXIT_NO_AUTH:
                raise
            if notes is not None:
                notes.append(f"工单清单刷新失败，用的是本机旧清单：{e}")
            return self.load()

    def find_name(self, name):
        return next((i for i in self.load()["items"] if i.get("name") == name), None)

    def add(self, wid, name, where=(), project=None, seen=None):
        with self._lock():
            d = self.load()
            items = [i for i in d["items"] if i.get("id") != str(wid)]
            items.insert(0, {"id": str(wid), "name": name, "where": list(where), "project": project, "seen": seen})
            d["items"] = items
            self._save(d)

    def touch(self, wid, where=(), seen=None):
        with self._lock():
            d = self.load()
            for i in d["items"]:
                if i.get("id") == str(wid):
                    i["seen"] = seen
                    i["where"] = list(dict.fromkeys([*(i.get("where") or []), *where]))[:5]
            self._save(d)

    def remove(self, wid):
        with self._lock():
            d = self.load()
            d["items"] = [i for i in d["items"] if i.get("id") != str(wid)]
            self._save(d)


def ledger_root(rt):
    """清单根目录：运行时配置的 meegle_index_dir（客户端写入），没有就用 ~/.beetle/meegle-index。"""
    d = (rt or {}).get("meegle_index_dir")
    return Path(d) if d else Path.home() / ".beetle" / "meegle-index"


def describe_candidates(ledger, project=None, limit=CANDIDATE_LIMIT):
    d = ledger.load()
    items = d["items"]
    if not items:
        return f"本项目（{ledger.project}）没有未关闭的缺陷（按清单），这次直接新建，不用带 --same-as。"
    when = datetime.fromtimestamp(float(d.get("synced_at") or 0)).strftime("%Y-%m-%d %H:%M") if d.get("synced_at") else "未同步"
    shown = items[:limit]
    scope = f"，范围 {ledger.scope}" if ledger.scope else ""
    lines = [f"本项目（{ledger.project}）未关闭的缺陷共 {len(items)} 条（清单同步于 {when}{scope}）"
             + (f"，列出最新的 {limit} 条" if len(items) > limit else "") + "："]
    for i in shown:
        extra = []
        if i.get("where"):
            extra.append("位置 " + "、".join(i["where"]))
        if i.get("seen"):
            extra.append("最近出现 " + i["seen"])
        lines.append(f"#{i['id']} {i.get('name') or ''}" + (f"（{'；'.join(extra)}）" if extra else ""))
    lines.append("判断这次的问题和上面某一条是不是同一个 bug（同一个根因位置，或同一个现象）：是就建单时加 --same-as <工单号>，"
                 "不是或拿不准就不加（会新建）。")
    return "\n".join(lines)


def parse_same_as(raw):
    """--same-as 接受 工单号、#工单号 或工单链接，取最后一段数字。"""
    if not raw:
        return None
    m = re.findall(r"\d{4,}", raw)
    if not m:
        raise MeegleError(f"--same-as 要给工单号或工单链接：{raw}", EXIT_USAGE)
    return m[-1]


def parse_field_args(items):
    """`--field 名称=值` 列表 → {名称: 值}。"""
    out = {}
    for it in items or []:
        k, sep, v = it.partition("=")
        if not sep or not k.strip() or not v.strip():
            raise MeegleError(f"--field 格式应为 字段名=选项名：{it}", EXIT_USAGE)
        out[k.strip()] = v.strip()
    return out


def _ty(ty):
    """字段类型统一成下划线写法（meta-fields 返回 multi-select，meta-create-fields 返回 multi_select）。"""
    return (ty or "").strip().lower().replace("-", "_")


def _is_multi(ty):
    t = _ty(ty)
    return (t.startswith("multi") or t == "tree_multi_select") and t != "multi_text"


def _option_value(ids, ty):
    """选择类字段的值（接口要求一律是字符串）：单选传 option_id；
    多选传 `[{"option_id": ...}]` 的 JSON 字符串；树形多选传 option_id 数组的 JSON 字符串（不能是对象数组）。"""
    t = _ty(ty)
    if t == "tree_multi_select":
        return json.dumps([str(i) for i in ids])
    if _is_multi(t):
        return json.dumps([{"option_id": str(i)} for i in ids])
    return ids[0]


_MULTI_SPLIT = re.compile(r"\s*[、，,；;\n]\s*")


def _split_multi(raw):
    """多选字段一次给多个选项：用「、」逗号或分号隔开。"""
    return [x for x in _MULTI_SPLIT.split(str(raw)) if x.strip()]


TREE_SEP = " › "  # 树形（级联）选项展开后的「父级 › 子级」分隔，和客户端 meegle.rs 的 TREE_SEP 一致


def _norm_opt(s):
    """选项名比较用：分隔符写成 › / > ／ 都算一样，去空白、不分大小写。"""
    return re.sub(r"\s*[›>/／]\s*", "›", str(s)).strip().lower()


def match_option(opts, raw):
    """按名字或 id 找选项。树形选项名是「父级 › 子级」：写全路径（分隔符随意）、或只写末级名字（末级不重名时）都认。"""
    r = _norm_opt(raw)
    hit = next((o for o in opts if r in (_norm_opt(o["name"]), str(o["id"]).lower())), None)
    if hit:
        return hit
    leaf = [o for o in opts if TREE_SEP in o["name"] and _norm_opt(o["name"].rsplit(TREE_SEP, 1)[1]) == r]
    return leaf[0] if len(leaf) == 1 else None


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
        if not _is_multi(f.get("field_type")):
            return v
        try:  # 多选固定值存的是 option_id 数组，按字段类型换成接口要的格式
            ids = json.loads(v) if str(v).startswith("[") else [v]
        except ValueError:
            return v
        ids = [i.get("option_id") if isinstance(i, dict) else i for i in ids]
        return _option_value(ids, f.get("field_type")) if ids and all(ids) else v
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
                values[key] = _option_value([f["fallback"]], f.get("field_type"))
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
        whole = match_option(opts, raw)
        parts = [raw] if whole or not _is_multi(f.get("field_type")) else _split_multi(raw)
        hits, bad = [], []
        for p in parts:
            h = whole or match_option(opts, p)
            if not h:
                bad.append(p)
            elif h not in hits:
                hits.append(h)
        if bad:
            problems.append(f"{name}={'、'.join(bad)} 不是可选项（可选：{'/'.join(o['name'] for o in opts)}）")
            continue
        values[key] = _option_value([h["id"] for h in hits], f.get("field_type"))
        if labels is not None:
            labels[name] = "、".join(h["name"] for h in hits)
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


def _fill_shared(shared, cfg, labels, who, title, url, action):
    fixed = {(f.get("field_name") or f.get("field_key")): (f.get("label") or str(f.get("value") or "")) for f in cfg.get("fields") or []}
    shared.update({"fields": {**fixed, **labels}, "assignee": (who or {}).get("name") or "", "title": title, "url": url, "action": action})


IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"}
IMAGE_LIMIT = 9  # 一张单子最多贴几张截图
IMAGE_MAX_BYTES = 20 * 1024 * 1024
DESCRIPTION_KEY = "description"


def check_images(paths, notes):
    """过滤要贴的截图：不存在、不是图片、太大的跳过并记一条注意；去重，最多 IMAGE_LIMIT 张。"""
    out = []
    for raw in paths or []:
        p = Path(raw)
        if not p.is_file():
            notes.append(f"截图 {raw} 不存在，没有贴到工单上")
        elif p.suffix.lower() not in IMAGE_EXTS:
            notes.append(f"{p.name} 不是图片，没有贴到工单上")
        elif p.stat().st_size > IMAGE_MAX_BYTES:
            notes.append(f"截图 {p.name} 超过 20MB，没有贴到工单上")
        elif p.resolve() not in [x.resolve() for x in out]:
            out.append(p)
    if len(out) > IMAGE_LIMIT:
        notes.append(f"截图有 {len(out)} 张，只贴了前 {IMAGE_LIMIT} 张")
        out = out[:IMAGE_LIMIT]
    return out


def _upload_images(client, pk, wid, images, notes, field_key=None):
    """逐张上传，返回 Markdown 图片行；某张失败只记注意，不影响其它张和工单本身。"""
    lines = []
    for i, p in enumerate(images, 1):
        try:
            lines.append(f"![截图 {i}]({client.upload_image(pk, wid, p, field_key)})")
        except MeegleError as e:
            notes.append(f"截图 {p.name} 上传失败：{e}")
    return lines


def _with_images(text, lines):
    return f"{text}\n\n**原始截图**\n\n" + "\n\n".join(lines) if lines else text


def detail_url(host, cfg, wid):
    space = cfg.get("simple_name") or cfg["project_key"]
    return f"https://{host}/{space}/{cfg.get('work_item_type') or 'issue'}/detail/{wid}"


def record_work_item(client, cfg, title, body, now=None, given=None, wanted=None, notes=None, ledger=None, same_as=None, project=None, shared=None, images=None):
    """老单子还开着 → 追加评论；否则新建。返回 ("created" | "commented", url)。
    老单子：AI 指定的 `same_as`，没指定就找清单里同名的（配了标题格式时按最终标题找）；命中后只现查这一张的状态，
    已关闭就新建一张，描述里注明「复发，原单 …」。新建的单写进清单。
    `shared`（dict）：填上这次实际用的字段值（字段名 → 选项名）、处理人、标题、链接，给多维表格的「同飞书项目工单」字段用。
    `images`：提问人贴的截图（本地路径）。富文本图片要先有工单 id 才能上传，所以新建时先建单、再上传、再把图补进描述；
    追加评论时作为评论图片一起贴。上传失败只记注意，不影响建单。"""
    pk, wt = cfg["project_key"], cfg.get("work_item_type") or "issue"
    host = client.host()
    labels = {}
    resolve_ai_fields(cfg, given or {}, labels)  # 先校验 --field，追加评论前也别放过写错的参数
    notes = notes if notes is not None else []
    images = check_images(images, notes)
    rel_notes = []
    related = None
    if (cfg.get("title_format") or "").strip():
        related = resolve_related_fields(client, cfg, given or {}, rel_notes, labels)
        title = format_title(cfg, title, labels)
    stamp = f"{(now or datetime.now()):%Y-%m-%d %H:%M}"
    where = code_locations(body)
    target = same_as
    if not target and ledger is not None:
        ledger.refresh(client, notes)
        hit = ledger.find_name(title)
        target = hit["id"] if hit else None
    if target:
        st = client.status(pk, wt, target)
        if st and not st["closed"]:
            lines = _upload_images(client, pk, target, images, notes)
            client.comment(pk, target, _with_images(body, lines) + f"\n\n---\n再次复现：{stamp}")
            if shared is not None:
                who, _ = pick_assignee(cfg, wanted)
                _fill_shared(shared, cfg, labels, who, st.get("name") or title, detail_url(host, cfg, target), "commented")
            if ledger is not None:
                try:
                    ledger.touch(target, where, stamp)
                except (MeegleError, OSError):
                    pass
            return "commented", detail_url(host, cfg, target)
        if ledger is not None:
            ledger.remove(target)
        if st:
            notes.append(f"原单 {detail_url(host, cfg, target)} 已关闭，重新建了一张")
            body = f"复发：原单 {detail_url(host, cfg, target)}（{st.get('name') or ''}）已关闭，问题再次出现。\n\n{body}"
        else:
            notes.append(f"--same-as 给的工单 {target} 在飞书项目里查不到，按新建处理")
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
    wid = client.create(pk, wt, fields)
    if images:
        lines = _upload_images(client, pk, wid, images, notes, DESCRIPTION_KEY)
        if lines:
            desc = next((f["field_value"] for f in fields if f["field_key"] == DESCRIPTION_KEY), body)
            try:
                client.update_field(pk, wid, DESCRIPTION_KEY, _with_images(desc, lines))
            except MeegleError as e:
                notes.append(f"工单已建，但截图没补进描述：{e}")
    if shared is not None:
        _fill_shared(shared, cfg, labels, who, title, detail_url(host, cfg, wid), "created")
    if ledger is not None:
        try:
            ledger.add(wid, title, where, project, stamp)
        except (MeegleError, OSError) as e:  # 单已经建好了，记清单失败只提示，下次刷新会补上
            notes.append(f"工单已建，但没写进本机清单：{e}")
    return "created", detail_url(host, cfg, wid)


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
    if _is_multi(f.get("field_type")) and not is_related(f.get("field_type")):
        opt = "；可多选，多个用、隔开" + opt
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
            + "。建单前先跑 --candidates 看未关闭的老单子，是同一个 bug 就加 --same-as <工单号>"
            + (f"。分派规则：{cfg['assign_rule'].strip()}（选好用 --assignee 姓名 传）" if (cfg.get("assign_rule") or "").strip() and len(cands) > 1 else "")
            + (f"。优先级规则：{cfg['priority_rule'].strip()}" if (cfg.get("priority_rule") or "").strip() else "")
            + _plan_hints(cfg))


def _plan_hints(cfg):
    """AI 判断的字段里写了「填写说明」的，按字段列在 --plan 最后（多行原样保留）。"""
    items = [
        f"- {f.get('field_name') or f.get('field_key')}：\n"
        + "\n".join("  " + line.rstrip() for line in f["hint"].strip().splitlines())
        for f in cfg.get("ai_fields") or []
        if not _pick(f) and (f.get("hint") or "").strip()
    ]
    return ("\n\n字段填写说明（--field 按这里选）：\n" + "\n".join(items)) if items else ""


def main(argv=None, *, load_runtime, client=None, out=None, err=None, now=None):
    out = out or sys.stdout
    err = err or sys.stderr
    ap = argparse.ArgumentParser(description="把 bug 报告建成飞书项目工单；老单子还开着就追加评论")
    ap.add_argument("--project", required=True, help="项目名（客户端里登记的）")
    ap.add_argument("--file", help="报告 markdown，第一行 '## <标题>'")
    ap.add_argument("--plan", action="store_true", help="只打印本项目的飞书项目工单配置，不建单")
    ap.add_argument("--field", action="append", default=[], help="AI 判断的字段，格式 字段名=选项名，可重复")
    ap.add_argument("--assignee", help="按分派规则选的处理人姓名（必须在候选名单里，否则派给默认处理人）")
    ap.add_argument("--candidates", action="store_true", help="只列出本空间未关闭的缺陷（本机清单，过期才联网刷新），供判断是不是老问题")
    ap.add_argument("--same-as", help="判断是同一个 bug 的老工单号（或链接）：没关闭就追加评论，已关闭就新建")
    ap.add_argument("--image", action="append", default=[], help="提问人贴的截图（chat_context.py 下载的本地路径），可重复；贴进工单描述或追加的评论")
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
        ledger = Ledger(ledger_root(rt), a.project, cfg)
        try:
            ledger.register()
        except (MeegleError, OSError):
            pass  # 只影响客户端里查看清单，不影响查重
        client = client or Client()
        if a.candidates:
            notes = []
            ledger.refresh(client, notes)
            for n in notes:
                print(f"[注意] {n}", file=out)
            print(describe_candidates(ledger), file=out)
            return EXIT_OK
        if not a.file:
            raise MeegleError("缺少 --file <报告 markdown>", EXIT_USAGE)
        try:
            text = Path(a.file).read_text(encoding="utf-8")
        except OSError as e:
            raise MeegleError(f"读不了报告文件 {a.file}：{e.strerror or e}", EXIT_USAGE)
        title, body = parse_report(text)
        given = parse_field_args(a.field)
        notes = []
        shared = {}
        action, url = record_work_item(client, cfg, title, body, now=now, given=given, wanted=a.assignee, notes=notes,
                                       ledger=ledger, same_as=parse_same_as(a.same_as), project=a.project, shared=shared,
                                       images=a.image)
        try:
            write_run_share(rt, "meegle", shared)
        except OSError:
            pass  # 只影响多维表格里「同飞书项目工单」的字段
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
