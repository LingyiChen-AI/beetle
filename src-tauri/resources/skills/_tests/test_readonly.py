"""分身只读模式（BEETLE_READONLY=1）测试：写操作在脚本统一入口被拦，读操作不受影响。不碰真实飞书 / 网络。"""
import sys
from pathlib import Path

import pytest

SKILLS = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SKILLS / "_shared"))

import bp_common  # noqa: E402
import bp_issue  # noqa: E402
import bp_meegle  # noqa: E402


@pytest.mark.parametrize("args", [
    ["docs", "+update", "--doc", "x"],
    ["docs", "+create"],
    ["mail", "+send"],
    ["base", "+record-upsert"],
    ["task", "+create"],
    ["drive", "+upload"],
    ["calendar", "+delete"],
    ["sheets", "+cells-set"],
    ["api", "POST", "/open-apis/x"],
])
def test_write_commands_blocked_when_readonly(monkeypatch, args):
    monkeypatch.setenv("BEETLE_READONLY", "1")
    with pytest.raises(SystemExit) as e:
        bp_common.lark_cli(args)
    assert "分身只读模式：不能执行写操作" in str(e.value)


@pytest.mark.parametrize("args", [
    ["docs", "+fetch", "--doc", "x"],
    ["im", "+messages-mget"],
    ["im", "+chat-messages-list"],
    ["base", "+record-list"],
    ["base", "+record-search"],
    ["base", "+field-list"],
    ["contact", "+search-user"],
    ["api", "GET", "/open-apis/x"],
    ["mail", "user_mailbox.messages", "list", "--user-mailbox-id", "me"],
])
def test_read_commands_not_flagged(args):
    assert not bp_common.is_write_lark(args)


@pytest.mark.parametrize("args", [
    ["im", "+foo-approve"],
    ["im", "messages", "recall"],
    ["im", "pin"],
    ["mail", "+watch"],
    ["base", "+base-create"],
    ["base", "+field-create"],
    ["base", "+record-share-link-create"],
    ["docs", "+whatever"],
])
def test_unknown_or_write_verbs_are_writes(args):
    """fail-closed：不在读白名单里的一律判写。"""
    assert bp_common.is_write_lark(args)


def _literal_lark_calls():
    """扫 skills 目录里脚本里写死的 lark-cli 调用：["域", "+shortcut"…]。"""
    import re
    pat = re.compile(r'\[\s*"(im|contact|base|docs|task|drive|mail|calendar|sheets|wiki)",\s*"(\+[\w-]+)"')
    found = set()
    for f in SKILLS.rglob("*.py"):
        if "_tests" in f.parts:
            continue
        found.update(pat.findall(f.read_text(encoding="utf-8")))
    return found


# 脚本里实际用到的 lark-cli 调用，必须明确归类，新增调用没归类时测试失败，提醒补白名单 / 写拦截。
KNOWN_READ_CALLS = {("im", "+messages-mget"), ("im", "+chat-messages-list"), ("contact", "+search-user"),
                    ("base", "+field-list"), ("base", "+record-search"), ("docs", "+fetch")}
KNOWN_WRITE_CALLS = {("docs", "+update"), ("base", "+base-create"), ("base", "+field-create"),
                     ("base", "+record-share-link-create"), ("base", "+record-upsert"), ("task", "+create")}


def test_every_script_lark_call_is_classified_correctly():
    found = _literal_lark_calls()
    assert found, "没扫到任何调用，正则可能失效"
    unknown = found - KNOWN_READ_CALLS - KNOWN_WRITE_CALLS
    assert not unknown, f"新增的 lark-cli 调用没归类：{unknown}"
    for d, c in found & KNOWN_READ_CALLS:
        assert not bp_common.is_write_lark([d, c]), (d, c)
    for d, c in found & KNOWN_WRITE_CALLS:
        assert bp_common.is_write_lark([d, c]), (d, c)


@pytest.mark.parametrize("cls,method,args", [
    ("GitHub", "create_issue", ("t", "b")),
    ("GitHub", "comment", ({"number": 1}, "b")),
    ("GitHub", "close_issue", (1,)),
    ("Gitee", "create_issue", ("t", "b")),
    ("Gitee", "comment", ({"number": 1}, "b")),
    ("Gitee", "close_issue", (1,)),
    ("Gitee", "ensure_label", ()),
])
def test_issue_provider_write_methods_blocked(monkeypatch, cls, method, args):
    monkeypatch.setenv("BEETLE_READONLY", "1")

    class NoHttp:
        def request(self, *a, **k):
            raise AssertionError("只读模式下不该发请求")

    obj = getattr(bp_issue, cls).__new__(getattr(bp_issue, cls))
    obj.http = NoHttp()
    with pytest.raises(SystemExit):
        getattr(obj, method)(*args)


def test_write_not_blocked_without_env(monkeypatch):
    monkeypatch.delenv("BEETLE_READONLY", raising=False)
    bp_common.require_writable("x")  # 不抛
    monkeypatch.setenv("BEETLE_READONLY", "1")
    with pytest.raises(SystemExit):
        bp_common.require_writable("x")


class _NeverCalled:
    def find_open_issue(self, title):
        raise AssertionError("只读模式下不该碰 provider")


def test_record_issue_blocked_when_readonly(monkeypatch):
    monkeypatch.setenv("BEETLE_READONLY", "1")
    with pytest.raises(SystemExit) as e:
        bp_issue.record_issue(_NeverCalled(), "t", "b")
    assert "分身只读模式" in str(e.value)


def test_meegle_create_and_comment_blocked_when_readonly(monkeypatch):
    monkeypatch.setenv("BEETLE_READONLY", "1")

    def run(args):
        raise AssertionError("只读模式下不该调 meegle")

    client = bp_meegle.Client(run=run) if hasattr(bp_meegle, "Client") else None
    if client is None:
        pytest.skip("找不到 meegle 客户端类")
    with pytest.raises(SystemExit):
        client.create("pk", "issue", [])
    with pytest.raises(SystemExit):
        client.comment("pk", "1", "x")
