
# BLANE - 基于 Rust 的轻量化加密局域网通信工具

[English](/README.md) | **中文**

[![License: GPL v3+](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](/LICENSE.txt)
[![Rust](https://img.shields.io/badge/rust-1.80%2B-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20Android-green.svg)](#平台支持)
[![CI](https://github.com/DXHM/BLANE/actions/workflows/ci.yml/badge.svg)](https://github.com/DXHM/BLANE/actions/workflows/ci.yml)
[![Tests](https://img.shields.io/badge/tests-13%20passing-brightgreen.svg)](#测试)

一个中继 + 终端客户端，用于局域网内的群聊、私聊与文件传输：**X25519 握手**、
**ChaCha20-Poly1305 传输加密**、**可选的端到端加密房间**。不依赖 OpenSSL、不依赖
GTK，也不需要任何系统库，每个平台一个可执行文件。

![BLANE 演示](docs/images/blane-demo.gif)

*同一中继上的两个客户端：E2EE 房间消息、280 KB 文件的 SHA-256 校验传输、切换房间、
ping。画面由真实运行日志渲染（`docs/images/demo-chat.png`、`docs/images/demo-server.png`）。*

---

## 立项故事

这个项目诞生在某次 CTF 线下赛（🚄⛰💧☔）之后。现场断网、时间紧张，队伍分散在场馆
不同角落，想交换一句提示、传一个 payload 或者一个文件，只能靠 U 盘、喊话和临时热点。
BLANE 就是那天想要的东西：起一个中继，大家从终端连进来，链路上全程加密。

第一版（v0.1）是个半成品：OpenSSL 的 RSA、UDP 明文广播、一个根本编不过的 GTK 壳，
协议只会传裸字符串。**v0.2 是一次彻底的重写**，内容见下。

## 功能特点

| | |
|---|---|
| **传输安全** | X25519 ECDH 握手、HKDF-SHA256 派生、ChaCha20-Poly1305 AEAD 帧、收发独立密钥、单调 nonce 计数器、抗重放 |
| **房间** | 默认 `#lobby`，可自由 join/part，成员列表，进房自动回放该房间的历史消息 |
| **端到端加密** | `--key <口令>` 用 Argon2id 派生房间密钥，中继只能看到 `[encrypted]` 密文 |
| **私聊** | `/msg @名字 内容`，由中继定向转发，可跨房间 |
| **文件传输** | `/file <路径>`，分片中继、上限 64 MB、两端 SHA-256 校验、带进度显示 |
| **发现** | UDP 广播探测（`blane-client discover`），不用记 IP |
| **身份** | 本地持久化 X25519 密钥对，每个昵称后面显示短指纹（如 `9e48-0857`） |
| **加固** | 昵称/房间名/文件名净化、600 帧/秒限流、单帧 96 KB 上限、握手行 8 KB 上限、历史条数有界 |
| **移动端核心** | `blane-mobile` 同时提供 C ABI 与 JNI 桥（`libblane_mobile.so`），可直接接 Android |
| **跨平台** | 用同一个 workspace 出 Linux / Windows / Android 三套产物，加密部分不需要 C 工具链 |

## 架构

```
┌────────────┐   TCP 14514（AEAD 加密帧）  ┌────────────┐
│ blane-     │◄───────────────────────────►│ blane-     │
│ client     │                             │ server     │
└────────────┘                             └────────────┘
      ▲                                      ▲      ▲
      │ UDP 14515 发现探测                    │      │
      └──────────────────────────────────────┘      │
                                                    │
┌────────────┐   C ABI / JNI                        │
│ Android    │◄──────────────────────────────────────┘
│ (Kotlin)   │        libblane_mobile.so
└────────────┘
```

- `blane-core` —— 协议类型、加密、帧、发现，零 OS 依赖。
- `blane-server` —— 中继：房间、在线状态、历史、文件中继、管理台。
- `blane-client` —— 终端客户端（`chat` / `discover` / `keygen`）。
- `blane-mobile` —— 同一套客户端内核的 C ABI / JNI 共享库。

细节：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)；线格式：[docs/PROTOCOL.md](docs/PROTOCOL.md)；
编译说明：[docs/BUILD.md](docs/BUILD.md)。

## 快速开始

```bash
git clone https://github.com/DXHM/BLANE.git
cd BLANE
cargo build --release
```

在“主机”上起中继：

```bash
./target/release/blane-server --bind 0.0.0.0:14514 --name "BLANE Relay" \
    --motd "CTF 现场专用 · 端到端加密房间" --history 50
```

局域网里任意一台机器加入：

```bash
./target/release/blane-client --server 192.168.1.10:14514 --name alice --room lobby
```

想要房间端到端加密？大家用同一个口令即可：

```bash
./target/release/blane-client --server 192.168.1.10:14514 --name alice --key 'flag{lan_party}'
```

这时中继的控制台上只会显示 `[chat] #lobby alice: [encrypted]` —— 它读不到内容，
口令永远不出客户端。

忘了中继 IP？

```bash
./target/release/blane-client discover --timeout 2
```

## 客户端命令

```
/help                 显示帮助
/who                  当前房间的成员
/rooms                中继上的房间列表
/join #room           加入其它房间
/part                 离开当前房间
/msg @名字 内容        私聊某个人
/file <路径>           向当前房间发文件
/nick <名字>           改昵称
/key <口令>            设置房间口令（端到端加密）
/me <动作>             动作消息
/ping                  与中继做一次往返时延测试
/clear                 清屏
/quit                  退出
```

收到的文件保存在 `--downloads`（默认 `blane_downloads/`），文件名带发送者的短 id，
并用发送方给出的 SHA-256 校验；校验不一致会明确报错，而不是默默收下一个坏文件。

## 服务端管理台

```
/who              查看在线客户端
/rooms            查看房间与人数
/motd <文本>       修改每日公告
/kick <名字>       踢掉某个客户端
/stop             关闭中继
```

常用参数：`--bind <地址>`、`--max-clients <n>`、`--history <n>`、
`--discovery-port <n>`、`--no-discovery`、`--identity <路径>`、`--quiet`。

## 安全模型

- **握手**：明文一行 `BLNE-HELLO`，携带客户端 X25519 公钥与随机 nonce；中继回
  `BLNE-WELCOME`，带自己的公钥与 nonce。
- **会话密钥**：`HKDF-SHA256(X25519 共享密钥, salt = 客户端 nonce ‖ 服务端 nonce,
  info = "BLANE/v1/session")`，再拆成收发两把独立密钥。
- **加密帧**：`[magic "BLNE"][u32 大端长度][AEAD 密文]`，12 字节 nonce 后 8 字节是
  单调计数器，重放或乱序的帧会直接解密失败。
- **房间 E2EE**：Argon2id(口令, salt = SHA-256("BLANE/v1/room/<房间名>")) 派生
  ChaCha20-Poly1305 密钥，消息体为 `base64(nonce ‖ 密文)`，中继只转发 blob。
- **身份**：X25519 私钥落盘保存，并以 4 字节指纹展示，方便发现对方换过密钥。

**它不是**：不是 Tor 的替代品；跨进程重启没有前向保密；没有密钥透明性；恶意中继
仍然可以丢包或打乱顺序（但它读不到 E2EE 房间的内容）。口令请按“共享秘密”对待，
每场活动换一次。

## 平台支持

| 目标 | 产物 | 做法 |
|---|---|---|
| Linux x86_64 | `blane-server`、`blane-client`（ELF） | `cargo build --release` |
| Windows x86_64 | `blane-server.exe`、`blane-client.exe` | `rustup target add x86_64-pc-windows-gnu` + llvm-mingw，或原生 MSVC |
| Android arm64 / armv7 / x86_64 | `libblane_mobile.so` | Android NDK + `cargo-ndk` |
| 任意 | 库 | `blane-mobile` 的 C ABI / JNI |

每个 tag 的预编译产物在 [Releases](https://github.com/DXHM/BLANE/releases) 页面，
[v0.2.0](https://github.com/DXHM/BLANE/releases/tag/v0.2.0) 已包含 Linux、Windows 与
Android 三套产物。
CI（`.github/workflows/ci.yml`）每次提交都会交叉编译 Linux / Windows / Android；
`release.yml` 会把产物挂到 GitHub Release 上。

## 测试

```bash
cargo test          # 核心 11 个单测 + 2 个真实中继端到端测试
```

端到端测试会在 `127.0.0.1` 上真起一个中继、连两个加密客户端，验证：Welcome/Joined
的顺序、房间广播、E2EE 解密、私聊、50 KB 文件分三片的 SHA-256 校验，以及重名昵称
被 `join_denied` 拒绝。

## Android

`crates/blane-mobile` 编出 `cdylib`，导出纯 C ABI（`blane_start`、`blane_poll`、
`blane_send`、`blane_command`、`blane_stop` 等），加 `--features jni` 后还会导出
`Java_com_dxhm_blane_Native_*` 供 [`android/`](android/README.md) 里的示例 App 使用。
事件以 JSON 字符串返回：

```json
[{"type":"message","room":"lobby","from":"alice","text":"你好","ts":1764...}]
```

## 项目结构

```
crates/blane-core      协议 · 加密 · 帧 · 发现           （11 个单测）
crates/blane-server    中继、房间、历史、管理台           （2 个端到端测试）
crates/blane-client    终端客户端（chat / discover / keygen）
crates/blane-mobile    Android 用 C ABI + JNI
android/               Kotlin 示例工程（Gradle + jniLibs）
docs/                  协议、架构、编译文档、演示截图
scripts/               构建脚本（全平台 / Android）
```

## 贡献

欢迎 issue 和 PR —— 尤其欢迎协议评审、Android UI 和帧层 fuzzing。提交前请跑
`cargo fmt`、`cargo clippy`、`cargo test`。

[<img alt="DXHM" src="https://avatars.githubusercontent.com/u/69539047?v=4" width="90">](https://github.com/dxhm)

## 许可证

[![GPLv3+](https://www.gnu.org/graphics/gplv3-or-later.png)](https://www.gnu.org/licenses/gpl-3.0.txt)

GPL-3.0-or-later，见 [LICENSE.txt](/LICENSE.txt)。

## 打赏 ☕

<img src="https://raw.githubusercontent.com/DXHM/DXHM/main/tipcode.jpg" title="tipcode" height="50%" width="50%">

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=DXHM/BLANE&type=Date)](https://star-history.com/#DXHM/BLANE&Date)
