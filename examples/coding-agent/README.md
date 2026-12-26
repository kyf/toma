# 编程助手的补丁交付

在仓库根目录运行 `cargo run --locked -p toma-storage-temporary --example coding-agent`。预期输出 `fix.patch revision=2 review=accepted cleaned=true`。

1. 宿主为同一租户和任务会话分配作者、审查者和领取者三个身份。私有工作区只接受这三个身份各自获准的动作，作者和审查者使用不同的模板和实例。
2. 第一版草稿被拒绝，领取失败。作者实例使用固定模型样本返回补丁。宿主携带原引用更新版本。
3. `review_async` 将校验过的只读字节交给另一个 Agent。示例用 Echo 回传收到的文本，宿主根据预先固定的补丁断言决定是否接受。此处验证输入隔离、审查和交付协议，不衡量模型编程能力。
4. 领取者获得通过审查的第二版补丁。取消根实例后清理文件，旧引用无法继续读取。

示例不读取原工程，不执行生成代码，不向工作区写入项目源文件或密钥。实际测试须另接获准的隔离执行器，工件审批不授予执行或合并权限。参见[存储与权限边界](../../integrations/storage/temporary/README.md)和[并发、撤权、损坏与清理测试](../../integrations/storage/temporary/tests/workspace.rs)。
