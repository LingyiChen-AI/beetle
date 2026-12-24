"""建飞书项目工单（_shared/bp_meegle.py + create_work_item.py）测试：用假的 meegle CLI，不联网、不真建单。"""
import importlib.util
import io
import json
import os
import re
import sys
import time
from datetime import datetime
from pathlib import Path

SKILLS = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SKILLS / "_shared"))


def _load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


bm = _load(SKILLS / "_shared" / "bp_meegle.py", "bp_meegle_under_test")

CFG = {
    "project_key": "pk1",
    "simple_name": "bot",
    "space_name": "AI 客服",
    "work_item_type": "issue",
    "work_item_type_name": "缺陷",
    "fields": [
        {"field_key": "priority", "field_name": "优先级", "value": "2", "label": "P2"},
        {"field_key": "bug_classification", "field_name": "涉及端", "value": "c1", "label": "客户端"},
    ],
    "assignee": {"user_key": "u_li", "name": "李四"},
    "role": {"role_id": "r5", "role_name": "缺陷开发解决人员"},
}
REQUIRED = [
    {"field_key": "name", "field_type_key": "text"},
    {"field_key": "description", "field_type_key": "multi_text"},
    {"field_key": "priority", "field_type_key": "select"},
    {"field_key": "issue_reporter", "field_name": "报告人", "field_type_key": "multi_user"},
    {"field_key": "bug_classification", "field_name": "涉及端", "field_type_key": "select"},
]
REPORT = "## 售后单重复领取\n\n**复现步骤**\n\n1. 同时点两次领取\n"


def _row(wid, name, closed=False):
    return {"moql_field_list": [
        {"key": "work_item_id", "value": {"long_value": int(wid)}},
        {"key": "name", "value": {"string_value": name}},
        {"key": "archiving_status", "value": {"bool_value": closed}},
        {"key": "work_item_status", "value": {"key_label_value_list": [{"key": "CLOSED" if closed else "OPEN", "label": "关闭" if closed else "待研发认领"}]}},
    ]}


class FakeCli:
    """open_items：[(id, 名称)] 空间里未完成的单；closed：{id: 名称} 已关闭的单；same：一张和报告同名的未完成单。"""

    def __init__(self, same=None, required=REQUIRED, authed=True, open_items=None, closed=None, query_error=False):
        self.calls = []
        self.required, self.authed, self.query_error = required, authed, query_error
        self.open = list(open_items or []) + ([(same, "售后单重复领取")] if same else [])
        self.closed = dict(closed or {})

    def queries(self, kind):
        """kind = open（拉清单）/ status（查单张）。"""
        mark = "`是否完成` = false" if kind == "open" else "`工作项id` ="
        return [a for a in self.calls if a[:2] == ["workitem", "query"] and mark in a[a.index("--mql") + 1]]

    def __call__(self, args):
        self.calls.append(args)
        head = tuple(args[:2])
        if head == ("auth", "status"):
            return {"authenticated": self.authed, "host": "project.feishu.cn"}
        if head == ("user", "me"):
            return {"user_key": "u_me", "name_cn": "我"}
        if head == ("workitem", "query"):
            if self.query_error:
                raise bm.MeegleError("网络不通", bm.EXIT_API)
            mql = args[args.index("--mql") + 1]
            if "`是否完成` = false" in mql:
                return {"data": {"1": [_row(i, n) for i, n in self.open]}}
            m = re.search(r"`工作项id` = (\d+)", mql)
            if m:
                wid = int(m.group(1))
                hit = [_row(i, n) for i, n in self.open if int(i) == wid] + [_row(i, n, True) for i, n in self.closed.items() if int(i) == wid]
                return {"data": {"1": hit}}
            return {"data": {}, "list": None}
        if head == ("workitem", "meta-create-fields"):
            return {"FieldConfList": self.required}
        if head == ("workitem", "meta-roles"):
            return {"list": [{"role_id": "reporter"}, {"role_id": "r5"}]}
        if head == ("workitem", "create"):
            return {"work_item_id": 7001}
        if head == ("comment", "add"):
            return {}
        if head == ("attachment", "+upload"):
            name = Path(args[2]).name
            if name in getattr(self, "fail_upload", ()):
                raise bm.MeegleError("上传超时", bm.EXIT_API)
            return {"file_token": "t", "file_url": f"https://project.feishu.cn/file/{name}", "name": name}
        if head == ("workitem", "update"):
            return {"mcp_result": ""}
        raise AssertionError(f"意外调用 {args}")

    def created_fields(self):
        args = next(a for a in self.calls if a[:2] == ["workitem", "create"])
        return {f["field_key"]: f["field_value"] for f in json.loads(args[args.index("--params") + 1])["fields"]}


def run_main(tmp_path, cli, project=None, extra=(), report=REPORT, file=True):
    rep = tmp_path / "r.md"
    rep.write_text(report, encoding="utf-8")
    proj = project if project is not None else {"record": {"meegle": True}, "meegle": CFG}
    out, err = io.StringIO(), io.StringIO()
    rt = {"projects": {"demo": proj}, "meegle_index_dir": str(tmp_path / "idx"), "trigger_message_id": "om_t1"}
    code = bm.main(["--project", "demo", *(["--file", str(rep)] if file else []), *extra], load_runtime=lambda: rt,
                   client=bm.Client(run=cli), out=out, err=err, now=datetime(2026, 11, 20, 9, 30))
    return code, out.getvalue(), err.getvalue()


def ledger(tmp_path, pk="pk1", cfg=None, project="demo"):
    return bm.Ledger(tmp_path / "idx", project, {**(cfg or CFG), "project_key": pk})


