# OpenAI 模型适配器

当前实现 [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) 的文本和单次单工具子集。固定 HTTPS 端点，禁用重定向，设置请求超时和响应大小限制。历史保留 assistant 工具请求及对应的 tool_call_id。截断、多调用及不支持的混合输出返回协议错误。

`cargo test --locked -p toma-openai` 使用本地请求和响应样本。真实请求需要自行配置环境变量 OPENAI_MODEL、OPENAI_API_KEY 和具备对应接口权限的账户。仅在明确接受费用和数据发送范围后运行 `cargo run --locked -p toma-openai --example chat`。示例只发送固定问候语和指令。默认检查脚本不执行真实请求。

## 流式子集

`run_stream` 使用同一个固定端点和模型，发送 stream 请求。实现按 SSE 事件边界处理字节流，支持跨网络块的 Unicode 文本、CRLF 和单个函数的分段参数。文本由 DeltaSink 逐段接收。函数参数仅在适配器内合并，在收到合法 finish_reason 和 [DONE] 后才提交给运行时。不支持多个选择、并行工具调用、拒答、截断和混合文本工具结果。连接提前关闭、错误结果和超过 4 MiB 的流不会被接受为完整回复。

[协议夹具测试](src/stream.rs)覆盖任意分块、工具参数拼接和未完成流。未使用真实 API 凭证。参考[函数调用流](https://developers.openai.com/api/docs/guides/function-calling?api-mode=chat)和[Chat Completions 接口](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)。
