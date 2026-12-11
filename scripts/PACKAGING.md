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

拉取请求、推送到 main、手动运行及发布 GitHub Release 都会构建四个 CPython 3.9+ ABI3 wheel 和一个源码包。每个 wheel 在相应系统上用 Python 3.12 和 3.9 安装并加载交易库、行情库。Linux 的 glibc 基线为 2.17。另一个作业从源码包安装并检查加载。完整产物集通过元数据、平台和厂商文件校验后保存为 `verified-distributions`。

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

首次发布前，在 PyPI 以项目所有者身份创建 [Trusted Publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/)。项目名为 `tqsdk-ctp2`，GitHub owner 为 `pseudocodes`，仓库为 `tqsdk-ctp2`，workflow 文件名为 `wheels.yml`，environment 为 `pypi`。仓库的 `pypi` 环境仅允许 `v*` 标签部署。无需在 GitHub 保存 PyPI API token。

在 Cargo.toml 中设置拟发布版本，更新 Cargo.lock 并合并，确认构建测试通过，再为同一提交创建并发布 GitHub Release。标签使用 Python 包版本，例如版本 `0.1.0` 对应 `v0.1.0`。草稿、单独推送标签、普通提交或手动运行均不上传 PyPI。发布事件会重新构建和测试该标签的五个文件，只有标签和完整产物匹配后，发布作业才用短期 OIDC 凭据上传同一份已验证的文件。公开发布前还需确认项目许可和厂商库的再分发条件。
