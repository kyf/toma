# 两个 HTTP 处理器之间的调用追踪

```bash
cargo run --locked -p toma-server --example http-trace
cargo test --locked -p toma-server --test trace --test writes
```

[示例](main.rs)在同一进程挂载客服和查询服务。客服验证用户身份，用强类型工具查询工单。工具为查询服务构造新请求，使用独立的服务凭据。两个处理器分别检查各自的模板、主体和作用域。示例的固定 ID、凭据和域名仅用于离线演示，不解析域名或打开连接。

预期输出为 `linked=true distinct_runs=true public_trace_header=false`。两个运行的追踪 ID 相同，下游的父 span 是上游当前 span，两个运行 ID 各自独立。运行 ID 仅在本进程内使用。

## 宿主如何控制关联范围

1. 默认关闭。用 `Server::with_tracing` 为已获准的 Scope 和 `TraceRoute` 提供 `TraceSeed`，返回 `None` 可逐请求关闭。每次生成新的非零 128 位根 ID 和 64 位 span ID，采样由本地决定。不要从业务标识或凭据派生这些 ID。
2. 公共入口始终新建根。只有在宿主已独立验证上游服务身份且能排除用户伪造请求头时才调用 `accept_trusted_parent()`。若同一身份可从公共入口访问，必须在宿主边界清除不可信追踪头或分开挂载。
3. 在执行中的工具内调用 `propagate_trace(scope, &mut request, permit)`。用当前完整 Scope 和目标 URI 做授权，固定协议、服务和路径。每跳新建请求，单独验证业务权限并获取凭据，禁止携带追踪头自动跟随重定向。函数只添加一个标为敏感的 `traceparent`，不复制入站头。
4. 从成功响应的 `extensions().get::<HttpTrace>()` 读取追踪 ID、当前及父 span、采样、路由和可选运行 ID。独立写入恢复没有模型运行，`run_id` 为 `None`。失败响应没有该扩展。处理器不向客户端输出追踪头或追踪字段，也不自动上报到外部服务。

## 异常与隔离

- 只解析 [Trace Context](https://www.w3.org/TR/trace-context/) 中版本 00 的 `traceparent` 子集。仅接受单值、固定长度和小写十六进制。重复、畸形、零 ID、未知版本或与当前 span 冲突时使用新根。入站标志不决定本地采样。
- 出站请求已包含 `traceparent`、`tracestate` 或 `baggage` 时返回 `Conflict`。上下文存在但作用域不同或目标未获准时返回 `Denied`。对干净请求，处于追踪范围外时返回 `Ok(false)`。
- 上下文限于当前执行的 Future。并发调用、嵌套禁用追踪的处理器和独立生成的 Tokio 任务不继承其他请求的上下文。取消后不会留下可传播的标识。详见[追踪测试](../../apps/toma-server/tests/trace.rs)和[宿主接入说明](../../apps/toma-server/hosting.md)。
