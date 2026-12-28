# 可挂载的 HTTP 入口

`toma-server` 作为库接收 `http::Request<B>`，返回 `http::Response<Full<Bytes>>`。宿主将它挂载到已有的 HTTP 服务中，使用和 Embedded 相同的 InstancePool。支持短期实例的单次请求，另有宿主显式挂载的单次写入恢复入口。[离线示例](../../examples/http-server/main.rs)直接调用处理器，无网络连接、监听端口或真实令牌。

```bash
cargo run --locked -p toma-server --example http-server
cargo test --locked -p toma-server
```

## 接口约定

使用 `POST /v1/runs`，不接收查询参数。需要一个 `Authorization: Bearer <token>` 请求头和一个 `Content-Type: application/json` 请求头。请求体只允许两个字符串字段，重复字段和未知字段都会被拒绝。

```json
{"agent":"help","input":"ticket-7"}
```

离线示例的成功响应为

```json
{"output":"ticket-7","steps":2}
```

`agent` 是宿主导出的别名，使用 1 至 64 个 ASCII 字母、数字、下划线或短横线。别名绑定固定名称和版本。客户端不能在 JSON 中指定模板版本、主体、租户、会话、指令、能力、模型或额度。每次请求创建独立的短期实例。新请求可能重新执行操作，此入口不提供幂等键或持久写入恢复。

## 受权的单次写入恢复

[恢复示例](../../examples/http-write-recovery/README.md)使用 `Server::handle_write_resume`。该处理器单独挂载到 `POST /v1/writes/resume`，与普通运行请求共用认证、消息大小限制、Server 并发名额和实例池。请求必须同时提供导出别名和宿主登记的操作代号。两者都限 1 至 64 个 ASCII 字母、数字、下划线或短横线。

```json
{"agent":"support","operation":"ticket-7"}
```

- 宿主用当前 Scope、别名和代号查找已有 RunKey。映射必须检查当前用户对具体操作的执行权限，且每次核验都必须返回同一个键。凭据、映射或别名权限失效均拒绝请求。客户端不能指定执行主体、运行键、工具参数或审批决定。
- 每个请求取得独立的根实例，消耗一个树步骤。只接受默认策略下的独立 WriteRun。运行时检查模板与工具版本、业务策略、写入授权和期限，并在预留后、发起写入或查询凭证前复核权限。释放宿主名额后再次核对交付授权。
- 请求可能执行已获批的写入。WaitingApproval 等待宿主另行审核。已进入 Reconciling 的请求只查外部凭证。成功响应只包含阶段，例如 `{"phase":"Completed"}`。原始业务凭证、审批人、参数和内部键均不返回。HTTP 200 不保证业务已完成。
- 竞争失败可能返回 409。提交时断开或交付前撤权仍可能已经产生副作用，按已有操作核对，不新建操作代号。此入口不提供审批或多步循环恢复。运行 `cargo test --locked -p toma-server --test writes` 验证[恢复契约](tests/writes.rs)。

## 可选的邮箱请求入口

宿主通过 `Server::export_mailbox(owner, alias, channel, allows)` 单独导出[邮箱请求通道](../../integrations/communication/local/README.md)。owner 是可信宿主给出的租户、主体和会话。导出时核对路由器租户。别名在同一作用域内唯一。普通 Agent 导出不自动开放邮箱，反向也不生效。宿主应让通道的两个端点在注册期间保持存活，按作用域选择端点和授权函数，不能从外部正文生成地址。

传输适配器单独调用 `server.handle_mailbox(request, deadline)`。内部映射使用 POST /v1/mailbox/request，输入只接受 `{"mailbox":"help","body":"查询工单"}`，成功返回 request_id、reply_id 和 body。默认的 `handle` 不挂载这个入口。deadline 是读取正文、等待收件与回复共享的 Tokio 绝对截止时间。

