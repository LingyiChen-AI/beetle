"""把 reports/ 下的报告写进飞书多维表格（一行，以机器人主人的用户身份）。

  python record_bitable.py --project <项目名> --file reports/<文件>.md [--field 列名=值 ...] [--link 名称=链接 ...]
  python record_bitable.py --project <项目名> --plan

表格、各列来源、查重开关取运行时配置（BEETLE_RUNTIME）里项目的 bitable 段。
成功打印「已写入飞书多维表格：<链接>」或「已更新飞书多维表格里的同名记录（第 N 次出现）：<链接>」。
退出码：0 成功；2 参数 / 配置 / 报告格式不对；4 lark-cli 调用失败。逻辑在 _shared/bp_bitable.py。
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "_shared"))
from bp_common import load_runtime  # noqa: E402
import bp_bitable  # noqa: E402

if __name__ == "__main__":
    sys.exit(bp_bitable.main(load_runtime=load_runtime))