def test_creates_work_item_with_config_fields_reporter_and_assignee(tmp_path):
    cli = FakeCli()
    code, out, err = run_main(tmp_path, cli)
    assert code == 0, err
    assert out.strip() == "已创建飞书项目工单：https://project.feishu.cn/bot/issue/detail/7001"
    f = cli.created_fields()
    assert f["name"] == "售后单重复领取"
    assert f["description"].startswith("**复现步骤**")
    assert (f["priority"], f["bug_classification"]) == ("2", "c1")
    assert json.loads(f["issue_reporter"]) == ["u_me"]
    owners = json.loads(f["role_owners"])
    assert {"role": "r5", "owners": ["u_li"]} in owners and {"role": "reporter", "owners": ["u_me"]} in owners
    # 查重：清单第一次用时拉一次同空间同类型的未完成单；新建的单记进清单
    q = cli.queries("open")
    assert len(q) == 1 and "`pk1`.`issue`" in q[0][-1]
    assert [i["id"] for i in ledger(tmp_path).load()["items"]] == ["7001"]


def test_same_name_appends_comment(tmp_path):
    cli = FakeCli(same=6001)
    code, out, _ = run_main(tmp_path, cli)
    assert code == 0
    assert out.strip() == "已在飞书项目工单 https://project.feishu.cn/bot/issue/detail/6001 追加评论"
    c = next(a for a in cli.calls if a[:2] == ["comment", "add"])
    assert c[c.index("--work-item-id") + 1] == "6001"
    assert "再次复现：2026-11-20 09:30" in c[c.index("--content") + 1]
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)
    assert len(cli.queries("status")) == 1  # 命中后只现查这一张


def test_missing_required_field_is_config_error(tmp_path):
    cli = FakeCli(required=REQUIRED + [{"field_key": "field_x", "field_name": "平台", "field_type_key": "select"}])
    code, _, err = run_main(tmp_path, cli)
    assert code == 2
    assert "平台" in err and "项目」页" in err
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)


def test_not_logged_in_and_not_configured(tmp_path):
    code, _, err = run_main(tmp_path, FakeCli(authed=False))
    assert code == 3 and "去登录" in err
    code, _, err = run_main(tmp_path, FakeCli(), project={"record": {"meegle": True}})
    assert code == 2 and "还没配置飞书项目空间" in err


def test_plan_describes_config():
    s = bm.describe_plan("demo", {"record": {"meegle": True}, "meegle": CFG})
    assert "AI 客服" in s and "缺陷" in s and "李四" in s and "涉及端=客户端" in s
    assert "没有勾选" in bm.describe_plan("demo", {"record": {}})


def test_unauthed_cli_error_maps_to_exit_3(monkeypatch):
    class P:
        returncode = 1
        stdout = b""
        stderr = "Error: not logged in. Run meegle auth login".encode()

    monkeypatch.setattr(bm, "meegle_cmd", lambda: ["meegle"])
    monkeypatch.setattr(bm.subprocess, "run", lambda *a, **k: P())
    try:
        bm.run_cli(["user", "me"])
    except bm.MeegleError as e:
        assert e.code == 3
    else:
        raise AssertionError("应该报未登录")


def _proc(code, out=b"", err=b""):
    return type("P", (), {"returncode": code, "stdout": out, "stderr": err})()


def test_unknown_command_refreshes_login_and_retries(monkeypatch):
    calls = []

    def run(cmd, **k):
        calls.append(cmd[1:])
        if cmd[1:] == ["user", "me"]:
            return _proc(1, err=b'Error: unknown command "user" for "meegle"')
        return _proc(0, out=b'{"authenticated": true}' if cmd[1] == "auth" else b'{"user_key": "u1"}')

    monkeypatch.setattr(bm, "meegle_cmd", lambda: ["meegle"])
    monkeypatch.setattr(bm.subprocess, "run", run)
    assert bm.run_cli(["user", "me"]) == {"user_key": "u1"}
    assert calls == [["user", "me"], ["auth", "status"], ["user", "me", "--refresh"]]


def test_unknown_command_after_retry_is_login_error(monkeypatch):
    monkeypatch.setattr(bm, "meegle_cmd", lambda: ["meegle"])
    monkeypatch.setattr(bm.subprocess, "run",
                        lambda cmd, **k: _proc(0, out=b"{}") if cmd[1] == "auth" else _proc(1, err=b'unknown command "workitem" for "meegle"'))
    try:
        bm.run_cli(["workitem", "create"])
    except bm.MeegleError as e:
        assert e.code == 3 and "去登录" in str(e)
    else:
        raise AssertionError("应该报登录过期")


AI_CFG = {**CFG, "fields": [{"field_key": "template", "value": "t1", "label": "用户反馈缺陷"}],
          "ai_fields": [
              {"field_key": "priority", "field_name": "优先级", "field_type": "select",
               "options": [{"id": "0", "name": "P0"}, {"id": "1", "name": "P1"}, {"id": "2", "name": "P2"}], "fallback": "2"},
              {"field_key": "bug_classification", "field_name": "涉及端", "field_type": "select",
               "options": [{"id": "c1", "name": "客户端"}, {"id": "s1", "name": "服务端"}]},
              {"field_key": "business", "field_name": "业务线", "field_type": "multi_select",
               "options": [{"id": "b1", "name": "质检"}]},
          ]}


def test_ai_fields_map_option_names_to_ids(tmp_path):
    cli = FakeCli()
    proj = {"record": {"meegle": True}, "meegle": AI_CFG}
    code, _, err = run_main(tmp_path, cli, project=proj, extra=["--field", "涉及端=服务端", "--field", "business=质检", "--field", "优先级=p1"])
    assert code == 0, err
    f = cli.created_fields()
    assert (f["priority"], f["bug_classification"], f["template"]) == ("1", "s1", "t1")
    assert json.loads(f["business"]) == [{"option_id": "b1"}], "多选字段传 option_id 对象数组"


