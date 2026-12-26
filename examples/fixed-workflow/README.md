# 固定工作流与订单分流

运行 `cargo run --locked -p toma --example fixed-workflow`。示例使用本地 Echo 回传订单编号，Rust 工具按当前身份查验订单并选择分流建议。没有创建订单，也没有批准任何写入。

```text
order-7 4 steps "route=review"
order-8 4 steps "route=standard"
```

[示例源码](main.rs)通过 `Agent::builder(...).strategy(workflow)` 绑定流程。两笔订单都经历模型、查询、建议和最终交付四个动作。条件判断只选择代码中预设的节点，不单独消耗步骤。分支执行完毕后回到共同的后续步骤，只有全部执行完成，最后一个结果才会进入输出校验。

## 设计可控的流程

- `WorkflowStep::Tool` 由宿主指定名称。参数可取 `WorkflowInput::Fixed` 常量，也可用 `Previous` 传递上一步的 JSON 值。第一步的 Previous 是用户输入字符串。模型返回的 JSON 文本仍是字符串，需要时通过专用工具解析、验证。接触业务数据的工具应独立核对主体与数据权限。
- `Branch` 读取上一步结果对象的顶层布尔字段。缺失、空值和字符串均会失败。影响授权或审批的判断必须取自受信业务规则，不能把模型分类当作批准。两个分支都必须非空。把必经校验放在分支之后。
- `Model` 不提供可选工具声明，模型主动提出工具调用会触发协议错误。流式预览只报告元数据。模型仍能看到当前历史中的工具调用与结果，宿主应在交付给模型前裁剪敏感数据。
- `Approval` 只允许放在最外层末尾。所有分支完成后，宿主针对同一份已验证的结果审批。带此节点的流程必须显式持久化，见[教师审核示例](../reviewed-workflow/README.md)。
- Runtime 对真实动作执行白名单、策略、沙盒绑定、预算和输出检查。需要写入时使用显式的 [Write 节点](../write-workflow/README.md)，由宿主绑定经授权的 WriteTool。不要将写入逻辑注册为普通工具。

## 范围与复验

首版是嵌入式 Rust 策略，共计最多 128 个节点，条件最多嵌套 8 层。现有上下文预算按完整工具调用和结果配对计量，因此每条路径最多有一个模型节点。本例直接用 `strategy(...)` 绑定内存策略。需要持久化时使用[显式工作流模板](../pinned-workflow/README.md)，恢复时核对宿主提供的完整流程。在模型和工具之间重启参见[动作恢复示例](../resumable-workflow/README.md)。尚不支持用 TOML 定义流程。

运行 `cargo test --locked -p toma --test workflow`，检查[顺序、关联、预算、分支、撤权、权限与预览边界](../../crates/toma/tests/workflow.rs)。
