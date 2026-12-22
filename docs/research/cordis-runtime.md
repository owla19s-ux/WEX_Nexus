# DSH 的 Cordis 机制与 Nexus 核心运行时

## 研究依据

旧版 [WEXPCeasy 研究锁](https://github.com/owla19s-ux/WEXPCeasy/blob/489e78fcf03dd554b31228b5cbac49239a2fa7fd/dsh/UPSTREAM-LOCK.md) 指向 DSH 0.2.2-alpha.2（f3803c9），Cordis 4.0.6-alpha.1 和 Loader 1.0.7-alpha.1。旧项目记录了独立构建、51 个文件校验及磁盘插件实验。[双消费者实验](https://github.com/owla19s-ux/WEXPCeasy/blob/489e78fcf03dd554b31228b5cbac49239a2fa7fd/dsh/checks/test-readiness-lifecycle.mjs) 覆盖了移除 A 后 B 仍可用、提供方恢复后 B 绑定新实例、已发出的旧请求仍可完成。该证据只适用于旧实验。

本轮比对 [DSH 0.3.0-rc.4](https://github.com/DeepSeek-AI/deepseek-harness/tree/22a53e17f6b4c38096bfa655da76c46f2f9887b3) 与 master 快照 9e7a095。两个版本的 vendor/cordis 和 vendor/loader 目录一致，对应 4.2.1 和 1.2.1。以下为静态源码审查，未执行新版 DSH。Nexus 使用自主实现的 Rust 内核，不加载上游代码或插件。

| 上游行为 | Nexus 采用的规则 |
|---|---|
| [Context 与服务绑定](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/vendor/cordis/src/reflect.ts#L324-L360) 按隔离域登记，撤回后停止接纳新依赖 | 每个作用域有独立注册表，仅向工厂提供声明的直接依赖。作用域不授予访问权限 |
| [Fiber 就绪与换代](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/vendor/cordis/src/fiber.ts#L625-L735) 结合修订与依赖实现身份，忽略已过期的激活失败 | 登记和可调用分开。每次激活产生新实例，替换提供方时只重建依赖链 |
| [新版卸载顺序](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/vendor/cordis/src/fiber.ts#L734-L768) 先等待依赖方清理 | 消费者持有提供方的租约。实例先释放自身资源，再释放依赖。撤销后新请求无法取得旧实例 |
| [配置实验](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/scripts/cordis-core-lifecycle.spec.ts#L26-L102) 覆盖加载中反复更新和过期失败 | 首版串行变更，先验证候选配置，再替换。请求结束核对租约身份，禁止迟到响应冒充当前结果 |
| [Loader](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/vendor/loader/src/config/tree.ts#L109-L123) 等待任务结束，[启动层](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/packages/boot/app-boot/src/index.ts#L1378-L1400) 另行审计未激活项 | 启动前确认必需服务已就绪。缺依赖可等待，同一组依赖实例上的启动错误需显式重试。依赖撤回后转为等待，提供方换代或恢复时重新激活，旧错误不阻塞新实例 |
| [事件分发](https://github.com/DeepSeek-AI/deepseek-harness/blob/9e7a095/vendor/cordis/src/events.ts#L224-L264) 区分等待全部完成和同步通知 | 首轮保留生命周期状态查询。通用事件总线、脚本插件和跨进程调度后置 |

## 首轮边界

运行时管理进程内服务。作用域内每个名字只能有一个定义，显式更新与首次登记分开。允许依赖先于提供方登记，拒绝直接或间接循环。工厂同步构造，返回的 Rust 对象通过 Drop 管理资源。工厂与析构必须短时、无阻塞，不能回调注册表。异步业务调用持有租约，不跨 await 持有注册表锁。

撤销先停止发放新租约，现有调用可完成清理。旧结果提交前要同时核对实例、目录身份和访问授权。进程内实例身份不持久化，不能替代目录标识或授权代次。新旧实例可在清理期间短暂共存，独占写资源和强制取消不在本轮范围内。

组合目录用 `update_checked` 发布。按依赖顺序构造候选实例及其当前在线的下游，全部成功才切换。构造返回错误时释放候选对象，保留旧工厂、实例和租约。该保证限于注册表内的实例切换，不回滚工厂产生的外部副作用。此前未激活的消费者在发布后按正常规则恢复。普通 `update` 允许提供方独立换代，下游失败单独记录。

## 验收

用独立合成服务验证乱序注册、跨作用域同名、共享依赖、菱形依赖、循环拒绝、失败恢复、配置更新、旧请求和最终资源释放。服务端接入运行登记与组合目录，保留原有 HTTP 权限和只读接口。真实 SP 仅用于兼容回归。