def test_multi_select_accepts_several_options():
    opts = [{"id": "t1", "name": "误判存疑(未提交却封存)"}, {"id": "t2", "name": "异常吞原文/缺诊断"}, {"id": "t3", "name": "新旧补丁冲突"}]
    cfg = {"ai_fields": [{"field_key": "tags", "field_name": "标签", "field_type": "multi_select", "options": opts, "optional": True},
                         {"field_key": "plat", "field_name": "平台", "field_type": "multi-select",
                          "options": [{"id": "p1", "name": "淘宝"}, {"id": "p2", "name": "IM"}], "optional": True}]}
    labels = {}
    v = bm.resolve_ai_fields(cfg, {"标签": "误判存疑(未提交却封存)、异常吞原文/缺诊断，新旧补丁冲突、t1", "平台": "淘宝"}, labels)
    assert json.loads(v["tags"]) == [{"option_id": "t1"}, {"option_id": "t2"}, {"option_id": "t3"}], "多个用、或逗号隔开，重复的去掉"
    assert json.loads(v["plat"]) == [{"option_id": "p1"}], "meta-fields 的 multi-select 写法也认"
    assert labels["标签"] == "误判存疑(未提交却封存)、异常吞原文/缺诊断、新旧补丁冲突"
    try:
        bm.resolve_ai_fields(cfg, {"标签": "新旧补丁冲突、不存在的标签"})
        raise AssertionError("应该报不是可选项")
    except bm.MeegleError as e:
        assert "标签=不存在的标签 不是可选项" in str(e)
    assert "可多选，多个用、隔开" in bm._plan_field(cfg["ai_fields"][0], {})


def test_fixed_multi_select_value_converted():
    assert json.loads(bm._fixed_value({"field_key": "tags", "value": '["b1"]', "field_type": "multi_select"})) == [{"option_id": "b1"}]
    assert json.loads(bm._fixed_value({"field_key": "tags", "value": '["b1"]', "field_type": "tree_multi_select"})) == ["b1"]
    assert bm._fixed_value({"field_key": "tags", "value": '["b1"]'}) == '["b1"]', "没有类型的旧配置原样传"


def test_ai_fields_fallback_and_errors(tmp_path):
    proj = {"record": {"meegle": True}, "meegle": AI_CFG}
    # 优先级没传 → 用空间默认值 P2
    cli = FakeCli()
    code, _, err = run_main(tmp_path, cli, project=proj, extra=["--field", "涉及端=客户端", "--field", "业务线=质检"])
    assert code == 0, err
    assert cli.created_fields()["priority"] == "2"
    # 涉及端没传又没有默认值；业务线写了不存在的选项；多传了不认识的字段 → 一次说清楚，不建单
    cli = FakeCli()
    code, _, err = run_main(tmp_path, cli, project=proj, extra=["--field", "业务线=售后", "--field", "平台=淘宝"])
    assert code == 2
    assert "涉及端 没有给值（可选：客户端/服务端）" in err and "业务线=售后 不是可选项" in err and "平台" in err
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)
    code, _, err = run_main(tmp_path, FakeCli(), project=proj, extra=["--field", "坏格式"])
    assert code == 2 and "字段名=选项名" in err


def test_plan_lists_fields_to_judge():
    s = bm.describe_plan("demo", {"record": {"meegle": True}, "meegle": AI_CFG})
    assert "--field 优先级=<P0/P1/P2>" in s and "--field 涉及端=<客户端/服务端>" in s
    assert "字段填写说明" not in s


def test_plan_lists_field_hints():
    fields = [dict(f) for f in AI_CFG["ai_fields"]]
    fields[0]["hint"] = "已经误退款选 P0\n只是慢选 P2"
    s = bm.describe_plan("demo", {"record": {"meegle": True}, "meegle": {**AI_CFG, "ai_fields": fields}})
    name = fields[0].get("field_name") or fields[0]["field_key"]
    assert f"字段填写说明（--field 按这里选）：\n- {name}：\n  已经误退款选 P0\n  只是慢选 P2" in s
    assert s.count("\n- ") == 1, "没写说明的字段不列"


ASSIGN_CFG = {**CFG, "assignee": {"user_key": "u_li", "name": "李四"},
              "assignees": [{"user_key": "u_li", "name": "李四"}, {"user_key": "u_zh", "name": "张三"}],
              "assign_rule": "前端问题给张三，其它给李四"}


def owners_of(cli):
    return json.loads(cli.created_fields()["role_owners"])


def test_assignee_from_candidates(tmp_path):
    proj = {"record": {"meegle": True}, "meegle": ASSIGN_CFG}
    cli = FakeCli()
    code, out, err = run_main(tmp_path, cli, project=proj, extra=["--assignee", "张三"])
    assert code == 0, err
    assert {"role": "r5", "owners": ["u_zh"]} in owners_of(cli)
    assert "[注意]" not in out
    # 不传 → 默认处理人
    cli = FakeCli()
    run_main(tmp_path, cli, project=proj)
    assert {"role": "r5", "owners": ["u_li"]} in owners_of(cli)
    # 名单外 → 改派默认并注明
    cli = FakeCli()
    code, out, _ = run_main(tmp_path, cli, project=proj, extra=["--assignee", "王五"])
    assert code == 0
    assert {"role": "r5", "owners": ["u_li"]} in owners_of(cli)
    assert "「王五」不在候选名单（李四、张三），已改派给默认处理人 李四" in out


def test_plan_shows_candidates_and_rules():
    s = bm.describe_plan("demo", {"record": {"meegle": True}, "meegle": {**ASSIGN_CFG, "priority_rule": "P0：全挂"}})
    assert "李四（默认）、张三" in s and "分派规则：前端问题给张三" in s and "优先级规则：P0：全挂" in s


# ---- 关联工作项字段（如「工单发现版本」）：值是版本工作项的 id，建单时按名称现查 ----

VERSIONS = [("2.4.3", 7172825369), ("2.4.2", 7165839476), ("2.4.10", 7100000001), ("2.3.4", 7137818691)]
REL_CFG = {**CFG, "ai_fields": [
    {"field_key": "field_3d90a0", "field_name": "工单发现版本", "field_type": "work_item_related_select", "options": [], "fallback": None},
]}


