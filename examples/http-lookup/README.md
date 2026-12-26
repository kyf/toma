# 查询订单状态

在仓库根目录运行 `cargo run --locked -p toma-http --example http-lookup`。

```text
sales {"state":"shipped"}
guest denied
```

[示例](main.rs)把固定工作流、Runtime 和[只读 HTTP 工具](../../integrations/tools/http/README.md)组合起来。订单服务由内存传输模拟。销售人员对订单 A7 有权限，工具只交付发货状态。访客没有权限，请求在发送前被拒绝。示例不连接网络，不使用业务凭证。
