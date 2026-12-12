# alinko-updater

Windows x64 桌面应用更新库，MIT 授权。默认功能提供产品清单校验、限制下载大小的 SHA-256 流式校验、受管文件替换和逆序回滚。应用保留自己的界面、镜像策略及退出和就绪条件。

启用 `desktop` 后可调用 `desktop::metadata`、`desktop::prepare` 和 `desktop::run_helper`。在后台获取清单，用 `Product::validate` 核验身份和版本。得到用户确认后准备包，助手就绪且应用可安全退出时调用 `Permit::authorize`，随后退出。丢弃许可取消交接。助手需要在主程序单实例检查之前分流。新进程在初始化成功后向约定的健康回执文件原子写入三段版本号（预发布保留后缀）。

仅应用完整发行包。只替换产品受管路径，不迁移数据或修改安装器注册信息。安装失败时尝试恢复文件。断电或强制终止助手后可能需要使用暂存目录内的 journal.jsonl 和 rollback 手动恢复。下载依赖 HTTPS 和发布方提供的哈希，没有独立签名。默认功能使用 semver、serde、serde_json、sha2。桌面功能另使用 ureq 和 zip。版本以 Cargo.lock 为准。

本地执行 `cargo test --locked --all-features`。测试使用临时目录和独立助手进程，不更新本机应用。