class FakeRelCli(FakeCli):
    """在 FakeCli 上加：meta-fields 给出关联类型；查版本类型的 MQL 返回版本列表，查缺陷的 MQL 照旧（同名判重）。"""

    def __init__(self, versions=VERSIONS, **kw):
        super().__init__(**kw)
        self.versions = versions

    def __call__(self, args):
        head = tuple(args[:2])
        if head == ("workitem", "meta-fields"):
            self.calls.append(args)
            return {"list": [{"field_key": "field_3d90a0", "field_type": "workitem_related_select",
                              "related_work_item_info": [{"project_key": "pk1", "work_item_type": "ver_t"}]},
                             {"field_key": "discovery_version", "field_type": "workitem_related_multi_select",
                              "related_work_item_info": [{"project_key": "pk1", "work_item_type": "ver_t"}]}]}
        if head == ("workitem", "query") and "`ver_t`" in args[args.index("--mql") + 1]:
            self.calls.append(args)
            rows = [{"moql_field_list": [{"key": "work_item_id", "value": {"long_value": i}},
                                         {"key": "name", "value": {"string_value": n}}]} for n, i in self.versions]
            return {"data": {"1": rows}}
        return super().__call__(args)


def test_related_field_maps_name_to_work_item_id(tmp_path):
    cli = FakeRelCli()
    proj = {"record": {"meegle": True}, "meegle": REL_CFG}
    code, out, err = run_main(tmp_path, cli, project=proj, extra=["--field", "工单发现版本=V2.4.2"])
    assert code == 0, err
    f = cli.created_fields()
    assert f["field_3d90a0"] == "7165839476"  # 接口要求 field_value 是字符串
    assert "[注意]" not in out and "注意：" not in f["description"]


def test_related_field_falls_back_to_latest_version_with_note(tmp_path):
    proj = {"record": {"meegle": True}, "meegle": REL_CFG}
    # 填了不存在的版本 → 按版本号取最新（2.4.10 比 2.4.3 新），输出和工单描述里都注明
    cli = FakeRelCli()
    code, out, err = run_main(tmp_path, cli, project=proj, extra=["--field", "工单发现版本=2.4.4"])
    assert code == 0, err
    f = cli.created_fields()
    assert f["field_3d90a0"] == "7100000001"
    assert "「工单发现版本」填的「2.4.4」在飞书项目里没有，先填了最新的 2.4.10，请人工核对" in out
    assert "注意：「工单发现版本」填的「2.4.4」" in f["description"]
    # 没传 → 同样填最新
    cli = FakeRelCli()
    code, out, _ = run_main(tmp_path, cli, project=proj)
    assert code == 0 and cli.created_fields()["field_3d90a0"] == "7100000001"
    assert "没有给值" in out


def test_related_field_without_candidates_fails_clearly(tmp_path):
    cli = FakeRelCli(versions=[])
    code, _, err = run_main(tmp_path, cli, project={"record": {"meegle": True}, "meegle": REL_CFG})
    assert code == 2 and "一个都没有" in err
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)


def test_plan_lists_related_candidates_newest_first():
    out, err = io.StringIO(), io.StringIO()
    code = bm.main(["--project", "demo", "--plan"], load_runtime=lambda: {"projects": {"demo": {"record": {"meegle": True}, "meegle": REL_CFG}}},
                   client=bm.Client(run=FakeRelCli()), out=out, err=err)
    assert code == 0, err.getvalue()
    assert "--field 工单发现版本=<2.4.10/2.4.3/2.4.2/2.3.4（关联工作项，填名称；对不上时填最新的）>" in out.getvalue()
    # 不给现查结果时也不报错，只说明怎么填
    assert "关联工作项名称，建单时现查换成 id" in bm.describe_plan("demo", {"record": {"meegle": True}, "meegle": REL_CFG})


def test_fixed_related_version_sent_as_number(tmp_path):
    # 界面里固定选了某个版本：存的是工作项 id 字符串，建单要数字；不现查版本
    cfg = {**CFG, "ai_fields": [], "fields": list(CFG.get("fields") or []) + [
        {"field_key": "field_3d90a0", "field_name": "工单发现版本", "value": "7165839476", "label": "2.4.2",
         "field_type": "workitem_related_select"},
        {"field_key": "discovery_version", "field_name": "发现版本", "value": "[\"7165839476\"]", "label": "2.4.2",
         "field_type": "workitem_related_multi_select"},
    ]}
    cli = FakeRelCli()
    code, _, err = run_main(tmp_path, cli, project={"record": {"meegle": True}, "meegle": cfg})
    assert code == 0, err
    f = cli.created_fields()
    assert f["field_3d90a0"] == "7165839476"
    assert f["discovery_version"] == '["7165839476"]'


def test_optional_fields_skipped_when_not_given(tmp_path):
    # 手动加的选填字段：没给值不报错也不填；给了照常换成 id
    cfg = {**REL_CFG, "ai_fields": REL_CFG["ai_fields"] + [
        {"field_key": "severity", "field_name": "严重程度", "field_type": "select",
         "options": [{"id": "s1", "name": "致命"}], "fallback": None, "optional": True},
        {"field_key": "discovery_version", "field_name": "发现版本", "field_type": "workitem_related_multi_select",
         "options": [], "fallback": None, "optional": True},
    ]}
    proj = {"record": {"meegle": True}, "meegle": cfg}
    cli = FakeRelCli()
    code, _, err = run_main(tmp_path, cli, project=proj, extra=["--field", "工单发现版本=2.4.2"])
    assert code == 0, err
    f = cli.created_fields()
    assert "severity" not in f and "discovery_version" not in f
    cli = FakeRelCli()
    code, _, err = run_main(tmp_path, cli, project=proj, extra=["--field", "工单发现版本=2.4.2", "--field", "严重程度=致命", "--field", "发现版本=2.4.3"])
    assert code == 0, err
    f = cli.created_fields()
    assert f["severity"] == "s1" and f["discovery_version"] == '["7172825369"]'
    assert "严重程度=<致命；选填，不确定就不传>" in bm.describe_plan("demo", proj)


def test_cli_error_compacted_to_one_line():
    raw = """{
  "data": null,
  "error": {"code": "SERVER_CALL_FAILED", "message": "argument arguments.fields[6].field_value must be string, got number"},
  "meta": {"logid": "LOG1"}
}"""
    assert bm._error_line(raw) == "argument arguments.fields[6].field_value must be string, got number（logid LOG1）"
    assert bm._error_line("plain\nerror  text") == "plain error text"


