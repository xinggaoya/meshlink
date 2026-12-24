# 账号体系设计（替代房间口令）

> 状态：实现中。本文档是这一轮的**权威契约**，客户端与服务端都按它写。
> 上游：docs/superpowers/specs/2026-11-23-virtual-ip-mesh-design.md

## 0. 用户的决定

1. **客户端自助注册**：用户名 + 密码，服务端建账号（自托管服务器上也是各自建各自的账号）。
2. **登录即绑定**：新设备用账号密码登录，服务端自动把它加进该账号的设备列表。
3. **完全去掉房间**：不再有「房间口令」这种分组单位；分组单位是账号。
4. **账号数据内置在 meshlink-server**：自托管 = 自带账号功能。

## 1. 为什么「去掉房间」不等于「推翻现有链路层」

会合/中继/打洞的机制全部保留，只换「谁和谁在一个组」这件事：

- 现在的房间号 = `HMAC(口令派生的密钥, "meshlink-room")`（见 `core::auth::room_id`）。
- 账号体系里，**每个账号有一把随机 `room_key`**（服务端生成、登录时下发）。
  账号的房间号 = `HMAC(room_key, account_id)`——**和现在一样的算法，只是不再由用户输入口令**。
- 服务端在账号记录里缓存算好的 `room_id`（注册时查表，不做反推）。

于是：会合协议、打洞、边着色中继端口、虚拟 IP 分配**一行都不用改分组逻辑**，只有「房间号从哪来」变了。

## 2. 服务端

### 2.1 存储（`--data-dir/account.json`）

```json
{
  "accounts": {
    "<account_id>": {
      "id": "acct.<16 hex>",
      "username": "alice",
      "username_lower": "alice",
      "password_hash": "<hex>",       // PBKDF2-HMAC-SHA256(password, salt, 210_000 次)
      "salt": "<hex 16 字节>",
      "room_key": "<hex 32 字节>",
      "room_id": "<hex>",             // = HMAC(room_key, account_id)
      "created_at": "<rfc3339>",
      "devices": {
        "<device_id>": {
          "id": "node.<16 hex>",
          "name": "客厅 PC",
          "credential": "<hex 32 字节>",
          "bound_at": "<rfc3339>",
          "last_seen": "<rfc3339>"
        }
      }
    }
  }
}
```

- 原子写：写临时文件再 rename（和 `VipTable` 一致）。
- 账号 id：`acct.<16 hex>`；设备 id：`node.<16 hex>`（**沿用现有设备 id 格式**，虚拟 IP 表与设备表不用改）。
- 密码哈希：**PBKDF2-HMAC-SHA256**（用已有的 `sha2` + `hmac` 实现，不引新依赖；迭代 210_000 次）。
  登录时服务端只比较哈希，**不存密码、不存明文比对值**。

### 2.2 虚拟 IP 改成**全局唯一**

现在虚拟 IP 表的键是 `(房间, id)` → 不同账号的房间不同，但**两台不同账号的设备可能拿到同一个 100.66.0.1**，
在同一台机器上路由直接打架。

→ **裁决：虚拟 IP 表的键改成设备 id（全局唯一）**，表文件从 `vip.json` 的 `{(room,id): ip}` 改成 `{id: ip}`。
一个账号的设备之间照样互相直连（它们在同一个房间里），但 IP 不再跨账号冲突。

### 2.3 账号 API（TCP + TLS）

新增监听参数 `--api-listen <addr>`（默认 `0.0.0.0:8443`），与会合/中继的 UDP 端口分开。

**TLS 是必须的**：设备凭据与会话令牌是长期密钥，明文过公网等于把账号交出去。
- 服务端用 `rcgen` 生成**自签证书**并持久化到 `--data-dir/tls/{cert.pem,key.pem}`（首次启动生成，之后复用）。
- 客户端用 `rustls` 连接，采用 **TOFU**（首次连接接受并记住证书指纹，之后严格校验）。
  指纹存在数据目录里；指纹变了就报错并要求用户确认。

接口（`Content-Type: application/json`）：

| 方法 | 路径 | 请求 | 响应 |
|---|---|---|---|
| GET | `/api/salt?username=<u>` | — | `{salt, nonce}`（nonce 一次性，60 秒有效） |
| POST | `/api/register` | `{username, proof, device_name}` | `{account_id, token, room_key, device:{id, credential, name}}` |
| POST | `/api/login` | `{username, proof, device_name}` | 同上 |
| GET | `/api/devices` | `Authorization: Bearer <token>` | `[{id, name, last_seen, online}]` |
| POST | `/api/rename` | `Authorization` + `{id, name}` | `{ok:true}` |
| POST | `/api/remove` | `Authorization` + `{id}` | `{ok:true}`（移除设备，凭据立即失效） |
| POST | `/api/logout` | `Authorization` | `{ok:true}`（令牌作废） |

