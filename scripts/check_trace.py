"""Offline viewer checks using real CLI stderr, without passing logs through the shell."""
from pathlib import Path
import subprocess
import sys
import unittest

VIEWER = Path(__file__).with_name("trace.py")


def view(*args, log=""):
    return subprocess.run([sys.executable, VIEWER, *args], input=log, capture_output=True,
                          text=True, check=True).stdout


class Timeline(unittest.TestCase):
    def test_filters_do_not_replay_stdout_or_implicitly_show_payloads(self):
        log = ('unrelated stdout\n'
               'level=TRACE target=toma::payload run=1 step=3 event=answer data="body"\n'
               'level=DEBUG target=toma::tool run=1 step=3 event=tool_started tool=lookup route=native\n'
               'level=DEBUG target=toma::tool run=2 step=3 event=tool_started tool=other route=native\n'
               'level=TRACE target=toma::payload run=1 step=3 event=prompt data=not-json\n')
        self.assertEqual(view("--run", "1", log=log), "[运行1 步骤3] 开始调用 lookup（本地工具）\n")
        self.assertEqual(view("--step", "2", "--payload", log=log), "")
        self.assertEqual(view("--run", "1", "--payload", log=log).count("body"), 1)

    def test_real_plan_trace(self):
        timeline = view("--demo", "plan")
        self.assertIn("候选 Skill #1  orders", timeline)
        skills = view("--demo", "plan", "--focus", "skill")
        self.assertIn("已激活 orders", skills)
        self.assertNotIn("开始调用", skills)
        self.assertIn("已激活 orders", timeline)
        self.assertIn("开始调用 order_status", timeline)
        self.assertIn("完成 2/2", timeline)
        self.assertNotIn("加载订单查询规则", timeline)
        self.assertNotIn("订单 7 发货了吗", timeline)
        step = view("--demo", "plan", "--payload", "--step", "2")
        self.assertIn("加载订单查询规则", step)
        self.assertIn("计划项 #1  进行中", step)
        self.assertNotIn("步骤3", step)


if __name__ == "__main__":
    unittest.main()