# ---- 自动选最小版本（线上版本）+ 标题格式（智能工单：【用户反馈缺陷】【版本】【平台】简要说明） ----

TITLE_CFG = {**CFG, "fields": [
    {"field_key": "template", "field_name": "缺陷类型", "value": "10047339", "label": "用户反馈缺陷"},
    {"field_key": "priority", "field_name": "优先级", "value": "2", "label": "P2"},
    {"field_key": "bug_classification", "field_name": "涉及端", "value": "c1", "label": "客户端"},
], "ai_fields": [
    {"field_key": "field_pf", "field_name": "平台", "field_type": "select",
     "options": [{"id": "tb", "name": "淘宝"}, {"id": "pdd", "name": "拼多多"}]},
    {"field_key": "field_3d90a0", "field_name": "工单发现版本", "field_type": "work_item_related_select", "options": [], "pick": "min"},
], "title_format": "【{缺陷类型}】【{工单发现版本}】【{平台}】{标题}"}


def test_auto_min_version_and_title_format(tmp_path):
    cli = FakeRelCli()
    proj = {"record": {"meegle": True}, "meegle": TITLE_CFG}
    # AI 传了版本也不用，按版本号取最小的 2.3.4（不是 2.4.10，也不是字符串最小）
    code, out, err = run_main(tmp_path, cli, project=proj, extra=["--field", "平台=拼多多", "--field", "工单发现版本=2.4.3"])
    assert code == 0, err
    f = cli.created_fields()
    assert f["field_3d90a0"] == "7137818691"
    assert f["field_pf"] == "pdd"
    assert f["name"] == "【用户反馈缺陷】【2.3.4】【拼多多】售后单重复领取"
    assert "[注意]" not in out
    # 清单里记的是最终标题，下次同名才对得上
    assert ledger(tmp_path, cfg=TITLE_CFG).load()["items"][0]["name"] == "【用户反馈缺陷】【2.3.4】【拼多多】售后单重复领取"


def test_title_format_strips_prefix_ai_already_wrote(tmp_path):
    labels = {"工单发现版本": "2.4.2", "平台": "淘宝"}
    t = bm.format_title(TITLE_CFG, "【用户反馈缺陷】【2.4.3】【淘宝】授权店铺超过 90 天的订单查不到", labels)
    assert t == "【用户反馈缺陷】【2.4.2】【淘宝】授权店铺超过 90 天的订单查不到"
    # 没有值的字段整段【】去掉；没配格式原样返回
    assert bm.format_title(TITLE_CFG, "标题", {"工单发现版本": "2.4.2"}) == "【用户反馈缺陷】【2.4.2】标题"
    assert bm.format_title(CFG, "【x】标题", {}) == "【x】标题"


def test_plan_says_version_and_title_are_automatic():
    out, err = io.StringIO(), io.StringIO()
    code = bm.main(["--project", "demo", "--plan"], load_runtime=lambda: {"projects": {"demo": {"record": {"meegle": True}, "meegle": TITLE_CFG}}},
                   client=bm.Client(run=FakeRelCli()), out=out, err=err)
    assert code == 0, err.getvalue()
    s = out.getvalue()
    assert "--field 工单发现版本" not in s
    assert "自动填、不用传：工单发现版本（最小版本，当前 2.3.4）" in s
    assert "工单标题按「【{缺陷类型}】【{工单发现版本}】【{平台}】{标题}」自动生成" in s


class FakeStatusCli(FakeRelCli):
    """版本带状态：已结束的历史版本飞书界面里选不到。"""

    def __init__(self, statuses, **kw):
        super().__init__(versions=[(n, i) for n, i, _ in statuses], **kw)
        self.statuses = statuses

    def __call__(self, args):
        if tuple(args[:2]) == ("workitem", "query") and "`ver_t`" in args[args.index("--mql") + 1]:
            self.calls.append(args)
            assert "`状态`" in args[args.index("--mql") + 1]
            rows = [{"moql_field_list": [{"key": "work_item_id", "value": {"long_value": i}},
                                         {"key": "name", "value": {"string_value": n}},
                                         {"key": "work_item_status", "value": {"key_label_value_list": [{"key": k, "label": lb}]}}]}
                    for n, i, (k, lb) in self.statuses]
            return {"data": {"1": rows}}
        return super().__call__(args)


def test_min_version_skips_finished_versions(tmp_path):
    statuses = [("2.4.4", 4, ("Not started", "未开始")), ("2.4.3", 3, ("Not started", "未开始")),
                ("2.4.2", 2, ("Not started", "未开始")), ("2.4.1", 1, ("Finished", "已结束")), ("2.0", 9, ("Finished", "已结束"))]
    cli = FakeStatusCli(statuses)
    code, _, err = run_main(tmp_path, cli, project={"record": {"meegle": True}, "meegle": TITLE_CFG}, extra=["--field", "平台=淘宝"])
    assert code == 0, err
    f = cli.created_fields()
    assert f["field_3d90a0"] == "2"
    assert f["name"] == "【用户反馈缺陷】【2.4.2】【淘宝】售后单重复领取"
    # 全部已结束时不至于没得选：退回全部
    all_done = [(n, i, ("Finished", "已结束")) for n, i, _ in statuses]
    cands = bm.Client(run=FakeStatusCli(all_done)).related_candidates("pk1", "issue", "field_3d90a0")
    assert len(cands) == 5


# ---------- 老单子查重：本机清单 + --candidates + --same-as ----------

REPORT_LOC = "## 翻页后漏单\n\n**修复建议**\n\n1. 改 flows/list.py:120 的翻页条件（flows/list.py:120）\n2. 见 src\\api\\page.ts:33\n"


def candidates(tmp_path, cli):
    return run_main(tmp_path, cli, extra=["--candidates"], file=False)


