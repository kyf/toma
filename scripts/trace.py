"""View Toma stderr as a live timeline. Ignore unrelated lines and never run log content."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

DEMOS = {
    "plan": ("toma", "plan-trace"),
    "skills": ("toma-wasmtime", "progressive-skills"),
    "orders": ("toma", "order-lookup"),
    "events": ("toma-storage-sqlite", "event-batch"),
    "worker": ("toma-storage-sqlite", "event-worker"),
    "workflow": ("toma-storage-sqlite", "resumable-workflow"),
}
MESSAGES = {
    "run_started": "开始运行",
    "schedule_started": "调度策略 {strategy}，最多 {max_steps} 步，策略检查 {policies} 项",
    "decision": "{trigger} → {action}，本步后剩余 {remaining} 步，队列中另有 {queued} 项",
    "admitted": "动作通过初检，检查策略 {policies} 项",
    "decision_failed": "决策失败 {code}",
    "skill_setup": "Skill 配置  常驻 {always}，按需 {on_demand}，本次指定 {selected}",
    "skill_menu": "Skill 菜单  可激活 {activatable}，可读资源 {resources}，可执行脚本 {scripts}",
    "skill_matches": "检索命中 {matched} 项，返回 {count} 项",
    "skill_rank": "候选 Skill #{rank}  {skill}，匹配分 {score}",
    "skill_loading": "加载 Skill  {source}，{mode}",
    "skill_injected": "已激活 {skill}，指令增加 {added_bytes} 字节，共激活 {active} 项",
    "skill_load_failed": "Skill 加载失败 {code}",
    "skill_rejected": "拒绝激活 Skill  {reason}",
    "resource_read": "读取 {skill} 的资源 {resource}，共 {bytes} 字节",
    "script_approved": "脚本 {skill}/{script} 通过审批，将检查沙盒调用权限",
    "script_return": "沙盒脚本返回 {status}，耗时 {elapsed_us} µs",
    "skill_script_denied": "脚本审批拒绝",
    "model_request": "请求模型  历史 {turns} 条，可用工具 {tools} 个",
    "model_response": "模型返回  工具请求 {calls} 个，耗时 {elapsed_ms} ms",
    "tool_offered": "向模型提供工具 #{index}  {tool}（{source}）",
    "offers_omitted": "另有 {count} 项工具名已省略",
    "tool_matches": "工具检索命中 {matched} 项，选中 {selected} 项",
    "tool_rank": "候选工具 #{rank}  {tool}，匹配分 {score}",
    "tool_started": "开始调用 {tool}（{route}）",
    "tool_finished": "调用完成 {tool}，耗时 {elapsed_us} µs",
    "tool_failed": "工具失败 {tool}  {code}，耗时 {elapsed_us} µs",
    "tool_interrupted": "调用中断 {tool}，已用 {elapsed_us} µs",
    "tool_rejected": "工具请求被拒绝  {reason}",
    "policy_denied": "策略拒绝动作 {action}",
    "batch_scheduled": "安排 {calls} 个调用，并发上限 {parallelism}（{reason}）",
    "group_started": "发起并发组  本组 {count} 项，排队 {queued} 项",
    "group_aborted": "并发组中止 {code}，本组结果未写入历史",
    "group_joined": "并发组成功，按提议顺序汇总 {count} 项",
    "plan_validated": "计划通过校验，共 {items} 项",
    "plan_published": "计划已发布  完成 {completed}/{items}，进行中 {active}，待办 {pending}",
    "plan_item": "计划项 #{index}  {status}",
    "plan_rejected": "计划校验失败  {reason}",
    "plan_sink_failed": "计划接收方返回错误 {code}",
    "worker_waiting": "等待唤醒",
    "worker_awake": "收到唤醒信号",
    "worker_stopped": "消费结束  {reason}",
    "scan_started": "扫描事件  每页上限 {limit}，续页 {resumed}",
    "scan_ready": "待投递 {queued} 项，请求并发 {requested}，租户上限 {tenant_limit}，实际并发上限 {parallelism}",
    "delivery_started": "开始投递第 {item} 项，版本 {revision}",
    "delivery_committed": "第 {item} 项已提交，版本 {revision}，运行结果 {status}",
    "delivery_failed": "第 {item} 项投递失败 {code}",
    "batch_finished": "本页已尝试 {attempts} 项，下一步 {next}",
    "checkpoint_claimed": "已认领 {kind} 版本 {revision}，动作 {action}",
    "checkpoint_yield": "本次动作完成，等待保存检查点",
    "checkpoint_saved": "检查点已保存  版本 {revision}，状态 {phase}，下一动作 {next}",
    "output_validated": "输出已校验，等待审批 {awaiting_approval}",
    "steps_exhausted": "达到步数上限 {limit}",
    "run_failed": "运行未完成  {code}",
    "run_ended": "本次运行结束  {status}，耗时 {elapsed_ms} ms",
}
WORDS = {
    "user": "用户输入", "tool_request": "工具请求", "tool_result": "工具返回",
    "model_answer": "模型答复", "Model": "请求模型", "Tool": "执行工具",
    "Complete": "校验输出", "Write": "申请写入", "independent_reads": "独立只读调用",
    "parallel_disabled": "未开启并发", "instance_control": "实例控制要求串行",
    "not_all_parallel_reads": "包含未登记为可并发只读的工具",
    "InProgress": "进行中", "Completed": "已完成", "Pending": "待办",
    "true": "是", "false": "否", "page": "下一页", "rescan": "重新扫描", "wait": "等待",
    "Always": "常驻", "Explicit": "显式选择", "OnDemand": "按需",
    "Paused": "已暂停", "Failed": "失败", "Ready": "就绪", "ok": "成功",
    "TimedOut": "超时", "Cancelled": "已取消", "WaitingApproval": "等待审批",
    "drained": "队列已清空", "cancelled": "已取消", "registered": "已注册", "catalog": "目录",
    "Some(Model)": "请求模型", "Some(Tool)": "执行工具", "Some(Complete)": "校验输出",
    "Some(Write)": "申请写入", "None": "无", "not_offered": "工具未开放",
    "not_in_latest_matches": "不在最近一次检索结果中", "multiple_active_steps": "存在多个进行中的步骤",
    "invalid_or_duplicate_step": "步骤无效或重复", "size_limit": "超出长度限制",
    "tool_loop": "工具循环", "custom": "自定义", "native": "本地工具",
    "parallel_read": "并发读取", "plan": "更新计划", "discovery": "检索工具",
}
CONTENT = {"prompt": "提示词", "tool_call": "调用参数", "tool_result": "工具返回",
           "answer": "最终答复", "write_arguments": "写入参数"}


def render(line, *, run=None, step=None, payload=False, focus=None):
    head, _, data = line.rstrip("\n").partition(" data=")
    if not re.fullmatch(r"level=[A-Z]+ target=toma::[a-z_]+(?: [a-z_]+=[\w.*()\-+\[\]]*)+", head):
        return None
    fields = dict(pair.split("=", 1) for pair in head.split())
    if run is not None and fields.get("run") != str(run):
        return None
    if step is not None and fields.get("step") != str(step):
        return None
    if focus and fields["target"] != "toma::" + focus:
        return None
    event = fields.get("event")
    tag = " ".join(f"{title}{fields[k]}" for k, title in
                   [("batch", "批次"), ("run", "运行"), ("step", "步骤")] if k in fields)
    if fields["target"] == "toma::payload":
        if not payload or event not in CONTENT or len(data) > 32768:
            return None
        try:
            value = json.loads(data)
        except (ValueError, RecursionError):
            return None
        # Keep JSON escaping for control characters, including embedded newlines.
        message = CONTENT[event] + "  " + json.dumps(value, ensure_ascii=False)
    elif event in MESSAGES:
        for key in ("strategy", "trigger", "action", "reason", "status", "route", "mode",
                    "resumed", "awaiting_approval", "next", "phase", "source"):
            if key in fields:
                fields[key] = WORDS.get(fields[key], fields[key])
        try:
            message = MESSAGES[event].format_map(fields)
        except KeyError:
            return None
    elif fields["level"] in ("ERROR", "WARN") and event:
        message = f"{event} {fields.get('code', '')}"
    else:
        return None
    return f"[{tag or '调度'}] {message}"


def show(lines, args):
    for line in lines:
        text = render(line, run=args.run, step=args.step, payload=args.payload, focus=args.focus)
        if text:
            print(text, flush=True)


def main():
    parser = argparse.ArgumentParser(description="以中文时间线查看 Toma 标准错误日志。默认从标准输入读取。")
    parser.add_argument("--demo", choices=DEMOS, help="运行指定离线示例")
    parser.add_argument("--focus", choices=["skill", "tool", "plan", "scheduler", "model", "payload"],
                        help="仅显示指定模块，查看正文需同时指定 --payload")
    parser.add_argument("--run", type=int, help="仅查看指定运行编号")
    parser.add_argument("--step", type=int, help="仅查看指定步骤")
    parser.add_argument("--payload", action="store_true", help="显示脱敏后的正文，仍可能含业务数据")
    args = parser.parse_args()
    if args.focus == "payload" and not args.payload:
        parser.error("查看正文需指定 --payload")
    if not args.demo:
        show(sys.stdin, args)
        return 0
    package, example = DEMOS[args.demo]
    spec = "flow=trace" + (",payload=trace" if args.payload else "")
    with subprocess.Popen(
        ["cargo", "run", "--locked", "--quiet", "-p", package, "--example", example],
        cwd=Path(__file__).resolve().parents[1], env=dict(os.environ, TOMA_LOG=spec),
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, encoding="utf-8",
        errors="replace",
    ) as child:
        show(child.stderr, args)
        status = child.wait()
    if status:
        print(f"示例失败，请单独运行 cargo run --locked -p {package} --example {example} 查看错误。", file=sys.stderr)
    return status


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:
        # A pager can stop reading before the end of a trace.
        with open(os.devnull, "w") as sink:
            os.dup2(sink.fileno(), sys.stdout.fileno())
