"""建飞书项目工单（_shared/bp_meegle.py + create_work_item.py）测试：用假的 meegle CLI，不联网、不真建单。"""
import importlib.util
import io
import json
import sys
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


class FakeCli:
    def __init__(self, same=None, required=REQUIRED, authed=True):
        self.calls = []
        self.same, self.required, self.authed = same, required, authed

    def __call__(self, args):
        self.calls.append(args)
        head = tuple(args[:2])
        if head == ("auth", "status"):
            return {"authenticated": self.authed, "host": "project.feishu.cn"}
        if head == ("user", "me"):
            return {"user_key": "u_me", "name_cn": "我"}
        if head == ("workitem", "query"):
            if not self.same:
                return {"data": {}, "list": None}
            return {"data": {"1": [{"moql_field_list": [{"key": "work_item_id", "value": {"long_value": self.same}}]}]}}
        if head == ("workitem", "meta-create-fields"):
            return {"FieldConfList": self.required}
        if head == ("workitem", "meta-roles"):
            return {"list": [{"role_id": "reporter"}, {"role_id": "r5"}]}
        if head == ("workitem", "create"):
            return {"work_item_id": 7001}
        if head == ("comment", "add"):
            return {}
        raise AssertionError(f"意外调用 {args}")

    def created_fields(self):
        args = next(a for a in self.calls if a[:2] == ["workitem", "create"])
        return {f["field_key"]: f["field_value"] for f in json.loads(args[args.index("--params") + 1])["fields"]}


def run_main(tmp_path, cli, project=None, extra=()):
    rep = tmp_path / "r.md"
    rep.write_text(REPORT, encoding="utf-8")
    proj = project if project is not None else {"record": {"meegle": True}, "meegle": CFG}
    out, err = io.StringIO(), io.StringIO()
    code = bm.main(["--project", "demo", "--file", str(rep), *extra], load_runtime=lambda: {"projects": {"demo": proj}},
                   client=bm.Client(run=cli), out=out, err=err, now=datetime(2026, 11, 20, 9, 30))
    return code, out.getvalue(), err.getvalue()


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
    # 查重用的是同空间同类型、按名称精确匹配
    q = next(a for a in cli.calls if a[:2] == ["workitem", "query"])
    assert "`pk1`.`issue`" in q[-1] and "'售后单重复领取'" in q[-1]


def test_same_name_appends_comment(tmp_path):
    cli = FakeCli(same=6001)
    code, out, _ = run_main(tmp_path, cli)
    assert code == 0
    assert out.strip() == "已在飞书项目工单 https://project.feishu.cn/bot/issue/detail/6001 追加评论"
    c = next(a for a in cli.calls if a[:2] == ["comment", "add"])
    assert c[c.index("--work-item-id") + 1] == "6001"
    assert "再次复现：2026-11-20 09:30" in c[c.index("--content") + 1]
    assert not any(a[:2] == ["workitem", "create"] for a in cli.calls)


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


def test_titles_with_quotes_skip_dedupe(tmp_path):
    c = bm.Client(run=FakeCli(same=1))
    assert c.find_same_name("pk", "issue", "it's broken") is None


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
    assert json.loads(f["business"]) == ["b1"]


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
    # 查同名按最终标题查
    q = [a for a in cli.calls if a[:2] == ["workitem", "query"] and "`issue`" in a[-1]]
    assert q and "'【用户反馈缺陷】【2.3.4】【拼多多】售后单重复领取'" in q[0][-1]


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
