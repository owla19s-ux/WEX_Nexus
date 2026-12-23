# WEX_Nexus 服务端接手现场

先读[仓库开发规则](../../AGENTS.md)。工作分支为 `nexus/readonly-prototype`。从这里定位代码和测试，使用 Git 核对其后的改动。旧版交接中的逐次验收记录保留在[历史快照](https://github.com/owla19s-ux/WEX_Nexus/blob/8719c00af7183cf1def6758ce247def43c9f60ea/docs/research/HANDOFF.md)。

## 先跑通一条路径

假设用户希望 AI 汇总一次运行的进度，再调用一个已有组合。用 [tests/readonly.py](../../tests/readonly.py) 的合成样例复现，无需真实模型或 SP。

```sh
cargo build --locked
python3 tests/readonly.py -v -k planner
python3 tests/readonly.py -v -k one_shot_batch
```

1. PLANNER 调用 `GET /capabilities/all`。按 `contracts_by_run` 选择同一运行可见的 `progress.summary` 和 `composition.overview`，保留每项完整的 `request`。该角色的权限上限为 VIEWER，不能直接读取数据。
2. 把请求按顺序放入 `calls`。访问 `POST /plans/validate` 只预检，不保存、不授权、不启动来源。需要审批时向 `POST /plans/prepare` 提交方案，取得 id。重复项保留，上一项的响应不会自动成为下一项输入。
3. 独立 APPROVER 用 `GET /plans/{id}/review` 取得服务端保存的内容。用户确认后用返回的确认值批准，也可拒绝。原申请身份才能执行该批次。审批默认关闭，配置和请求格式见[接口说明](../../README.md#独立确认与只读批量执行)。
4. 执行前和每项完成后复核全批。若读取第二项时第一项被撤权，不能返回部分数据，也不能启动第三项。见 [tests/runtime.py](../../tests/runtime.py) 的 `test_revoke_earlier_batch_item`。方案只在内存中保存，进入执行即消耗。OWNER、VIEWER 仍可直接读取获准资源。

这条路径验证服务端协议。仓库尚未接入真实模型或用户审批界面，也没有通用第三方插件加载器。

## 改动落在哪里

| 要解决的问题 | 先读的实现 | 验证入口 |
|---|---|---|
| 依赖就绪、隔离、撤销、在途资源释放 | [runtime.rs](../../src/runtime.rs) 的 Scope 和租约 | [lifecycle.rs](../../tests/lifecycle.rs) |
| 同契约多个候选、固定绑定、嵌套组合替代、循环 | [capability.rs](../../src/capability.rs) 的 Plan 与 Binding | [resolution.rs](../../tests/resolution.rs) |
| 哪些能力对外可见，如何隐藏内部步骤 | [catalog.rs](../../src/capability/catalog.rs) 的 publish、discover、bind | [catalog 测试](../../tests/catalog.rs) |
| HTTP 契约、运行授权及实际分派 | [contracts.rs](../../src/contracts.rs) 的 ROUTES 和 Api，再跟踪 [main.rs](../../src/main.rs) 的 capabilities、invoke | readonly.py 的 mixed_preflight、cross_provider |
| 命名组合、步骤类型、修订变化 | [compositions.json](../../compositions.json)、[composition.rs](../../src/composition.rs)、[reload.rs](../../src/reload.rs) | runtime.py 的 live_composition_reload |
| 来源隔离、卸载恢复、目录身份 | [workspace.rs](../../src/workspace.rs)、[source.rs](../../src/source.rs)、[identity.rs](../../src/identity.rs) | readonly.py 的 local_provider_selection、planner |
| 预检与执行是否一致、审批能否重放 | [preflight.rs](../../src/preflight.rs) 的 resolve、Checked::current、execute | readonly.py 的 one_shot_batch、preflight_never_runs_provider |

## 收到“继续”时如何选下一步

先核对[能力替代研究](capability-resolution.md)和当前代码。下面三个层次容易混淆。

- **库级已验证**。Rust 类型化解析器支持按优先级选择、固定实现和由组合提供契约。运行 `cargo test --locked --test resolution` 检查替代与恢复，运行 `cargo test --locked --test catalog` 检查显式发布与权限。
- **HTTP 已接入**。进度摘要和计数通过本地计算契约发布，命名组合还使用配方目录。运行登记决定数据来源。启停来源、撤销旧租约和恢复发现已有测试。相同的来源名称不保证是同一实例。
- **HTTP 计算替代**。[在线替代](../../README.md#进度计算实现的在线替代)覆盖两种内置的只读计算实现。用 `python3 tests/readonly.py -v -k compute_failover` 检查停用、恢复和过期审批。命名组合复用摘要契约。用 `python3 tests/runtime.py -v -k compute_restart` 在 POSIX 替身上检查在途组合换代。不要把切换计算实现扩展成自动切换用户的数据目录。

建议用下表作为下一次增量的验收条件。若当前分支已覆盖，继续检查命名组合、发现和批次是否共享相同选择规则。

| 场景 | 期望 |
|---|---|
| A 离线，B 已注册、兼容且获准 | 允许替代的新请求可解析到 B，组合无需改写 |
| 固定 A，或 B 类型不符、未授权 | 禁止静默替代，发现与实际调用保持一致 |
| A 在批准后卸载又重新注册 | 旧批准失效。新方案重新解析并确认 |
| A 执行中失败或旧响应迟到 | 不自动重放给 B，不发布过期结果，不影响无关运行 |

长期方向见[设计底稿](../WEX_Nexus-design-intent.md)。查 SP 历史接入依据时读[首轮研究](first-integration.md)。原生 Windows 锁行为仍需独立验收。跨设备范围、个人库部署、运行中改参和写入归属仍待决定，不据此扩展当前任务。
