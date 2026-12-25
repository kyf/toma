# 教育助手核对课程原文

运行 `cargo run --locked -p toma --example lesson-evidence`。示例只使用内存片段和离线模型。

```text
Evaporation turns liquid into gas. [physics/v2/water]
```

[程序](main.rs)在同一学生、会话和复习用途下登记两个版本，当前授权仅读取 v2。宿主先按问题检索，再把本次结果绑定到只读 Rust 工具。工具不接受模型传入身份、用途或资源路径。模型从实际工具结果中选出引用。Runtime 通过结构化输出契约验证选择，宿主交付前再次核对并取回原文。

可以在[SDK 测试](../../crates/toma/tests/knowledge.rs)中查看拒绝未选中片段、旧版本、额外字段、重复引用和中途撤权的行为。对真实服务还需审核模型能否接收这些数据，以及如何保护工具结果和历史。引用本身无法证明生成答案的真实性。

参见[接入指南](../../docs/guides/README.md)第 33 节。
