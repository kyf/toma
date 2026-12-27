# 通过 gRPC 单次调用 Agent

```bash
cargo run --locked -p toma-grpc --example grpc-agent
cargo test --locked -p toma-grpc
```

[示例](main.rs)加载与 CLI 相同的 [TOML](../hello-agent/agent.toml)，只导出 desk。第一个调用给出工单号和两个步骤，第二个调用试图直接访问内部名称 hello，返回权限不足且没有业务数据。客户端从 HTTP/2 尾部字段检查 `grpc-status`，再解码成功消息。

成功输出为 `grpc output=ticket-7 steps=2 denied=7`。示例直接把消息交给处理器。另有[协议往返测试](../../integrations/communication/grpc/tests/unary.rs)在内存双向流上运行 HTTP/2 客户端与服务端，校验固定字节样本和尾部状态。两者均无需真实凭据、外部服务或监听端口。

宿主接入见[协议说明](../../integrations/communication/grpc/README.md)及 [agent.proto](../../integrations/communication/grpc/proto/toma/v1/agent.proto)。