def test_candidates_lists_open_items_and_syncs_at_most_every_4_hours(tmp_path):
    cli = FakeCli(open_items=[(7100, "【生产】【VOC】标签导出为空"), (7200, "【生产】【FreeClaw】翻页漏单")])
    code, out, err = candidates(tmp_path, cli)
    assert code == 0, err
    assert "共 2 条" in out and "#7200 【生产】【FreeClaw】翻页漏单" in out and "--same-as" in out
    assert out.index("#7200") < out.index("#7100")  # 新的在前
    # 4 小时内再看、再建单都不联网拉清单
    candidates(tmp_path, cli)
    run_main(tmp_path, cli)
    assert len(cli.queries("open")) == 1
    # 过期了才刷新
    lg = ledger(tmp_path)
    d = lg.load()
    d["synced_at"] = time.time() - bm.SYNC_SECONDS - 10
    lg._save(d)
    candidates(tmp_path, cli)
    assert len(cli.queries("open")) == 2


def test_candidates_when_nothing_open(tmp_path):
    code, out, _ = candidates(tmp_path, FakeCli())
    assert code == 0 and "没有未关闭的缺陷" in out


def test_sync_keeps_local_locations_and_drops_closed(tmp_path):
    lg = ledger(tmp_path)
    lg.add("7200", "翻页漏单", ["flows/list.py:120"], "jev-rpa", "2026-11-20 09:30")
    lg.add("7100", "已关的单", [], "jev-rpa", None)
    lg.sync(bm.Client(run=FakeCli(open_items=[(7200, "【生产】翻页漏单（改名了）"), (7300, "别人手工建的")])))
    items = {i["id"]: i for i in lg.load()["items"]}
    assert set(items) == {"7200", "7300"}
    assert items["7200"]["name"] == "【生产】翻页漏单（改名了）" and items["7200"]["where"] == ["flows/list.py:120"]


def test_same_as_open_ticket_appends_comment(tmp_path):
    cli = FakeCli(open_items=[(7200, "翻页漏单（老标题）")])
    code, out, err = run_main(tmp_path, cli, extra=["--same-as", "#7200"], report=REPORT_LOC)
    assert code == 0, err
    assert out.strip() == "已在飞书项目工单 https://project.feishu.cn/bot/issue/detail/7200 追加评论"
    c = next(a for a in cli.calls if a[:2] == ["comment", "add"])
    assert c[c.index("--work-item-id") + 1] == "7200"
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)
    # 指定了老单子就不用拉清单，只查这一张
    assert not cli.queries("open") and len(cli.queries("status")) == 1


def _pngs(tmp_path, *names):
    out = []
    for n in names:
        p = tmp_path / "res" / n
        p.parent.mkdir(exist_ok=True)
        p.write_bytes(b"\x89PNG fake")
        out.append(str(p))
    return out


def _image_args(paths):
    return [x for p in paths for x in ("--image", p)]


def test_images_uploaded_after_create_and_appended_to_description(tmp_path):
    """富文本图片要先有工单 id：先建单 → 逐张上传到 description → 把「原始截图」补进描述。"""
    cli = FakeCli()
    imgs = _pngs(tmp_path, "a.png", "b.jpg")
    code, out, err = run_main(tmp_path, cli, extra=_image_args(imgs))
    assert code == 0, err
    assert out.strip() == "已创建飞书项目工单：https://project.feishu.cn/bot/issue/detail/7001"
    heads = [tuple(a[:2]) for a in cli.calls]
    first_upload = heads.index(("attachment", "+upload"))
    assert heads.index(("workitem", "create")) < first_upload < heads.index(("workitem", "update"))
    ups = [a for a in cli.calls if a[:2] == ["attachment", "+upload"]]
    assert len(ups) == 2
    for a in ups:
        assert a[a.index("--work-item-id") + 1] == "7001"
        assert (a[a.index("--resource-type") + 1], a[a.index("--field-key") + 1]) == ("16", "description")
    upd = next(a for a in cli.calls if a[:2] == ["workitem", "update"])
    f = json.loads(upd[upd.index("--params") + 1])["fields"][0]
    assert f["field_key"] == "description"
    assert f["field_value"].startswith(cli.created_fields()["description"]), "原描述保留在前面"
    assert f["field_value"].endswith("**原始截图**\n\n![截图 1](https://project.feishu.cn/file/a.png)\n\n![截图 2](https://project.feishu.cn/file/b.jpg)")


def test_bad_or_failed_images_only_add_notes(tmp_path):
    cli = FakeCli()
    cli.fail_upload = {"b.png"}
    imgs = _pngs(tmp_path, "a.png", "b.png") + [str(tmp_path / "nope.png")]
    txt = tmp_path / "res" / "log.txt"
    txt.write_text("x", encoding="utf-8")
    code, out, err = run_main(tmp_path, cli, extra=_image_args([*imgs, str(txt), imgs[0]]))
    assert code == 0, err
    assert "已创建飞书项目工单" in out
    assert "截图 b.png 上传失败：上传超时" in out
    assert "nope.png 不存在" in out and "log.txt 不是图片" in out
    ups = [a for a in cli.calls if a[:2] == ["attachment", "+upload"]]
    assert [Path(a[2]).name for a in ups] == ["a.png", "b.png"], "重复的只传一次，不是图片的不传"
    upd = next(a for a in cli.calls if a[:2] == ["workitem", "update"])
    v = json.loads(upd[upd.index("--params") + 1])["fields"][0]["field_value"]
    assert "a.png" in v and "b.png" not in v


def test_all_uploads_failed_skips_description_update(tmp_path):
    cli = FakeCli()
    cli.fail_upload = {"a.png"}
    code, out, _ = run_main(tmp_path, cli, extra=_image_args(_pngs(tmp_path, "a.png")))
    assert code == 0 and "已创建飞书项目工单" in out
    assert not any(a[:2] == ["workitem", "update"] for a in cli.calls)


