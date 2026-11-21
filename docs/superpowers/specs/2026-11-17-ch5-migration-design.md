# ch5基线纠偏设计

用户明确要求改为ch5、再次完整阅读背景、检查其他偏差并长期遵循。此前第二周草案只提交文档，保留于原个人分支；本工作另开feat/a-ch5-baseline，基线8cef46b。

采用上游ch5@a55bd55完整os/user源码与GPL，复用现有Rust1.99.1。原版完整教学测试已实际通过。方案选择：RV默认内核替换为os/的完整ch5；kernel/仅保留LA启动探路，根Make统一调度。只添加一个可选ch5演示而默认继续ch1不能满足用户选择；把全部ch5立刻移植LA会提前实现第三周用户态，故不采用。

默认RV以原有forkexec作为initproc，真实fork/exec hello_world/wait/exit并关机；可选usertests运行上游完整教学测试，可选initproc启动交互shell。程序均保留上游来源，不记作本队新写比赛功能。生成应用表位于OUT_DIR，选择入口与ELF变化必须触发重链接；不污染源码或复制旧initproc覆盖原产物。

22个锁定依赖由cargo vendor原样提供，保留校验和许可证；根/os/user分别锁定。root Cargo仅构建LA；os/user有明确RV目标和链接脚本。构建脚本显式target-dir、覆盖继承的RUSTFLAGS/CARGO_ENCODED_RUSTFLAGS及选择入口变量，统一all生成两个真实ELF。check覆盖两架构和教学运行，validate保持14项故障/恢复矩阵并额外要求RV用户生命周期。保留A早期致命异常诊断，正常初始化后由ch5正式trap接管。

回归必须先证明原ch1无法通过ch5验收，再证明迁移后真实U-mode输出、父子进程回收和init退出。增加日志判定的缺失/顺序/错误退出拒绝，验证修改用户ELF和链接布局会重建。全文更新来源、背景对齐、现状/历史文档和AI说明；AGENTS/contract固化用户选择，避免后续仅凭记忆。

最终原生、干净导出与禁网Docker均验收；独立review后个人分支PR到bootstrap，不自行合并、不更新B/C或main。官方成绩、EXT4、完整LA用户态均不在本次迁移宣称中。
