# 退货资格查询

模拟商店约定，送达后第 0 至 7 天可申请退货。顾客在第 5 天询问资格。[示例](main.rs)使用确定性模型走完一次 ToolLoop，在 Wasmtime 中实际执行[判断脚本](returns/scripts/within_window.wat)。没有下单或退款操作。

从仓库根目录运行以下命令。

```bash
cargo run --locked -p toma-wasmtime --example progressive-skills
```

预期输出为 `skill=returns eligible=true steps=10`。五次模型决策、四次工具调用和一次交付各计一步。示例在模型请求处检查可见内容，任一条件不满足会失败。

| 步骤 | 模型发出的请求 | 下一次模型请求中发生的变化 |
| --- | --- | --- |
| 检索 | `skill_search({"query":"return"})` | 返回名称和描述，正文仍未加载 |
| 激活 | `skill_activate({"skill":"returns"})` | [正文](returns/SKILL.md)进入指令，工具列表出现可用的资料和脚本入口 |
| 阅读 | `skill_read_resource({"skill":"returns","resource":"window"})` | [商店规则](returns/references/window.md)作为工具结果返回 |
| 计算 | `skill_run_script({"skill":"returns","script":"within_window","arguments":{"value":5}})` | 已审核的 Wasm 模块返回 1，表示符合示例条件 |

宿主启动时核对脚本字节与编译时的版本，绑定无导入的 Wasmtime 模块，设置 500 单位 fuel 和 64 KiB 线性内存限制。示例审批只允许 support 主体和这份固定输入。接业务系统时，天数应由可信的订单时间计算，仍需逐笔验证用户权限。规则和参数仅用于演示。

[接入指南](../../docs/guides/README.md)第 38 节说明三种激活方式和可选权限。[运行时测试](../../crates/toma/tests/progressive_skills.rs)覆盖目录延迟读取、会话隔离、撤权和脚本拒绝路径。要验证固定 Docker 镜像中的脚本，参见[编程业务验收](../business-acceptance/README.md)。
