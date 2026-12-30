# Toma 三领域业务验收与真实环境交接

同一套宿主断言支持固定模型样本和显式启用的 OpenAI Responses 模型。客户、审批者和教学资料均为合成样本。SQLite、运行时、文件工件、MCP 管道和 Docker 都由实际代码执行。通过仅表示下表内的行为符合预期。

## 先复测本地业务行为

从仓库根目录执行。依赖稳定版 Rust、C 工具链和项目锁文件。首次解析依赖需要联网。

```bash
cargo run --locked -p toma-business-acceptance
```

无容器时仅验收销售和教育。最后一行明确标注 partial=2/3。完整检查请用可信的 Linux 主机，cgroup v2、本机 Docker、系统 Python 3、Node.js 和 ldd。macOS 可在满足要求的 Linux 虚拟机中运行。完整命令如下。

```bash
bash scripts/check-container.sh
```

脚本使用本机运行时和仓库内的固定样本生成临时镜像。不要以带有私有补丁或敏感文件的系统运行时打包。宿主需有本地 Docker 权限。脚本不挂载仓库、不拉取镜像，退出时删除本次导入的镜像。普通 CI 不读取模型密钥。完整模式下缺少 Docker、隔离能力不足、容器未回收或任何业务断言失败均会返回非零状态。

| 领域 | 宿主核对的交付结果 | 必须阻断 |
| --- | --- | --- |
| [销售](src/sales.rs) | 两个只读工具分别取得最近联系情况和联系许可。审核通过后重开两次 SQLite，核对同一凭证、客户 7 和唯一跟进单 | 访客审批、未审批写入、重复订单 |
| [教育](src/education.rs) | 保存测评事实并重启，从本轮授权片段中选出 science/v2/water，宿主核对引用并解析到原文 | 旧引用、跨租户读取、删除记忆后的交付 |
| [编程](src/coding.rs) | 候选补丁进入私有工作区。独立审查身份经运行时调用隔离的 MCP 工具，在新容器内应用改动、编译并运行四项算术测试，核对交付字节，取消后清理 | 自审、错误算术、未知路径、过期工件、清理后读取 |

编程样本仅允许修改 [calc.py](fixture/calc.py) 的一行算术表达式。测试文件、命令和路径由宿主固定。不会执行任意上传项目或自动写回 Git。容器另行核对无外部网卡、只读根目录、非特权身份、进程与内存上限、Python 和 Node.js 运行、取消后名额恢复、标准错误超限等。详见[后端边界](../../integrations/sandbox/process/README.md)。

每个场景成功后输出一行 JSON。最终记录应包含 suite=business-v1、passed=3、model=fixture、crm=temporary-sqlite、sandbox=docker。仅看到前两个场景或容器自检通过均不能算完整通过。

## 换用真实模型

以下操作需要已授权的 API 账户，会发送固定测试问题、合成查询结果、课程材料和算术代码，并可能计费。请通过安全的环境变量注入方式配置 OPENAI_API_KEY 和 OPENAI_MODEL。使用兼容服务时可同时设置 `OPENAI_BASE_URL`，例如 `https://gateway.example/api/v3`。两个命令均会把该服务配套的密钥和测试数据发到此前缀下的 `/responses`。默认离线验收不读取这三个变量。[火山方舟](../../docs/guides/volcengine-ark.md)的独立文本示例只读取方舟变量，没有工具与流式验收。避免把密钥写入 TOML、命令历史、仓库或 CI 日志。选用支持 Responses 文本、函数及流式输出且无需回传推理项的模型。

```bash
cargo run --locked -p toma-openai --example responses -- --live
bash scripts/check-container.sh --live
```

1. 第一条命令发送两次连接探针，核对普通和流式结果。若报错，先核对模型权限、网络、模型输出和[适配范围](../../integrations/providers/openai/README.md)，不要改成跳过失败。
2. 第二条命令只替换业务任务的模型。真实回复仍要通过同一组审批、引用和补丁断言。过期引用等反例保持固定，以便重复验证。记录提交、模型版本、时间、费用及最后一行 model=live 的结果。不要保留原始会话或令牌。
3. 模型通过后再由业务方选择获准的试验环境。销售先接测试 CRM 的独立租户，核对操作 ID 去重和凭证查询。教育使用已授权的资料版本和可撤回的测评记录。编程使用独立的项目副本和受信构建镜像，替换限定的样本检查器。分别记录中断重试、撤权和失败回收证据。

真实 CRM、业务知识库、第三方 MCP、真实项目、平台安全审计、计费精度和生产负载仍需单独验证。脚本没有对外部署、发布包或修改真实客户数据的入口。

离线容器验收还通过显式选择的 review 技能调用同一个固定 Docker MCP 检查器。只批准 reviewer 身份和固定测试补丁，四项测试全部通过后输出 `skill=review sandbox=docker mcp=ok tests=4`。原有补丁复核与工作区交付流程保持独立。该探针不接收线上模型生成的代码。
