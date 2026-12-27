# 在现有 HTTP 服务中挂载 Toma

本说明适用于已有 HTTP 服务的 Rust 宿主。可直接挂载处理器，或用[连接适配器](../../integrations/communication/http1/README.md)解析字节流和驱动回环监听。仅需通过进程接口试用时可运行[本机 Echo 子进程](../toma-local-server/README.md)。下列直接挂载步骤无需开放端口。

## 装配与路由

1. 在进程启动时创建 Runtime 和 InstancePool，注册经审核且固定版本的模板。按租户设置实例上限、步骤和存活期。用同一个 Server 处理需要共享并发名额的请求，避免每次请求重建池和信号量。
2. 将凭据解析为完整 Scope。每次核对都应反映撤权和身份变化。通过 `export` 仅导出允许访问的别名，授权函数需同时核对主体、别名和模板版本。运行中的每个动作仍受原策略、预算和沙盒约束。
3. 在宿主路由表中精确匹配下表。保留原请求的路径、查询串、重复头和请求体帧，交给[处理器](README.md)复核。恢复入口仅在配好持久存储、固定写入工具和受权操作映射后单独挂载。

| 路由 | 宿主调用 | 成功响应的含义 |
| --- | --- | --- |
| `POST /v1/runs` | `server.handle(request)` | 本次短期运行的输出和步骤。再次请求会启动新运行 |
| `POST /v1/writes/resume` | `server.handle_write_resume(request, store, tool, resolve)` | 已登记操作的当前阶段。审批由独立流程完成 |

## 传输和数据边界

- 宿主负责受保护的传输、HTTP 报文边界、请求头和连接数量限制、读写截止时间、凭据轮换及断开时取消工作。处理器内部的请求体时限和并发名额不能限制尚未送到处理器的连接。
- 不记录 Authorization、完整输入输出、工具参数或业务回执。保留响应的 `Cache-Control: no-store`。宿主需要调用关系时，可启用[显式追踪](../../examples/http-trace/README.md)。每个服务独立认证，追踪 ID 不参与身份解析、授权、审批或幂等判断。
- 恢复入口对每个操作使用稳定的 RunKey。超时、撤权、连接中断或竞争失败均不能证明未发生写入。按原操作核实状态，处于 Reconciling 时只查询外部凭证，避免自动重放。

## 上线前复验与停用

```bash
cargo test --locked -p toma-server
cargo run --locked -p toma-server --example http-server
cargo run --locked -p toma-server --example http-write-recovery
cargo run --locked -p toma-server --example http-trace
```

依次检查处理器契约、普通运行结果与步骤、两次恢复后仅一张跟进单、上下游关联且无公开追踪头。以上测试直接调用处理器。如需验证 TCP 收发、身份拒绝和停机，另运行[本机回环示例](../../examples/http-loopback/README.md)。真实代理、身份源、TLS 与具体宿主的传输行为仍需另行验证。

停用时先停止接收新请求，给已受理任务设置收尾时限。保留已有操作映射、模板版本和持久记录，核对未完成写入后再移除对应版本。仅需关闭追踪时可移除 `with_tracing`，同步检查依赖追踪结果的宿主工具。
