# 本地发包演练

从仓库根目录运行 `python scripts/build_wheel.py`，再用 `python scripts/verify_wheels.py` 核对平台库。需要同时测试源码包时，运行 `maturin sdist -o dist`。

在工具环境安装 Twine 和 pypiserver，准备一个已安装 TqSdk 3.10.6 的测试虚拟环境，然后运行以下命令。这里以项目的 `.venv` 为例。

```sh
python -m pip install "twine>=6.1" pypiserver
python -m twine check --strict dist/*
python scripts/test_local_index.py --python .venv/bin/python
```

Windows 虚拟环境的解释器通常是 `.venv/Scripts/python.exe`。可重复传入 `--python` 来检查不同架构的测试环境。

脚本在回环地址上创建一次性索引，禁止回退到公共索引。它上传产物、核对上传前后的摘要，并让 pip 为每个测试环境选择本机兼容的 wheel。所选测试环境中的 tqsdk-ctp2 会被重新安装。脚本从仓库外的目录加载交易库和行情库，读取厂商版本，然后关闭索引并清理临时文件。

## GitHub Actions 构建

拉取请求、推送到 main 和手动运行触发 `build.yml`。0.1.1 起，Linux x86_64、Windows x86_64 和 macOS arm64 各使用标准 CPython 3.10、3.11、3.12、3.13、3.14 编译五个版本专用 wheel（`cp310-cp310` 到 `cp314-cp314`）。每个作业安装自己刚构建的 wheel，检查原生扩展后缀、构造账户并读取交易库和行情库的版本。15 个构建和兼容性测试作业均不登录柜台。Linux 的 glibc 基线为 2.17。另一个作业从源码包安装并检查加载。所有组合和源码包测试通过后，15 个 wheel 和一个源码包才会保存为 `verified-distributions`。

### 本地构建 Intel Mac wheel

在 Intel Mac 或安装了 x86_64 Rust 目标和 Intel Python 的 Apple Silicon Mac 上运行：

```sh
rustup target add x86_64-apple-darwin
python scripts/build_wheel.py --target x86_64-apple-darwin -i python3
```

将 `-i` 指向本机的 Intel Python；在该解释器的虚拟环境中安装生成的 wheel 后，可以用 `python scripts/check_wheel.py` 测试加载。该 wheel 可单独使用，不放入发布产物集。

## SimNow 启动检查

在仓库 Settings → Environments → `simnow` 中，添加两个独立的 environment secrets，名称为 `SIMNOW_USER_0` 和 `SIMNOW_PASS_0`。仅允许 main 分支使用此环境。请使用模拟账号，无需天勤账号。不要将账号或口令写入 YAML、仓库文件、issue 或手动运行参数。

只有上游仓库 main 的 push 和手动运行会进入此作业。拉取请求及发布作业没有 SimNow 凭据。涉及工作流和启动脚本的修改应在进入 main 前审查。GitHub 的日志掩码不能防止能修改受信任代码的人读取已传入的秘密，详见 [GitHub Actions Secrets](https://docs.github.com/en/actions/concepts/security/secrets)。

测试在独立进程中加载已安装 wheel，构造 `TqCtp2`，调用它实际使用的会话启动方法，等待首次账户快照并关闭。初始化包含认证、登录、结算确认和账户查询，不需要行情，不发报单或撤单。原生库输出丢弃，不保存账户快照或上传连接日志。该测试未覆盖完整 TqApi 的行情登录。

| 上海时段 | 尝试顺序 |
|---|---|
| 交易日日盘 09:00–11:30、13:00–15:15 | 依次尝试 30001、30002、30003 |
| 有夜盘的 21:00–次日 02:30 | 优先上述三个标准端口。在当天 16:00 以后，标准端口均失败可再尝试 40001 |
| 其他时段，当天 16:00 或以后 | 只尝试 40001 |
| 其他时段，当天 16:00 以前 | 标记 `OUTSIDE_WINDOW`，跳过连接 |

前置主机为 `182.254.243.31`。时段包含起点、不含终点，按各交易所标准交易时间的并集选择。上午商品期货小节休息时，中金所仍有开市品种。周末调休不作为交易日，节假日前的夜盘排除；普通周五夜盘延续到周六凌晨。日历来自工作流锁定的 chinese-calendar，应随年度休市安排更新。16:00 的判断按上海自然日，每个前置最多等待 55 秒。

作业摘要中的 `READY` 表示收到首个快照。未提供账号标记 `NO_SECRETS`，日历无覆盖标记 `CALENDAR_UNKNOWN`，当前时段全部可用候选都未能完成启动标记 `UNAVAILABLE` 并输出警告。这些运行状态不阻断离线打包验证。源码、安装或打包测试自身出错会使相应作业失败。

## 发布到 PyPI

首次发布前，在 PyPI 以项目所有者身份创建 [Trusted Publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/)。项目名为 `tqsdk-ctp2`，GitHub owner 为 `pseudocodes`，仓库为 `tqsdk-ctp2`，workflow 文件名为 `publish.yml`，environment 为 `pypi`。仓库的 `pypi` 环境仅允许 `v*` 标签部署。无需在 GitHub 保存 PyPI API token。

在 Cargo.toml 中设置拟发布版本，更新 Cargo.lock 并合并，确认构建测试通过，再为同一提交创建并发布 GitHub Release。标签使用 Python 包版本，例如版本 `0.1.1` 对应 `v0.1.1`。草稿、单独推送标签、普通提交和 main 上的手动演练均不上传 PyPI。发布工作流按标签指向的完整提交 SHA 查找本仓库 main 成功构建的 `verified-distributions`，核对标签、包版本和全部文件，再以相同的不可变 artifact ID 交给 PyPI 作业。缺失或过期时，先重新运行该提交的 main 构建，再重试发布流程。

演练时，在 Actions → Publish verified packages → Run workflow 选择 main，输入预期的版本标签（例如 `v0.1.1`）。演练会验证同一提交的构建产物，跳过 PyPI 上传。项目源码和厂商 CTP 运行库的许可范围见根目录 LICENSE 和 NOTICE。

### 签名服务中断后恢复发布

保留原版本标签、GitHub Release 和成功构建的产物。将恢复用工作流提交到 main，在该提交上创建独立的发布标签，例如 `v0.1.1-publish.1`。这个标签只标识执行恢复的代码，不改变 Python 包版本。不要为该标签创建新的 GitHub Release。

在 **Publish verified packages → Run workflow** 中选择恢复标签，填写原版本标签（例如 `v0.1.1`）并勾选 `recover`。工作流会解析原标签指向的提交，从其成功的 main 构建取得发行文件，与原 GitHub Release 的文件名、大小和 SHA-256 逐一核对。每个文件单独签名，临时错误只重试该文件。成功的签名保存 7 天，期间可用 **Re-run failed jobs** 补齐余下签名。

所有签名就绪后，上传作业会验证签名者、文件内容和哈希，使用相同的 PyPI Trusted Publisher 上传文件及其签名。PyPI 上已有的同名文件只在哈希一致时跳过。发生冲突时停止发布。PyPI 上的签名来源会显示实际执行恢复的工作流标签。
