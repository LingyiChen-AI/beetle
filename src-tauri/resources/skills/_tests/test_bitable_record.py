"""写飞书多维表格（_shared/bp_bitable.py）测试：假的 lark-cli，不真建表、不真写。"""
import importlib.util
import io
import json
import sys
from datetime import datetime
from pathlib import Path

SKILLS = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SKILLS / "_shared"))
spec = importlib.util.spec_from_file_location("bp_bitable_under_test", SKILLS / "_shared" / "bp_bitable.py")
bb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bb)

NOW = datetime(2026, 12, 8, 11, 30)
REPORT = """## 翻页漏单

**结论**：第二页起游标没带上，**漏单**。

**复现步骤**

1. 打开列表翻到第 2 页

**修复建议**

1. 带上游标（flows/list.py:120）

**数据依据**：近 7 天漏了 12 单

**代码版本**：release/1.2 @ abc123
"""


def col(name, t, source, **kw):
    return {"field_name": name, "field_type": t, "source": source, **kw}


COLS = [
    col("结论", "text", "report.conclusion"),
    col("问题标题", "text", "report.title"),
    col("根因位置", "text", "report.locations"),
    col("提问人", "user", "msg.asker"),
    col("提问时间", "datetime", "msg.asked_at"),
    col("问题原文", "text", "msg.question"),
    col("群名", "text", "run.group"),
    col("优先级", "select", "ai", options=["P0", "P1", "P2"]),
    col("涉及端", "select", "ai", multiple=True, options=["服务端", "客户端"]),
    col("处理人", "user", "ai", users=[{"open_id": "ou_z", "name": "张三"}, {"open_id": "ou_l", "name": "李四"}]),
    col("状态", "select", "fixed", value="待处理", options=["待处理", "已解决"]),
    col("是否缺陷", "checkbox", "fixed", value="true"),
    col("出现次数", "number", "dedup.count"),
    col("最近出现", "datetime", "dedup.last_seen"),
    col("其他记录", "text", "run.links"),
    col("备注", "text", ""),
]


class FakeLark:
    def __init__(self, same=None, have=None):
        self.calls = []
        self.same = same  # (record_id, 标题, 次数)
        self.have = have  # 已有表格的列名

    def __call__(self, args):
        self.calls.append(args)
        cmd = args[:2]
        ok = lambda data: (0, json.dumps({"ok": True, "data": data}), "")  # noqa: E731
        if cmd == ["base", "+base-create"]:
            self.made = [f["name"] for f in json.loads(args[args.index("--fields") + 1])]
            return ok({"base": {"base_token": "basNew", "url": "https://x.feishu.cn/base/basNew"}, "table": {"id": "tblNew"}})
        if cmd == ["base", "+field-list"]:
            return ok({"fields": [{"name": n} for n in (self.have if self.have is not None else getattr(self, "made", []))]})
        if cmd == ["base", "+field-create"]:
            return ok({})
        if cmd == ["im", "+messages-mget"]:
            msg = {"sender": {"id": "ou_asker", "name": "王五"}, "create_time": "2026-12-08 11:20",
                   "content": "@BUG纠察队 列表漏单了\n![Image](img_v3_x)", "message_app_link": "https://applink.feishu.cn/m/1"}
            return ok({"messages": [msg]})
        if cmd == ["base", "+record-search"]:
            if not self.same:
                return ok({"data": [], "record_id_list": []})
            rid, t, n = self.same
            return ok({"data": [["别的标题", 3], [t, n]], "record_id_list": ["rec_other", rid]})
        if cmd == ["base", "+record-upsert"]:
            rid = args[args.index("--record-id") + 1] if "--record-id" in args else "rec_new"
            return ok({"record": {"record_id_list": [rid]}})
        if cmd == ["base", "+record-share-link-create"]:
            rid = args[args.index("--record-id") + 1]
            return ok({"record_share_links": {rid: f"https://x.feishu.cn/record/{rid}"}})
        raise AssertionError(f"没想到的调用：{args}")

    def of(self, cmd):
        return [a for a in self.calls if a[:2] == cmd]

    def writes(self):
        return [(json.loads(a[a.index("--json") + 1]), a[a.index("--record-id") + 1] if "--record-id" in a else None)
                for a in self.of(["base", "+record-upsert"])]


