# 受宿主管理的本机 Server

`toma-local-server` 是独立的 Rust 可执行程序，复用 [Server 处理器](../toma-server/README.md)、[HTTP/1.1 适配器](../../integrations/communication/http1/README.md) 和 Embedded 运行时。适合验证本机应用与 Agent 子进程的集成。没有默认凭据或外部服务依赖。

```bash
cargo test --locked -p toma-local-server
python3 examples/local-server/run.py
```

## 启动约定

1. 宿主以私有管道连接标准输入输出，启动 `toma-local-server <agent.toml>`。参数只提供宿主选定的普通文件，最大 64 KiB。使用 SDK 的 `Agent::from_toml` 解析。[样例](../../examples/hello-agent/agent.toml)的模型别名 default 固定映射到本地 Echo。拒绝其他模型、工具、Skill、结构化输出、需要模型计量的预算或不合法配置。
2. 向标准输入写入一行 UTF-8 JSON 并刷新，保持管道打开。整行含换行符最多 4096 字节。六个字符串字段必须全部出现且只出现一次，不接受其他字段。终端输入会被拒绝。凭据必须来自宿主，禁止放到命令参数、模板、日志或版本库。
3. 等待标准输出的 `ready` 事件，读取 port。连接 `127.0.0.1` 的该端口，请求头 Host 包含同一地址和端口。仅支持 `POST /v1/runs`。请求携带本次 bearer，JSON 仅含 agent 别名和 input。所有运行都使用短期根实例。
4. 关闭标准输入或发送任意一个后续字节即停止接受新连接。已接受连接按原来的时限收尾。正常结束写出 `stopped` 事件和 accepted、failed 连接计数。启动失败时进程非零退出，标准错误仅输出固定类别。宿主需检查退出码并为启动设置等待上限。

| 授权字段 | 用途 |
| --- | --- |
| tenant、subject、session | 宿主确定的完整作用域。会话 ID 不会把独立运行合并为持久对话 |
| alias、version | 绑定本次进程导出的唯一别名和模板版本。客户端不能选择内部模板或覆盖版本 |
| bearer | 由宿主每次生成的新凭据，64 个十六进制字符，按原文比对。示例使用 32 个随机字节 |

## 范围和验收

- 每进程一个模板和一个授权。最多 8 条连接、4 个同时执行的请求、4 个活跃实例。连接时限 35 秒，实例存活上限 30 秒，运行还受模板自身的步骤和时限约束。凭据轮换需重启进程。
- 回环地址仍可被其他本机进程尝试访问。示例适用于受信的本地测试环境。没有 TLS、外部身份源、长期持久化、付费模型、工具执行、委派或写入恢复入口。实际业务可通过库自行装配这些依赖。
- [子进程测试](tests/process.rs)检查就绪消息、错误凭据、内部模板名、伪造租户、未挂载路由、正常执行、关闭管道和主动停止，另覆盖输入截断、越界、重复字段、未知能力与错误脱敏。可直接参考[Python 进程管理示例](../../examples/local-server/run.py)。