def test_images_on_existing_ticket_go_into_comment(tmp_path):
    cli = FakeCli(open_items=[(7200, "翻页漏单（老标题）")])
    code, out, err = run_main(tmp_path, cli, extra=["--same-as", "7200", *_image_args(_pngs(tmp_path, "a.png"))], report=REPORT_LOC)
    assert code == 0, err
    up = next(a for a in cli.calls if a[:2] == ["attachment", "+upload"])
    assert up[up.index("--resource-type") + 1] == "14" and "--field-key" not in up
    assert up[up.index("--work-item-id") + 1] == "7200"
    c = next(a for a in cli.calls if a[:2] == ["comment", "add"])
    content = c[c.index("--content") + 1]
    assert "**原始截图**\n\n![截图 1](https://project.feishu.cn/file/a.png)" in content
    assert content.index("原始截图") < content.index("再次复现："), "复现时间仍在最后"
    assert not any(a[:2] in (["workitem", "create"], ["workitem", "update"]) for a in cli.calls)


def test_image_limit(tmp_path):
    cli = FakeCli()
    imgs = _pngs(tmp_path, *[f"{i}.png" for i in range(11)])
    code, out, _ = run_main(tmp_path, cli, extra=_image_args(imgs))
    assert code == 0
    assert "截图有 11 张，只贴了前 9 张" in out
    assert len([a for a in cli.calls if a[:2] == ["attachment", "+upload"]]) == 9


def test_same_as_accepts_link():
    assert bm.parse_same_as("https://project.feishu.cn/bot/issue/detail/7195933861") == "7195933861"
    assert bm.parse_same_as(None) is None


def test_same_as_closed_ticket_creates_new_with_reference(tmp_path):
    cli = FakeCli(closed={7200: "翻页漏单（已修）"})
    lg = ledger(tmp_path)
    lg.add("7200", "翻页漏单（已修）")
    code, out, err = run_main(tmp_path, cli, extra=["--same-as", "7200"], report=REPORT_LOC)
    assert code == 0, err
    assert "[注意] 原单 https://project.feishu.cn/bot/issue/detail/7200 已关闭，重新建了一张" in out
    assert "已创建飞书项目工单：https://project.feishu.cn/bot/issue/detail/7001" in out
    desc = cli.created_fields()["description"]
    assert desc.startswith("复发：原单 https://project.feishu.cn/bot/issue/detail/7200（翻页漏单（已修））已关闭")
    assert not any(a[:2] == ["comment", "add"] for a in cli.calls)
    items = lg.load()["items"]
    assert [i["id"] for i in items] == ["7001"]  # 关掉的移出清单，新单记进来
    assert items[0]["where"] == ["flows/list.py:120", "src/api/page.ts:33"] and items[0]["project"] == "demo"


def test_same_as_unknown_ticket_creates_new_with_note(tmp_path):
    code, out, _ = run_main(tmp_path, FakeCli(), extra=["--same-as", "9999"])
    assert code == 0
    assert "[注意] --same-as 给的工单 9999 在飞书项目里查不到，按新建处理" in out
    assert "已创建飞书项目工单" in out


def test_same_name_closed_in_space_is_recreated_not_commented(tmp_path):
    """清单里同名、但这张单刚被关掉（清单还没刷新）：现查状态发现已关闭，重建。"""
    cli = FakeCli(closed={6001: "售后单重复领取"})
    lg = ledger(tmp_path)
    lg._save({**lg._head(), "synced_at": time.time(), "items": [{"id": "6001", "name": "售后单重复领取"}]})
    code, out, _ = run_main(tmp_path, cli)
    assert code == 0 and "已关闭，重新建了一张" in out
    assert not any(a[:2] == ["comment", "add"] for a in cli.calls)


def test_created_ticket_shows_up_in_candidates_with_location(tmp_path):
    cli = FakeCli()
    run_main(tmp_path, cli, report=REPORT_LOC)
    _, out, _ = candidates(tmp_path, cli)
    assert "#7001 翻页后漏单（位置 flows/list.py:120、src/api/page.ts:33；最近出现 2026-11-20 09:30）" in out


def test_sync_failure_falls_back_to_old_ledger(tmp_path):
    lg = ledger(tmp_path)
    lg.add("7200", "翻页漏单")  # synced_at 还是 0，算过期
    code, out, _ = candidates(tmp_path, FakeCli(query_error=True))
    assert code == 0
    assert "[注意] 工单清单刷新失败，用的是本机旧清单" in out and "#7200 翻页漏单" in out


def test_stale_lock_is_cleared(tmp_path):
    lg = ledger(tmp_path)
    lock = lg.path.with_suffix(".lock")
    lock.parent.mkdir(parents=True, exist_ok=True)
    lock.write_text("", encoding="utf-8")
    old = time.time() - 120
    os.utime(lock, (old, old))
    lg.add("1", "x")
    assert lg.find_name("x")["id"] == "1" and not lock.exists()


class FakePagedCli(FakeCli):
    """真实 MQL 每页最多 50 条：第一页带 session_id 和总数，后面按 page_num 翻。"""

    def __call__(self, args):
        if args[:2] == ["workitem", "query"] and "--params" in args:
            self.calls.append(args)
            p = json.loads(args[args.index("--params") + 1])
            assert p["session_id"] == "s1" and "mql" not in p
            n = p["group_pagination_list"][0]["page_num"]
            return {"data": {"1": [_row(i, nm) for i, nm in self.open[(n - 1) * 50:n * 50]]}}
        d = super().__call__(args)
        if args[:2] == ["workitem", "query"] and "`是否完成` = false" in args[-1]:
            d = {"data": {"1": d["data"]["1"][:50]}, "list": [{"count": len(self.open), "group_infos": [{"group_id": "1"}]}],
                 "session_id": "s1"}
        return d


def test_sync_pages_through_all_open_items(tmp_path):
    cli = FakePagedCli(open_items=[(8000 + k, f"单{k}") for k in range(96)])
    _, out, _ = candidates(tmp_path, cli)
    assert "共 96 条" in out
    assert len(ledger(tmp_path).load()["items"]) == 96
    assert len([a for a in cli.calls if a[:2] == ["workitem", "query"]]) == 2


SCOPED_CFG = {**CFG, "fields": [
    {"field_key": "template", "field_name": "缺陷类型", "value": "10047338", "label": "用户反馈缺陷"},
    {"field_key": "business", "field_name": "业务线", "value": "6abb3c", "label": "FreeClaw"},
]}