def run(tmp_path, extra=(), cfg=None, lark=None, report=REPORT):
    rep = tmp_path / "r.md"
    rep.write_text(report, encoding="utf-8")
    cfg = cfg or {"table_name": "工单问题记录", "columns": COLS, "dedup": True}
    lark = lark or FakeLark()
    rt = {"group_name": "测试群", "trigger_message_id": "om_1", "bitable_index_dir": str(tmp_path / "idx"),
          "projects": {"智能工单": {"bitable": cfg}}}
    out, err = io.StringIO(), io.StringIO()
    code = bb.main(["--project", "智能工单", "--file", str(rep), *extra], load_runtime=lambda: rt, runner=lark, out=out, err=err, now=NOW)
    return code, out.getvalue(), err.getvalue(), lark


def test_first_write_creates_table_with_configured_fields(tmp_path):
    code, out, err, lark = run(tmp_path, ["--field", "优先级=P1", "--field", "涉及端=服务端、客户端", "--field", "处理人=@李四",
                                          "--link", "飞书项目=https://p.test/1", "--link", "文档=https://d.test/2"])
    assert code == 0, err
    assert "新建了多维表格「工单问题记录」：https://x.feishu.cn/base/basNew" in out
    assert out.strip().endswith("已写入飞书多维表格：https://x.feishu.cn/record/rec_new")
    create, = lark.of(["base", "+base-create"])
    assert create[create.index("--name") + 1] == "工单问题记录"
    first = json.loads(create[create.index("--fields") + 1])
    assert len(first) == bb.CREATE_FIELDS, "建表时一次最多带 10 列"
    add, = lark.of(["base", "+field-create"])
    fields = first + json.loads(add[add.index("--json") + 1])
    assert len(fields) == len(COLS), "其余的建好后一次补齐"
    assert "补了列" not in out, "第一次建表不提示补列"
    assert fields[0] == {"name": "问题标题", "type": "text"}, "标题列放最前面当主列"
    assert {"name": "提问时间", "type": "datetime", "style": {"format": "yyyy/MM/dd HH:mm"}} in fields
    assert {"name": "涉及端", "type": "select", "multiple": True, "options": [{"name": "服务端"}, {"name": "客户端"}]} in fields
    assert {"name": "处理人", "type": "user", "multiple": False} in fields
    assert any(f["name"] == "备注" for f in fields), "没选来源的字段也建列"
    idx = json.loads((tmp_path / "idx" / ("智能工单".encode().hex() + ".json")).read_text(encoding="utf-8"))
    assert idx["base_token"] == "basNew" and idx["table_id"] == "tblNew" and idx["created_at"] == "2026-12-08 11:30"
    (row, rid), = lark.writes()
    assert rid is None
    assert row == {
        "结论": "第二页起游标没带上，漏单。",
        "问题标题": "翻页漏单",
        "根因位置": "flows/list.py:120",
        "提问人": [{"id": "ou_asker"}],
        "提问时间": "2026-12-08 11:20",
        "问题原文": "@BUG纠察队 列表漏单了\n[图片]",
        "群名": "测试群",
        "优先级": ["P1"],
        "涉及端": ["服务端", "客户端"],
        "处理人": [{"id": "ou_l"}],
        "状态": ["待处理"],
        "是否缺陷": True,
        "出现次数": 1.0,
        "最近出现": "2026-12-08 11:30",
        "其他记录": "飞书项目：https://p.test/1\n文档：https://d.test/2",
    }


