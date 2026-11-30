# 轻述轻量听写与词库同步网关（`local-dictation-gateway`）

网关独立版本为 **0.4.0**（Git 标签 `gateway-v0.4.0`）。本版增加可选的整段转写多线路回退。启用后，整段上传依次尝试 Cloudflare、预算内的 OpenAI 和 DeepSeek，并在同一 SQLite 数据库中记录用量。

面向 1–2 vCPU、1–2 GB 内存 Linux VPS（支持 `x86_64` 与 Ampere `aarch64`）的纯 Rust 单二进制网关服务：

- **分设备鉴权**。`OPENAI_API_KEY` 只保存在 VPS 的 `/etc/local-dictation-gateway/gateway.env`（`0600`）。客户端使用各自的 `Bearer` 访问令牌，可按设备独立吊销。
- **实时识别与整段回退**。普通听写可边录边由网关转发给 OpenAI `gpt-live-transcribe`。整段上传默认使用 OpenAI `gpt-transcribe`，也可启用多线路回退。网关在内存中处理音频。
- **按需云端整理**。网关收到本次听写的明确请求后，将转录文字和相关术语发送至 OpenAI Responses API。默认模型是 `gpt-6-luna`，请求设置 `store: false` 和 `reasoning.effort: none`。整理超时、输出不完整或改动受保护内容时，返回原始转录。 [GPT-6 Luna 模型](https://developers.openai.com/api/docs/models/gpt-6-luna) [Responses API](https://developers.openai.com/api/reference/resources/responses/methods/create)
- **多端 SQLite 词库同步**：内置 `rusqlite`（`bundled`，零宿主机动态库依赖）维护用户已确认词条、手动词与高频/点赞技术词，支持跨设备去重合并与 `since_revision` 增量同步。

## 接口概览

| 方法与路径 | 鉴权 | 说明 |
| --- | --- | --- |
| `GET /healthz` | 无 | 健康与版本探针（无敏感信息） |
| `GET /v1/status` | `Bearer <device_token>` | 返回设备标识、识别就绪态、`cleanup_configured` 和词表版本号。兼容字段 `cleanup_ready` 和 `cleanup_model` 分别为 `false` 与空字符串 |
| `GET /v1/vocabulary?since_revision=N` | `Bearer <device_token>` | 拉取版本号 `> N` 的增量/全量同步词表 |
| `POST /v1/vocabulary/sync` | `Bearer <device_token>` | 上传本机词条并合并去重，返回服务端最新增量 |
| `POST /v1/dictate` | `Bearer <device_token>` | `multipart/form-data` 上传音频与元数据，返回原始转录及 `DictateResponse` 计时字段 |
| `GET /v1/dictate/stream` | `Bearer <device_token>` | WebSocket 接收实时音频，结束录制后返回与整段接口相同的终稿结构 |
| `POST /v1/cleanup` | `Bearer <device_token>` | JSON 文字整理，返回 `DictateResponse`，其中 `asr_ms` 为 `0` |

### 实时听写

网关 0.2.0 默认通过 `OPENAI_REALTIME_ASR_MODEL=gpt-live-transcribe` 启用实时识别。将该变量显式设为空值可保留整段上传服务并停用实时入口。客户端会在实时路径不可用时退回整段上传。代理到网关的线路须支持 WebSocket 升级。

客户端连通后发送与整段接口相同的元数据 JSON，设置 `cleanup_enabled: false`，再发送 24 kHz 单声道小端 PCM16 二进制帧。网关 0.3.0 在 `ready` 事件中添加 `cleanup_v1: true`。松键时送完余下音频，再发 `{"type":"finish"}`。当客户端收到能力标记且用户明确选择云端整理时，发送 `{"type":"finish","cleanup_v1":true}`。可以通过 `partial` 事件接收暂定文字，最终返回 `DictateResponse`。 [OpenAI 实时转录协议](https://developers.openai.com/api/docs/guides/realtime-transcription)

发送 `finish` 后可以发 `{"type":"skip_cleanup"}`，继续等待本次原始转录。已请求整理时，网关返回 `cloud_paused_during_cleanup`。取消整次录音时，关闭该录音的 WebSocket。

### 整段听写与本机识别

向 `/v1/dictate` 上传音频时，客户端设置 `cleanup_enabled: false`，以兼容旧版网关。网关 0.3.0 的该接口只识别。用户明确选择云端整理后，可将识别结果 POST 至 `/v1/cleanup`，JSON 字段为 `raw_text`、`strength`、`natural_paragraphs` 和 `hint_terms`。`raw_text` 最大 64 KiB，请求体最大 256 KiB。整理关闭时返回原文及 `cleanup_not_configured`。要停用服务器的整理功能，可将 `OPENAI_CLEANUP_MODEL` 设为空值。

### 可选整段回退

默认整段路径继续使用 OpenAI。设置 `GATEWAY_BATCH_ASR_MODE=cloudflare_first` 后，`/v1/dictate` 接收 Windows 的 16 kHz 单声道 PCM16 WAV，依次尝试 Cloudflare Whisper Large V3 Turbo、预算内的 OpenAI `gpt-transcribe` 和 DeepSeek ASR。遇到额度不足或上游失败时尝试下一家。每家至多调用一次，三家共用不超过 11 秒的网关 ASR 时间预算。原实时接口及文字整理独立工作。

- 用测试实例和独立 SQLite 数据库启用此模式，填写本机私有服务配置中的 `CLOUDFLARE_ACCOUNT_ID`、`CLOUDFLARE_API_TOKEN`、`OPENAI_API_KEY` 和 `DEEPSEEK_API_KEY`。测试 Windows 整段路径时在该实例显式设置 `OPENAI_REALTIME_ASR_MODEL=`。
- 使用 Cloudflare Workers Free 计划。网关按每次音频时长向上取整为秒，默认每天预留至多 12,000 秒（200 分钟），UTC 零点刷新。收到 Cloudflare 每日免费额度耗尽的错误码后，当天后续请求直接跳过该线路。此计数只覆盖使用同一网关数据库的流量。账户有其他 Workers AI 用量时，可用 `GATEWAY_CLOUDFLARE_DAILY_SECONDS` 下调本线路限额。 [Cloudflare 计费](https://developers.cloudflare.com/workers-ai/platform/pricing/)
- OpenAI 整段回退默认累计预留最多 5,000 美分（50 美元），以 `gpt-transcribe` 每分钟 0.0045 美元计算，只覆盖这条回退线路。保留 SQLite 数据库即可跨重启继续计数，无定期重置。请求发出前预留费用；网络失败时也保留已预留金额，因为上游可能已经开始处理。`GATEWAY_OPENAI_BATCH_BUDGET_CENTS=0` 可跳过 OpenAI，用于验证 DeepSeek。DeepSeek 按服务方价格收费。 [OpenAI 计费](https://platform.openai.com/pricing/) [DeepSeek ASR](https://api-docs.deepseek.com/guides/asr/)

## 本机测试与跨架构静态编译

编译与测试建议将 `CARGO_TARGET_DIR`、`TEMP`、`TMP` 指向大容量磁盘目录：

```powershell
$env:CARGO_TARGET_DIR = "E:\Projects\local-dictation\.cache\gateway-target"
$env:TEMP = "E:\Projects\local-dictation\.cache\tmp"
$env:TMP = "E:\Projects\local-dictation\.cache\tmp"
cargo test --locked --offline --manifest-path gateway/Cargo.toml
```

面向 1–2 GB 小内存 VPS 请勿在远端编译，在本机使用 `cargo zigbuild` 交叉编译纯静态二进制：

```powershell
# x86_64 Linux VPS
cargo zigbuild --manifest-path gateway/Cargo.toml --release --target x86_64-unknown-linux-musl

# Oracle Ampere aarch64 Linux VPS
cargo zigbuild --manifest-path gateway/Cargo.toml --release --target aarch64-unknown-linux-musl
```

## 一键安全部署

详见 `gateway/deploy/`：

- `local-dictation-gateway.service`：带内存上限与文件系统隔离保护的 `systemd` 服务单元
- `Caddyfile.example` / `nginx-dictation-gateway.conf`：HTTPS / 本地反向代理配置示例（亦支持直接挂载 Cloudflare Zero Trust Tunnel `http://127.0.0.1:8787`）
- `gateway.env.example`：服务端环境变量模板
- `deploy-oracle-vps.ps1` 在首次安装时读取本机 `.env.local`，通过 SSH 标准输入写入远端的 `gateway.env`（`0600`）。检测到现有环境文件时，仅替换二进制并重启服务，沿用原环境文件、服务单元和 SQLite 数据库。已有环境文件可以继续使用，0.3.0 忽略旧整理提供方的变量。

### 验收后的保留规则

- 测试验收通过后，停用独立测试实例，清理测试程序、临时数据库、上传样本和测试配置副本，只保留验收结果和程序校验值。为排查故障需要保留测试材料时，记录用途和清理日期。
- 生产验收通过后，核对回滚程序和配置的校验值以及 SQLite 快照的完整性，保留最近两份可用的生产回滚备份。清理范围限于已核对的备份和测试归档目录。
