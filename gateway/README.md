# 轻述轻量听写与词库同步网关（`local-dictation-gateway`）

面向 1–2 vCPU、1–2 GB 内存 Linux VPS（支持 `x86_64` 与 Ampere `aarch64`）的纯 Rust 单二进制网关服务：

- **分设备鉴权**。`OPENAI_API_KEY` 只保存在 VPS 的 `/etc/local-dictation-gateway/gateway.env`（`0600`）。客户端使用各自的 `Bearer` 访问令牌，可按设备独立吊销。
- **实时识别与旧版兼容**：普通听写可边录边由网关转发给 OpenAI `gpt-live-transcribe`。整段上传继续使用 `/v1/audio/transcriptions`（默认 `gpt-transcribe`）。网关在内存中处理音频。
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