def test_later_writes_reuse_table_and_add_new_columns(tmp_path):
    run(tmp_path)
    lark = FakeLark(have=[c["field_name"] for c in COLS if c["field_name"] not in ("备注", "是否缺陷")])
    code, out, err, lark = run(tmp_path, lark=lark)
    assert code == 0, err
    assert not lark.of(["base", "+base-create"]), "建过就不再建"
    add, = lark.of(["base", "+field-create"])
    assert [f["name"] for f in json.loads(add[add.index("--json") + 1])] == ["是否缺陷", "备注"]
    assert "给表格补了列：是否缺陷、备注" in out
    assert lark.writes()[0][0]["问题标题"] == "翻页漏单"


def test_dedup_updates_count_and_last_seen_only(tmp_path):
    run(tmp_path)
    code, out, err, lark = run(tmp_path, ["--field", "优先级=P0"], lark=FakeLark(same=("rec_old", "翻页漏单", 2), have=[c["field_name"] for c in COLS]))
    assert code == 0, err
    assert "第 3 次出现" in out and "https://x.feishu.cn/record/rec_old" in out
    (row, rid), = lark.writes()
    assert rid == "rec_old"
    assert row == {"出现次数": 3, "最近出现": "2026-12-08 11:30"}
    assert not lark.of(["im", "+messages-mget"]), "更新老记录不用再读消息"
    search, = lark.of(["base", "+record-search"])
    assert search[search.index("--search-field") + 1] == "问题标题"


def test_dedup_long_title_searches_by_first_50_chars(tmp_path):
    # 搜索接口关键词超过 50 个字报 800010701：只拿前 50 个字搜，再按完整标题比对
    title = "【用户反馈缺陷】【2.4.3】【其他】旧版语料库入口打开含 order_no 组件的工单详情时直接展示原始 JSON 且右侧处理记录空白"
    assert len(title) > 50
    report = REPORT.replace("翻页漏单", title, 1)
    run(tmp_path, report=report)
    code, out, err, lark = run(tmp_path, report=report,
                               lark=FakeLark(same=("rec_old", title, 1), have=[c["field_name"] for c in COLS]))
    assert code == 0, err
    search, = lark.of(["base", "+record-search"])
    assert search[search.index("--keyword") + 1] == title[:50]
    (row, rid), = lark.writes()
    assert rid == "rec_old" and row["出现次数"] == 2


def test_bad_ai_values_become_notes_not_failures(tmp_path):
    code, out, err, lark = run(tmp_path, ["--field", "优先级=P9", "--field", "处理人=赵六", "--field", "心情=好"])
    assert code == 0, err
    row, _ = lark.writes()[0]
    assert "优先级" not in row and "处理人" not in row
    assert "「优先级」没写：「P9」不在可选项（P0/P1/P2）里" in out
    assert "赵六 不在候选人里" in out
    assert "心情 不是要判断的列" in out


def test_no_dedup_and_conclusion_falls_back_to_title(tmp_path):
    cfg = {"columns": [c for c in COLS if not c["source"].startswith("msg.")], "dedup": False}
    code, out, err, lark = run(tmp_path, cfg=cfg, report="## 只有标题\n\n**复现步骤**\n\n1. 见 a/b.go:12 和 c.py:3\n")
    assert code == 0, err
    row, _ = lark.writes()[0]
    assert row["结论"] == "只有标题"
    assert row["根因位置"] == "a/b.go:12\nc.py:3"
    create, = lark.of(["base", "+base-create"])
    assert create[create.index("--name") + 1] == "智能工单 问题记录", "没填表格名用「项目名 问题记录」"
    assert not lark.of(["base", "+record-search"]) and not lark.of(["im", "+messages-mget"])


def test_config_errors(tmp_path):
    code, _, err, lark = run(tmp_path, cfg={"columns": [col("优先级", "select", "ai", options=["P0"])]})
    assert code == 2 and "至少要有一个文本列" in err and not lark.calls
    code, _, err, lark = run(tmp_path, cfg={"columns": [col("标题", "text", "report.title"), col("状态", "select", "fixed")]})
    assert code == 2 and "「状态」还没有选项" in err


