# 可挂载的 gRPC 单次运行

`toma-grpc` 提供 [toma.v1.Agent/Run](proto/toma/v1/agent.proto)，只处理一次请求和一次响应。宿主在已有的 HTTP/2 服务中将该方法分派给 `toma_grpc::run`，传入同一个 [Server](../../../apps/toma-server/README.md) 的处理函数。已有 JSON 请求和 Embedded 程序无需增加此依赖。

```rust
let response = toma_grpc::run(request, |req| server.handle(req)).await;
```

请求为 `http::Request<B>`，其中 B 提供 Bytes 数据帧。响应为 `http::Response<toma_grpc::ResponseBody>`。宿主保留尾部字段，负责 HTTP/2 握手、TLS、连接与流数量限制、头部上限、断开时取消和身份来源。不要为每次调用单独创建实例池。参阅[可运行示例](../../../examples/grpc-agent/README.md)。

## 输入和交付

- 使用 HTTP/2 POST 路径 `/toma.v1.Agent/Run`，不带查询串。单个 Content-Type 取 `application/grpc` 或 `application/grpc+proto`，TE 取 `trailers`。仅支持未压缩的 Protobuf。可指定一个 grpc-timeout，格式为 1 至 8 位十进制数字和 H、M、S、m、u、n 之一。
- RunRequest 只有字符串 agent 和 input，分别对应导出别名与用户输入。仅接受一条消息。拒绝多余字段、重复字段、长度不一致、非规范编码、压缩和请求尾部字段。消息上限 64 KiB，另有 5 字节帧头。映射到 HTTP 入口的 JSON 仍受 64 KiB 限制。
- 通过延迟读取正文，原 Server 先检查名额和凭据，读取后按完整作用域、别名和固定模板复核。只传递 Authorization 和 traceparent，保留重复值以便拒绝歧义。追踪开关、上游信任与下游策略沿用宿主设置，成功扩展只在宿主本地可见。
- RunResponse 的 output_json 是单个 JSON 值的 UTF-8 字节，steps 是实际运行步骤。成功时先校验 grpc-status 为 0，再解析响应。错误不返回业务正文、模型原文或底层异常。不对未知结果自动重试。

## 状态约定

| grpc-status | 本适配器中的条件 |
| --- | --- |
| 0 | 正常交付 |
| 3 | 报文、字段、内容或上下文不合法 |
| 4 | 请求或执行时限到期 |
| 7 | 未导出、作用域不符、策略拒绝或撤权 |
| 8 | 消息、并发或预算超限 |
| 12 | 未挂载方法或不支持的压缩 |
| 13 | 执行失败或响应无效 |
| 14 | 当前运行时不可用 |
| 16 | 初始凭据无效或重复 |

进入 gRPC 的调用通过尾部 grpc-status 返回结果。协议版本、方法或媒体类型不支持时先拒绝 HTTP 请求。传输中断还可能无法取得尾部字段。取消等待不会撤销已发出的外部操作。

## 验收范围

`cargo test --locked -p toma-grpc` 覆盖与 Embedded、HTTP 结果和步骤对照、跨协议共享名额、权限、取消、消息边界、异常输入、调用追踪和内存流上的 HTTP/2 往返。[跨语言验收](../../../examples/grpc-interop/README.md)由 Node.js 驱动单连接 Rust 回环子进程，使用独立的两种消息编解码和 HTTP/2 流重置。该入口仅用于验收。尚未提供常驻 gRPC 服务、第三方 SDK 联调、写入恢复 RPC、流式 RPC、跨主机邮箱或自动重试。
