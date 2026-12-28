# 可挂载的 gRPC 单次运行与邮箱请求

`toma-grpc` 提供 [toma.v1.Agent/Run 与 toma.v1.Mailbox/Request](proto/toma/v1/agent.proto)，只处理一次请求和一次响应。宿主在已有的 HTTP/2 服务中按需挂载这两个方法，传入同一个 [Server](../../../apps/toma-server/README.md) 的处理函数。已有 JSON 请求和 Embedded 程序无需增加此依赖。

```rust
let response = if request.uri().path() == toma_grpc::MAILBOX_PATH {
    toma_grpc::mailbox(request, |req, due| server.handle_mailbox(req, due)).await
} else {
    toma_grpc::run(request, |req| server.handle(req)).await
};
```

请求为 `http::Request<B>`，其中 B 提供 Bytes 数据帧。响应为 `http::Response<toma_grpc::ResponseBody>`。宿主保留尾部字段，负责 HTTP/2 握手、TLS、连接与流数量限制、头部上限、断开时取消和身份来源。不要为每次调用单独创建实例池。参阅[可运行示例](../../../examples/grpc-agent/README.md)。

## 邮箱接入

先在可信宿主上用同一个 LocalRouter 绑定发送端和收件端，通过 `source.request_channel(&target)` 创建通道。两端须在服务期间保持存活。用 `Server::export_mailbox` 绑定完整的租户、主体、会话、导出别名与授权函数。普通 Agent 和邮箱独立授权，使用相同的并发名额。完整示例见[本机宿主](../../../examples/grpc-interop/main.rs)。

- 方法 `/toma.v1.Mailbox/Request` 接受一次 MailboxRequest。mailbox 是导出别名，body 是非空白文本。客户端不能指定端点地址或请求 ID。投递前和交付前均复核身份和授权。
- 收件端用 `target.reply(&message, text)` 回复一次。MailboxReply 包含 request_id、reply_id 和文本 body。两项 ID 是同一路由器分配的 uint64，满足 `0 < request_id < reply_id`，只用于本机关联。JavaScript 客户端用 BigInt 读取。允许空回复，回复正文上限 64 KiB，另计 Protobuf 字段和帧头。
- 从接入起计算一次绝对截止时间。未指定 grpc-timeout 时最多 60 秒，指定时取较短者。Server 读取正文另有 5 秒上限。排队和等待回复不重置时限。宿主在 HTTP/2 流重置时应丢弃对应的处理 Future，以关闭专用回复通道并归还名额。
- 接收方可检查 `message.is_cancelled()` 和 `message.is_expired()`。已开始的外部操作需自行核对，关联 ID 不提供持久化去重。

## 输入和交付

- 两个方法都使用 HTTP/2 POST，各自按完整路径匹配，不带查询串。单个 Content-Type 取 `application/grpc` 或 `application/grpc+proto`，TE 取 `trailers`。仅支持未压缩的 Protobuf。可指定一个 grpc-timeout，格式为 1 至 8 位十进制数字和 H、M、S、m、u、n 之一。
- `/toma.v1.Agent/Run` 的 RunRequest 只有字符串 agent 和 input，分别对应导出别名与用户输入。两个方法均仅接受一条消息。拒绝多余字段、重复字段、长度不一致、非规范编码、压缩和请求尾部字段。消息上限 64 KiB，另有 5 字节帧头。映射到 HTTP 入口的 JSON 仍受 64 KiB 限制。
- 通过延迟读取正文，原 Server 先检查名额和凭据，读取后按完整作用域、别名和固定模板复核。只传递 Authorization 和 traceparent，保留重复值以便拒绝歧义。追踪开关、上游信任与下游策略沿用宿主设置，成功扩展只在宿主本地可见。
- RunResponse 的 output_json 是单个 JSON 值的 UTF-8 字节，steps 是实际运行步骤。成功时先校验 grpc-status 为 0，再解析响应。错误不返回业务正文、模型原文或底层异常。不对未知结果自动重试。

## 多个身份共用连接

同一 HTTP/2 连接允许多个并发流。每条流都需要自己的凭据。宿主不能把首条流的主体缓存成连接身份，也不能用邮箱别名或请求编号单独定位回复。不同租户的路由器可以发出相同的编号，客户端应在发起调用的流上读取结果。

[多路复用测试](tests/unary/multiplex.rs)用一对内存字节流建立 HTTP/2 连接。两个租户的收发地址、邮箱别名和首个请求编号都相同。两项请求占满名额后，保持一项等待，依次验证另一方撤权、取消、地址重绑。前者仍能收到自己的回复。测试命令为 `cargo test --locked -p toma-grpc --test unary same_connection_keeps`。

## 状态约定

| grpc-status | 本适配器中的条件 |
| --- | --- |
| 0 | 正常交付 |
| 3 | 报文、字段、内容或上下文不合法 |
| 4 | 请求或执行时限到期 |
| 7 | 未导出、作用域不符、策略拒绝或撤权 |
| 8 | 消息、并发或预算超限，邮箱队列已满 |
| 12 | 未挂载方法或不支持的压缩 |
| 13 | 执行失败或响应无效 |
| 14 | 运行时或绑定的邮箱端点不可用 |
| 16 | 初始凭据无效或重复 |

进入 gRPC 的调用通过尾部 grpc-status 返回结果。协议版本、方法或媒体类型不支持时先拒绝 HTTP 请求。传输中断还可能无法取得尾部字段。取消等待不会撤销已发出的外部操作。

## 验收范围

`cargo test --locked -p toma-grpc` 覆盖与 Embedded、HTTP 结果和步骤对照、跨协议共享名额、权限、取消、消息边界、异常输入、调用追踪和内存流上的 HTTP/2 往返。[跨语言验收](../../../examples/grpc-interop/README.md)由 Node.js 驱动单连接 Rust 回环子进程，独立编解码两种请求和响应，测试读入中及收件后的 HTTP/2 流重置。另由 Python grpcio-tools 从同一份协议生成客户端，使用 grpcio 通过真实 HTTP/2 调用两个方法。两种客户端仅用于验收。尚未提供常驻 gRPC 服务、写入恢复 RPC、流式 RPC、跨主机邮箱验证或自动重试。