def test_stale_lock_is_taken_over(tmp_path):
    lock = tmp_path / "idx" / ("智能工单".encode().hex() + ".lock")
    lock.parent.mkdir(parents=True)
    lock.write_text("", encoding="utf-8")
    import os
    os.utime(lock, (0, 0))
    code, _, err, _ = run(tmp_path)
    assert code == 0, err
    assert not lock.exists()


def test_plan_and_missing_config(tmp_path):
    rt = {"bitable_index_dir": str(tmp_path / "idx"),
          "projects": {"demo": {"bitable": {"table_name": "缺陷记录", "columns": COLS, "dedup": True}}, "nocfg": {}}}
    out, err = io.StringIO(), io.StringIO()
    assert bb.main(["--project", "demo", "--plan"], load_runtime=lambda: rt, runner=FakeLark(), out=out, err=err) == 0
    plan = out.getvalue()
    assert "「缺陷记录」（还没建，第一次记录时自动新建）" in plan
    assert "优先级：AI 判断，可选：P0/P1/P2" in plan and "--field 优先级=<值>" in plan
    assert "处理人：AI 判断，候选人：张三、李四" in plan
    assert "状态：固定值：待处理" in plan and "开了查重" in plan
    out, err = io.StringIO(), io.StringIO()
    assert bb.main(["--project", "nocfg", "--plan"], load_runtime=lambda: rt, runner=FakeLark(), out=out, err=err) == 2
    assert "还没配置多维表格要记录的字段" in err.getvalue()


def test_lark_failure_is_reported(tmp_path):
    class Boom(FakeLark):
        def __call__(self, args):
            if args[:2] == ["base", "+record-upsert"]:
                return 1, json.dumps({"ok": False, "error": {"message": "no permission"}}), ""
            return super().__call__(args)

    code, out, err, _ = run(tmp_path, lark=Boom())
    assert code == 4
    assert "[失败] 写多维表格失败：no permission" in err


MEEGLE_CFG = {
    "fields": [{"field_key": "template", "field_name": "缺陷类型", "value": "1", "label": "用户反馈缺陷"}],
    "ai_fields": [{"field_key": "priority", "field_name": "优先级", "options": [{"id": "0", "name": "P0"}, {"id": "1", "name": "P1"}]},
                  {"field_key": "ver", "field_name": "工单发现版本", "field_type": "work_item_related_select", "options": []}],
}
LINKED = [
    col("问题标题", "text", "report.title"),
    col("优先级", "select", "meegle.field:优先级"),
    col("缺陷类型", "select", "meegle.field:缺陷类型"),
    col("发现版本", "select", "meegle.field:工单发现版本"),
    col("处理人", "user", "meegle.assignee"),
    col("工单", "text", "meegle.url"),
]


class LinkedLark(FakeLark):
    def __call__(self, args):
        if args[:2] == ["contact", "+search-user"]:
            self.calls.append(args)
            return 0, json.dumps({"ok": True, "data": {"users": [{"open_id": "ou_zy", "name": "<h>张永</h>"}]}}), ""
        return super().__call__(args)


def run_linked(tmp_path, share):
    rep = tmp_path / "r.md"
    rep.write_text(REPORT, encoding="utf-8")
    rt = {"trigger_message_id": "om_9", "meegle_index_dir": str(tmp_path / "mi"), "bitable_index_dir": str(tmp_path / "idx"),
          "projects": {"p": {"meegle": MEEGLE_CFG, "bitable": {"columns": LINKED}}}}
    if share is not None:
        sys.modules["bp_common"].write_run_share(rt, "meegle", share)
    lark = LinkedLark()
    out, err = io.StringIO(), io.StringIO()
    code = bb.main(["--project", "p", "--file", str(rep)], load_runtime=lambda: rt, runner=lark, out=out, err=err, now=NOW)
    return code, out.getvalue(), err.getvalue(), lark


