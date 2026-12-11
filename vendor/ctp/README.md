# CTP 6.7.13 运行库

本目录保存从 ctp2rs 的 `ctp-dyn/api/ctp/v6.7.13` 复制的厂商文件。Linux 和 Windows 使用 20260225 版，macOS 使用 20260529 版。每个平台包含交易 API 和行情 API。

macOS 保留两个 framework 中的 `Versions/A`、资源及原有签名。安装包直接定位该版本目录中的可执行文件，无需在安装时创建符号链接。厂商文件未经重新签名。

[SHA256SUMS](6.7.13/SHA256SUMS) 记录各文件的 SHA-256，可用 `python scripts/verify_wheels.py` 核验 wheel 中的副本。第三方 CTP SDK 的使用和再分发遵循厂商条款。根目录 [Apache-2.0 许可证](../../LICENSE) 适用于本项目原创源码，具体范围见 [NOTICE](../../NOTICE)。