def test_scope_from_fixed_business_and_template():
    conds, desc = bm.ledger_scope(SCOPED_CFG)
    assert conds == ["`缺陷类型` = '<id:10047338>'", "`业务线` = '<id:6abb3c>'"]
    assert desc == "缺陷类型=用户反馈缺陷、业务线=FreeClaw"
    # 优先级、涉及端这类会被人改的字段不拿来过滤
    assert bm.ledger_scope(CFG) == ([], "")


def test_scope_from_ai_business_options():
    cfg = {**CFG, "fields": [], "ai_fields": [{"field_key": "business", "field_name": "业务线", "field_type": "business",
                                               "options": [{"id": "voc1", "name": "VOC"}, {"id": "qc1", "name": "质检"}]}]}
    assert bm.ledger_scope(cfg) == (["`业务线` in ('<id:voc1>', '<id:qc1>')"], "业务线=VOC/质检")


def test_ledger_is_per_project_and_sync_uses_scope(tmp_path):
    cli = FakeCli(open_items=[(7200, "翻页漏单")])
    code, out, err = run_main(tmp_path, cli, project={"record": {"meegle": True}, "meegle": SCOPED_CFG}, extra=["--candidates"], file=False)
    assert code == 0, err
    assert "本项目（demo）未关闭的缺陷共 1 条" in out and "范围 缺陷类型=用户反馈缺陷、业务线=FreeClaw" in out
    mql = cli.queries("open")[0][-1]
    assert "`是否完成` = false AND `缺陷类型` = '<id:10047338>' AND `业务线` = '<id:6abb3c>'" in mql
    m = json.loads((tmp_path / "idx" / "projects.json").read_text(encoding="utf-8"))
    d = json.loads((tmp_path / "idx" / m["demo"]).read_text(encoding="utf-8"))
    assert (d["projects"], d["project_key"], d["scope"]) == (["demo"], "pk1", "缺陷类型=用户反馈缺陷、业务线=FreeClaw")
    # 范围配置改了：换一份清单，不等 4 小时就按新范围拉；projects.json 跟着指过去
    run_main(tmp_path, cli, extra=["--candidates"], file=False)
    assert len(cli.queries("open")) == 2 and "AND" not in cli.queries("open")[1][-1]
    m2 = json.loads((tmp_path / "idx" / "projects.json").read_text(encoding="utf-8"))
    assert m2["demo"] != m["demo"]


def test_projects_with_same_scope_share_one_ledger(tmp_path):
    """同一个产品拆成几个仓库登记（woadmin / wobackend ……）：范围一样，共用清单，一边建的单另一边查重看得到。"""
    a = ledger(tmp_path, cfg=SCOPED_CFG, project="woadmin")
    b = ledger(tmp_path, cfg=SCOPED_CFG, project="wobackend")
    other = ledger(tmp_path, cfg=CFG, project="voc")
    assert a.path == b.path and a.path != other.path
    a.add("7001", "翻页漏单", ["admin/list.ts:9"], "woadmin", "2026-12-04 10:00")
    b.touch("7001", ["svc/page.go:30"], "2026-12-04 11:00")
    item = b.find_name("翻页漏单")
    assert item["where"] == ["admin/list.ts:9", "svc/page.go:30"] and item["project"] == "woadmin"
    assert b.load()["projects"] == ["woadmin", "wobackend"]
    assert other.find_name("翻页漏单") is None
    a.register()
    b.register()
    m = json.loads((tmp_path / "idx" / "projects.json").read_text(encoding="utf-8"))
    assert m == {"woadmin": a.path.name, "wobackend": a.path.name}


def test_records_what_was_filled_for_bitable(tmp_path):
    """建单后把实际填的字段值、处理人、链接记到本次运行的共享文件，多维表格「同飞书项目工单」的列读它。"""
    code, out, err = run_main(tmp_path, FakeCli())
    assert code == 0, err
    share = json.loads((tmp_path / "idx" / "runs" / "om_t1.meegle.json").read_text(encoding="utf-8"))
    assert share["action"] == "created"
    assert share["url"] == "https://project.feishu.cn/bot/issue/detail/7001"
    assert share["title"] == "售后单重复领取"
    assert share["fields"], share


def test_tree_select_options_match_full_path_or_leaf():
    """树形（级联）字段：客户端把选项展开成「父级 › 子级」；AI 写全路径（分隔符随意）或只写不重名的末级名字都能对上，传叶子 id。"""
    opts = [{"id": "l1", "name": "平台与三方黑盒适配 › 平台DOM/组件库/灰测店铺差异"},
            {"id": "l2", "name": "程序功能/逻辑缺陷 › 状态判断错误"},
            {"id": "l3", "name": "其他 › 状态判断错误"},
            {"id": "l4", "name": "非有效缺陷"}]
    m = bm.match_option
    assert m(opts, "平台与三方黑盒适配 › 平台DOM/组件库/灰测店铺差异")["id"] == "l1"
    assert m(opts, "平台与三方黑盒适配/平台DOM/组件库/灰测店铺差异")["id"] == "l1"
    assert m(opts, "平台与三方黑盒适配 > 平台DOM/组件库/灰测店铺差异")["id"] == "l1"
    assert m(opts, "平台DOM/组件库/灰测店铺差异")["id"] == "l1", "末级不重名时只写末级也行"
    assert m(opts, "状态判断错误") is None, "末级重名时必须写全路径"
    assert m(opts, "其他/状态判断错误")["id"] == "l3"
    assert m(opts, "非有效缺陷")["id"] == "l4"
    assert m(opts, "l2")["id"] == "l2"
    cfg = {"ai_fields": [{"field_key": "nature", "field_name": "缺陷性质", "field_type": "tree_select", "options": opts, "optional": True},
                         {"field_key": "natures", "field_name": "多性质", "field_type": "tree_multi_select", "options": opts, "optional": True}]}
    v = bm.resolve_ai_fields(cfg, {"缺陷性质": "平台DOM/组件库/灰测店铺差异", "多性质": "非有效缺陷"})
    assert v == {"nature": "l1", "natures": json.dumps(["l4"])}, "单选传叶子 id，树形多选传 id 数组"
