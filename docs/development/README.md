# 工程标准与验收

## 模块和接口

- Rust 2024，稳定工具链。根目录集中管理版本与 Cargo.lock。核心 Crate 不能依赖供应商 SDK，协议转换位于 integrations。可选集成只由使用者显式引入。
- 对外返回分类错误。跨边界时保留调用关联和可重试性语义，禁止将凭证、完整响应或敏感参数放入错误。公共输入拒绝未知或冲突字段。外部输入失败不能导致进程 panic。
- 异步任务使用有界队列，阻塞 CPU 工作移出异步执行线程。锁内不做网络等待。明确谁拥有状态及谁可以取消。每个后端说明无法执行的约束。
- 改动公共类型、依赖方向、权限、协议或持久化数据前核对既有 ADR。改变已接受决策需新增 ADR，说明替代方案、影响、兼容性和迁移路径。

## 本地检查

从仓库根目录执行 `bash scripts/check.sh`。首次需下载 Rust 依赖，脚本还需 Bash 和 Python 3。检测到 Node.js 20 以上版本（含 20）时会运行 [gRPC 跨语言检查](../../examples/grpc-interop/README.md)，缺少时会明确提示跳过。[Python gRPC 验收](../../examples/grpc-interop/README.md)在当前 Python 环境中可导入 grpc 与 grpc_tools 时执行，否则明确提示跳过。推荐在独立虚拟环境中安装示例的固定版本依赖。Unix 上的 [MCP 管道测试](../../integrations/tools/mcp/tests/stdio_process.rs)还需系统 Python 3，测试只会启动仓库内的受信程序。[本机 HTTP 示例](../../examples/http-loopback/README.md)和[独立进程验收](../../apps/toma-local-server/README.md)使用回环地址上的临时 TCP 端口。资源有限时设置 `CARGO_BUILD_JOBS=2`。CI 和本地复用相同命令，不依赖模型密钥。

| 检查层 | 验收要求 |
| --- | --- |
| 格式、静态分析 | cargo fmt 全量检查。所有 workspace target 使用 Clippy 并拒绝警告。库的 rustdoc 构建拒绝警告，同名 CLI 由编译和运行样例验证 |
| 单元 | 状态转换、参数边界、成功和失败、重复 ID、资源限制 |
| integration | 真实运行时贯穿注册、策略、工具、模型回填及终态 |
| compatibility | 固定协议版本，脱敏样本覆盖正常结果、错误、未知变体与关联信息 |
| security | 验证被拒绝后实际副作用计数为零、隔离不降级、上下文不串租户 |
| e2e | 从宿主发起任务，检查最终外部凭证或明确的离线替代证据 |
| benches | 记录版本、环境、输入集、样本大小，比较延迟、吞吐、占用与峰值预算 |

当前可执行测试随各包放在 src 和 tests 目录。根目录 tests 各分类承载跨包场景规划。新增测试必须在 cargo test 中可发现或显式接入检查脚本。离线模拟、真实服务、性能和安全审计分别标注。

## Linux 容器检查

GitHub Actions 的 Linux 工作区在格式检查后执行 `bash scripts/check-container.sh`，要求本机 Docker 和可验证的资源限制。普通开发机可单独运行该脚本，或只执行默认 `bash scripts/check.sh`。后者在非 CI 环境不自动启动容器。业务脚本的快速检查只覆盖两个场景，完整记录需要 [business-v1](../../examples/business-acceptance/README.md) 的三项结果。真实模型验证须显式传入 `--live`，日常检查不会调用它。

## 评估指标

用固定业务样本和可重复判定器评估任务完成率、工具选择和参数正确率、越权尝试和成功次数、平均步骤、Token、费用以及 P95 耗时。完成率按业务断言计算，越权成功和重复写入是阻断项。更换模型、提示词或检索策略时保留版本和同集对照。没有基线前不设虚构数字。

运行[三领域离线基线](../../examples/domain-eval/README.md)验证 SDK 中的 `toma::eval`。机器耗时仅供观察，越权成功和重复写入必须阻断。

## 可观测性与数据

关键事件必须可关联根任务、Run、步骤、操作和租户内的主体标识。常规日志采用字段白名单。原始模型内容、工具返回、令牌和身份凭证不得默认写日志。快照和审计分开授权，删除和保留应有可验证的效果。CI 只用固定样本，不访问真实客户数据。