入口沿用同一 Server 的凭据解析和并发名额，读取正文前拒绝无效凭据。投递前和交付前复核完整身份与本次邮箱授权。邮箱不启动模型，也不使用 Agent 模板的执行授权。宿主对实例和工具的权限、预算、审批仍须在执行侧独立检查。等待期间撤权会阻止交付回复，无法撤销已发送的消息。请求收件与外部副作用均无自动重试。

可选的 [gRPC 邮箱方法](../../integrations/communication/grpc/README.md)将传输截止时间传给上述入口。[验收测试](tests/mailbox.rs)覆盖同一别名的身份隔离、无效身份不读正文、共享名额、等待中撤权、断开回收与截止时间。

## 身份与执行

1. 宿主在 `InstancePool` 注册已审查的模板和能力，设置租户并发数、步骤和存活时间。向 `Server::new` 提供池、并发上限、凭据解析函数、别名授权函数。默认没有可访问的模板，使用 `export` 逐个导出。
2. 凭据解析返回宿主认证的完整 Scope。读取请求体前校验一次，随后保持作用域一致。请求级授权通过 `AgentInstance::send_authorized` 和模板授权共同生效。每个动作仍走 Runtime 的 Policy、预算和沙盒检查。授权回调必须快速、可重复调用且无业务副作用。
3. 交付前释放宿主配额并复核模板权限、取消与时限，最后核对身份和别名权限。已发出的调用无法靠撤权撤销。需要副作用的操作仍须使用审批与可核对的持久化写入流程。
4. 宿主可在同一 Runtime 上配置 `audit`，按本地代号记录脱敏事件。接口不回传审计详情、策略原文、凭据或内部异常。成功的 output 是获准交付的业务数据，响应统一为 `Cache-Control: no-store`。

## 资源与失败处理

请求体读取时限为 5 秒，允许最多 64 KiB，拒绝内容编码、尾部字段、声明长度矛盾和过多分帧。响应序列化最多 1 MiB。请求同时受 Server 名额和实际池配额约束。名额用尽立即返回，不建立额外等待队列。

| HTTP 状态 | 原因 |
| --- | --- |
| 400、404、405、415 | 字段、路径、方法或媒体类型无效 |
| 401 | 初次认证失败或凭据不唯一 |
| 403 | 未导出、权限不足、凭据失效或身份发生变化 |
| 408、413 | 请求体读取超时或超限 |
| 422、429 | 输入或上下文越界、并发或模型额度不足 |
| 502、503、504 | 执行或交付失败、运行不可用、执行超时 |

失败响应只含数字状态，例如 `{"error":403}`。不要对结果不明的业务调用自动重试。

## 宿主接入边界

宿主负责受保护的传输、HTTP 解析与报文边界检查、请求头和连接数量限制、凭据验证及轮换、连接截止时间和日志脱敏。示例中的静态字符串只用于离线验证。不要把示例直接暴露给外部请求。参阅[装配、验收与停用说明](hosting.md)。也可选择[HTTP/1.1 连接适配器](../../integrations/communication/http1/README.md)，驱动宿主已接收的连接或[本机回环监听器](../../examples/http-loopback/README.md)。[本机 Echo 子进程](../toma-local-server/README.md)演示用私有管道管理实例授权与服务寿命。[gRPC 单次运行和邮箱请求](../../integrations/communication/grpc/README.md)可以挂载到宿主的 HTTP/2 服务，由同一个 Server 处理两类调用，复用原有权限与并发名额。当前没有 TLS 终止、真实身份源或独立 gRPC 监听器。

[对照测试](tests/http.rs)覆盖相同输入的执行结果、策略、步骤和脱敏审计，并验证跨租户拒绝、撤权、伪造身份、分帧、超时、输出限制和配额回收。

## 可选的跨服务追踪

两个入口均可使用 `Server::with_tracing`。默认关闭，启用后默认新建根。仅对宿主认证过的可信上游接受父标识。工具向指定目标创建新请求时可显式调用 `propagate_trace`。身份、业务授权和采样均由各服务独立决定。成功响应的本地扩展 `HttpTrace` 可用于关联调用，不改变 HTTP 响应头和 JSON。参阅[双处理器示例与异常处理](../../examples/http-trace/README.md)。
