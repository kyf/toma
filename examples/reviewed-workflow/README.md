# 教师审核后再交付反馈

学生提交练习，模型产生一句反馈。应用先检查输出类型，暂存候选结果，等教师审核通过才允许学生读取。示例使用固定模型回复和模拟的教师决定，不需要网络或凭证。

```bash
cargo run --locked -p toma-storage-sqlite --example reviewed-workflow
```

预期输出如下。

```text
WaitingApproval revision=5
approved revision=6 feedback="Use the past tense here."
```

[示例](main.rs)创建的流程只有一个模型节点和一个末尾审批节点。模型调用与最终输出校验各消耗一个运行步骤。审批决定只增加修订号。重开 SQLite 后使用没有剩余回复的模型，证明审批和交付不依赖再次生成。

1. 用 `AgentTemplate::with_workflow` 绑定 `WorkflowStep::Approval` 结尾的计划，固定版本并通过动作检查点运行。
2. 收到 `WorkflowPhase::WaitingApproval` 后停止推进。`WorkflowReport.output` 仍为空。由受信宿主保管审核人看到的完整快照。
3. 调用 `review_workflow_output` 提交决定。实际应用必须验证审核人的身份、角色、课程权限和所审内容。未获授权时返回 `Err(Error::Denied)`。只有已授权的明确否决才能返回 `Ok(ApprovalDecision::Reject)`。
4. 批准后单独调用 `read_workflow_output`。提交回执丢失时先重读记录，以持久化阶段和修订号为准。

本例为审批和交付预留十分钟。实际期限同时受模板和实例池限制，重启不会重新计时。审批只控制反馈交付，不能批准外部写入。参见[协议](../../docs/architecture/workflow.md)与[并发和重启测试](../../integrations/storage/sqlite/tests/workflows/approval.rs)。