**密码不上明文网**：`proof = HMAC-SHA256(PBKDF2(password, salt), "meshlink-auth|" + nonce + "|" + username + "|" + action)`，
`action` ∈ {`register`, `login`}。服务端用同样的算法验证（它存的是 `PBKDF2(password, salt)` 的哈希，
所以要能算 `HMAC(derived, ...)` 就得存 `derived` 而不是 `PBKDF2(derived)`。
→ **裁决：服务端存 `derived = PBKDF2(password, salt)` 本身**（它已经是单向派生值，
被拿到也无法反推密码；再套一层 HMAC 不增加安全性，只是把「密码等价物」换个形状）。
于是 `proof = HMAC(derived, "meshlink-auth|"+nonce+"|"+username+"|"+action)`。

**令牌**：`token = 32 字节随机 hex`，服务端存 `sha256(token)`，客户端存明文。
每次 API 调用带 `Authorization: Bearer <token>`。

### 2.4 会合协议 v4：设备凭据

`/R3`（v3）→ `/R4`：

```
/R4 <room> <id> <alias_b64> <cands> <flags> <credential_b64>
```

服务端收到 `/R4` 时：
1. 按 `room` 查账号（`room_id` → account）。
2. 查该账号的设备里有没有 `credential` 匹配、且 `id` 与报文里的 `id` 一致 → 通过。
3. 不通过 → 丢弃（记一条 warn，不回错误——会合是 UDP 单向）。
4. 通过 → 正常注册（更新 `last_seen`）。

**为什么必须带凭据**：房间号是 HMAC，拿到房间号就能进房间（之前 M3/M7 修的就是这类问题）。
现在房间号只由服务端下发给登录过的客户端，攻击者拿不到；但**设备凭据**仍然要逐设备校验，
否则同一账号的设备之间仍可冒名。

## 3. 客户端

### 3.1 凭据存储（数据目录，0600）

`<data_dir>/account.json`：

```json
{
  "account_id": "acct.…", "username": "alice",
  "token": "<hex>", "room_key": "<hex>",
  "device": {"id": "node.…", "credential": "<hex>", "name": "客厅 PC"},
  "server": "https://mesh.example.com",
  "tls_fingerprint": "<hex>"
}
```

**对外地址走域名反代**：内置账号 API 不直接暴露 8443 端口，而是由 1Panel 站点
`mesh.example.com` 反代到 `127.0.0.1:8443`（证书复用已有的 `*.example.com` 通配证书）。
客户端默认地址因此是 `https://mesh.example.com`（标准 443 端口，证书链完整、可校验）。

### 3.2 登录/注册流程（客户端）

1. 用户填用户名 + 密码 → 客户端 `GET /api/salt?username=` 拿 salt + nonce →
   算 `derived = PBKDF2(password, salt)` → `proof = HMAC(derived, "meshlink-auth|nonce|username|login")` →
   `POST /api/login`。
2. 拿到 token / room_key / device{credential} → 存进 `account.json`。
3. 用 `room_key` 派生房间号 → 起 `link::Manager`（`room = HMAC(room_key, account_id)`）→ 注册 `/R4`。
4. 注册时带 `credential`。
5. 之后每次启动：读 `account.json` → 用 token 刷新设备列表 → 自动入网（不需要再输密码）。

### 3.3 设备列表 = 账号的设备

- **有哪些设备、叫什么** → 账号 API（`GET /api/devices`）。
- **在线吗、链路是直连还是中继、虚拟 IP 是多少** → 本地链路层（`Manager` 的成员表）。
- 两者合并：账号列表为准，链路层的信息按设备 id 覆盖；链路层里有、账号列表里没有的（自己刚绑定完还没同步）也显示。

### 3.4 自建服务器

设置里可以改服务器地址（`https://<host>[:<port>]`），改了就重新登录（凭据是按服务器存的）。
**内置服务器是默认值**（`https://mesh.example.com`），用户不用填。

**端口省略时按协议走**：写了 `https://` 就用 443、`http://` 就用 80；
不写协议（`host:port` 这种自建服务器的写法）仍按旧约定用 8443。

## 4. 迁移与兼容

- **旧客户端与服务端不互通**：协议升到 v4（ALPN 保持 `meshlink/2`？→ **改成 `meshlink/3`**，
  免得旧客户端连上来报些看不懂的错）。
- 旧的 `/R3`（v3）注册**一律丢弃**；服务端只认 `/R4`。
- 旧的房间模式**彻底删除**：客户端没有「房间口令」这个输入项；服务端的 `room` 只从账号来。
- 已经在跑的线上服务端要**重新部署**（协议与账号 API 一起上）。

## 5. 分工与验收

| 线 | 内容 | 验收 |
|---|---|---|
| S1 服务端 | 账号存储、PBKDF2、TLS、账号 API、会合 v4 校验、虚拟 IP 全局唯一 | 服务端单测 + 手工：注册 → 登录 → 设备列表；`/R4` 凭据错误被拒 |
| C1 客户端（core/daemon/cli） | 凭据存储、登录客户端、room_key 派生、注册带凭据、token 刷新 | 单测 + 手工：客户端登录后能入网 |
| U1 界面 | 登录/注册页、设备列表合并、自建服务器设置 | vitest 通过、无解释性文案 |

**端到端验收**：两台设备用**同一个账号**登录 → 互相看见 → 直连 → 互 ping 虚拟 IP。
