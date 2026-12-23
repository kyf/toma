# OpenAI 模型适配器

当前实现 [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) 的文本和单次单工具子集。固定 HTTPS 端点，禁用重定向，设置请求超时和响应大小限制。历史保留 assistant 工具请求及对应的 tool_call_id。截断、多调用及不支持的混合输出返回协议错误。

`cargo test --locked -p toma-openai` 使用本地请求和响应样本。真实请求需要自行配置环境变量 OPENAI_MODEL、OPENAI_API_KEY 和具备对应接口权限的账户。仅在明确接受费用和数据发送范围后运行 `cargo run --locked -p toma-openai --example chat`。示例只发送固定问候语和指令。默认检查脚本不执行真实请求。