def test_meegle_linked_columns_use_values_filled_into_work_item(tmp_path):
    share = {"fields": {"缺陷类型": "用户反馈缺陷", "优先级": "P1", "工单发现版本": "2.4.3"}, "assignee": "张永",
             "title": "【生产】翻页漏单", "url": "https://project.feishu.cn/x/issue/detail/7", "action": "created"}
    code, out, err, lark = run_linked(tmp_path, share)
    assert code == 0, err
    create, = lark.of(["base", "+base-create"])
    fields = {f["name"]: f for f in json.loads(create[create.index("--fields") + 1])}
    assert fields["优先级"]["options"] == [{"name": "P0"}, {"name": "P1"}], "选项用工单配置里的"
    assert fields["缺陷类型"]["options"] == [{"name": "用户反馈缺陷"}]
    assert fields["发现版本"] == {"name": "发现版本", "type": "text"}, "关联版本没有固定选项，建成文本列"
    row, _ = lark.writes()[0]
    assert row["优先级"] == ["P1"] and row["缺陷类型"] == ["用户反馈缺陷"] and row["发现版本"] == "2.4.3"
    assert row["处理人"] == [{"id": "ou_zy"}], "处理人按姓名换成飞书人员"
    assert row["工单"] == "https://project.feishu.cn/x/issue/detail/7"


def test_meegle_linked_columns_skipped_when_no_work_item(tmp_path):
    code, out, err, lark = run_linked(tmp_path, None)
    assert code == 0, err
    row, _ = lark.writes()[0]
    assert set(row) == {"问题标题"}
    assert "这次没有建 / 追加飞书项目工单" in out


def test_long_row_is_passed_as_file(tmp_path):
    """整行 JSON 超过命令行上限时写临时文件，用 @文件 传，并在文件所在目录执行。"""
    seen = {}

    class FileLark(FakeLark):
        def __call__(self, args, cwd=None):
            if args[:2] == ["base", "+record-upsert"] and args[args.index("--json") + 1].startswith("@"):
                seen["row"] = json.loads(Path(cwd, args[args.index("--json") + 1][1:]).read_text(encoding="utf-8"))
                self.calls.append(args)
                return 0, json.dumps({"ok": True, "data": {"record": {"record_id_list": ["rec_big"]}}}), ""
            return super().__call__(args)

    long_report = "## 很长的报告\n\n**结论**：" + "根因在这里 " * 2000 + "\n"
    code, out, err, _ = run(tmp_path, lark=FileLark(), report=long_report)
    assert code == 0, err
    assert len(seen["row"]["结论"]) > 8000
    assert "rec_big" in out


def test_four_section_ticket_format_maps_to_columns():
    """项目自定义的四段式写法（【前置条件】【操作步骤】【实际结果】【预期结果】+ 研发参考）：多维表格的列照样取得到。"""
    body = "\n".join([
        "【前置条件】", "1. 环境：生产", "", "【操作步骤】", "1. 打开工单列表", "2. 点「查看」", "",
        "【实际结果】", "页面没反应", "", "【预期结果】", "进入详情", "",
        "【研发参考】（测试可以不看）", "**原因**：旧页面加载不到新版详情页", "**修复建议**", "1. 加载失败时刷新（`src/router.ts:36`）",
        "**数据依据**：工单 id=1", "**提出人**：张三", "**提出时间**：2026-12-22 10:00", "**代码版本**：master @ abc",
    ])
    v = bb.report_values("点查看没反应", body)
    assert v["report.steps"] == "1. 打开工单列表\n2. 点「查看」"
    assert v["report.conclusion"] == "旧页面加载不到新版详情页"
    assert v["report.fix"].startswith("1. 加载失败时刷新")
    assert v["report.evidence"] == "工单 id=1"
    assert v["report.code_version"] == "master @ abc"
    assert v["report.locations"] == "src/router.ts:36"
