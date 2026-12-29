# OpenAI 模型适配器

当前实现 [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) 的文本和单次单工具子集。默认使用 OpenAI 的 HTTPS 端点，禁用重定向，设置请求超时和响应大小限制。历史保留 assistant 工具请求及对应的 tool_call_id。截断、多调用及不支持的混合输出返回协议错误。

`cargo test --locked -p toma-openai` 使用本地请求和响应样本。真实请求需要自行配置环境变量 OPENAI_MODEL、OPENAI_API_KEY 和具备对应接口权限的账户。仅在明确接受费用和数据发送范围后运行 `cargo run --locked -p toma-openai --example chat`。示例只发送固定问候语和指令。默认检查脚本不执行真实请求。

## 自定义接入地址

`OpenAi::new(model, key)?.with_base_url("https://gateway.example/v1")?` 追加 `/chat/completions`。`Responses::new(model, key, 1024)?.with_base_url("https://gateway.example/api/v3")?` 追加 `/responses`。两者的普通调用和流式调用共用本实例的前缀。

chat、responses 示例及真实模型业务验收通过 `from_env` 读取可选的 `OPENAI_BASE_URL`。只在受信的环境中将该地址与对应服务的专用密钥配套使用。详见[请求路径与安全约束](../README.md)和[火山方舟接入方案](../../../docs/guides/volcengine-ark.md)。

## 流式子集

`run_stream` 使用本实例配置的端点和模型，发送 stream 请求。实现按 SSE 事件边界处理字节流，支持跨网络块的 Unicode 文本、CRLF 和单个函数的分段参数。文本由 DeltaSink 逐段接收。函数参数仅在适配器内合并，在收到合法 finish_reason 和 [DONE] 后才提交给运行时。不支持多个选择、并行工具调用、拒答、截断和混合文本工具结果。连接提前关闭、错误结果和超过 4 MiB 的流不会被接受为完整回复。

[协议夹具测试](src/stream.rs)覆盖任意分块、工具参数拼接和未完成流。未使用真实 API 凭证。参考[函数调用流](https://developers.openai.com/api/docs/guides/function-calling?api-mode=chat)和[Chat Completions 接口](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)。

## 完成额度与请求检查

`OpenAi::new(model, key)?.max_completion_tokens(512)?` 会在普通和流式两种请求中附带 max_completion_tokens，禁止使用零。默认不发送该字段。配置仅在内存中构造，示例和测试未发出付费请求。使用前需核对具体模型是否支持该字段及其额度。参见[创建 Chat Completion 的参数](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)。

该适配器声明 StreamSupport::TextAndTools。函数名只接受 1 到 64 个 ASCII 字母、数字、下划线或连字符，参数 Schema 必须明确为 object。使用标量参数的本地 Rust 工具需先将参数包装为结构体。完整回复和 SSE 均拒绝多个选择、混合内容、旧式 function_call 和非文本音频。

配置了 Runtime 的估算器时，输入预算会至少预留适配器声明的完成额度。运行时只负责估算，实际分词、计费与供应商响应仍须在受权环境核对。

## Responses API

`Responses::new(model, key, max_output_tokens)?` 默认使用 OpenAI 的 HTTPS 地址，显式关闭存储、重试、重定向和代理。历史由宿主提供。工具输入采用非严格模式，实际参数由运行时和宿主验证。支持文本、普通函数和流式响应。接收到完整终态后核对文本或每项参数，再交给运行时。拒绝截断、重复字段、混合文本与函数、拒答、携带推理项的工具轮次以及内置工具。需要保存推理项的模型暂不适用。

显式选用 `allow_batches()` 后，临时默认 ToolLoop 可按顺序执行同一响应中的 2 至 32 项函数调用。每项各占一个步骤，逐次验权，不并行执行。后续失败不能回滚已成功的调用。批次禁止用于持久化任务和自定义策略。单次调用接口 generate 和 stream 遇到批次会拒绝，批次入口为 generate_turn 和 stream_turn。写操作仍由独立审批接口管理。

本地执行 `cargo test --locked -p toma-openai` 验证固定样本。授权后设置 OPENAI_MODEL、OPENAI_API_KEY，执行 `cargo run --locked -p toma-openai --example responses -- --live`，会发送两次固定探针，可能产生费用。仅输出校验结果。参见 [Responses 函数调用](https://developers.openai.com/api/docs/guides/function-calling/)及[流式事件](https://developers.openai.com/api/docs/guides/streaming-responses/)。
