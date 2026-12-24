//! 房间密钥、会合房间号与握手认证。
//!
//! 房间名（口令）就是两端的共享密钥，但它不能出现在线路上，也不能出现在会合服务器的日志里：
//!
//! * 会合时报的是**房间号** = `HMAC(密钥, "rendezvous")` 的前 16 字节。
//!   路上的人和会合服务器都只看到房间号，拿它推不回房间名。
//! * QUIC 用的是自签证书、客户端不校验证书链，所以身份靠**握手后的证明**来认：
//!   证明 = `HMAC(密钥, 角色 | EKM)`，EKM 是本次 TLS 握手导出的密钥材料。
//!   中间人两头各握一次手，两边 EKM 不一样，转发过来的证明对不上——这就是通道绑定，
//!   不需要 PKI，也不怕中间人。

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// 客户端角色标记。
pub const ROLE_CLIENT: &[u8] = b"client";
/// 服务端角色标记。
pub const ROLE_SERVER: &[u8] = b"server";

/// 证明长度（HMAC-SHA256）。
pub const PROOF_LEN: usize = 32;

/// 由房间口令派生出会合服务器使用的房间号。
pub fn room_id(secret: &[u8]) -> String {
    let digest = mac(secret, &[b"rendezvous".as_slice()]);
    hex::encode(&digest[..16])
}

/// 账号体系的房间号域分隔前缀（`room_id_from_key` 用）。
///
/// 与服务端（`crates/meshlink-server`）必须**逐字节一致**。
pub const ROOM_TAG: &[u8] = b"meshlink-room|";

/// 由账号的 `room_key` 派生这个账号的房间号。
///
/// 账号体系里房间号不再由用户口令派生，而是由**服务端下发**的 `room_key` 派生：
///
/// ```text
/// room_id = hex(HMAC-SHA256(room_key, "meshlink-room|" + account_id))
/// ```
///
/// * `room_key` 是 32 字节随机数（账号体系里以 hex 字符串存储，调用方先 hex 解码）；
/// * 输出是 32 字节 HMAC 的**完整** hex（64 个字符），**不截断**；
/// * `account_id` 混进 HMAC 的消息里，所以不同账号即使用同一个 `room_key` 也不会撞房间。
///
/// **服务端必须用同一个算法**：算出来不一样，两台设备就进不了同一个房间
/// （单测里钉了常量向量，两边对同一个常量）。
pub fn room_id_from_key(key: &[u8], account_id: &str) -> String {
    let digest = mac(key, &[ROOM_TAG, account_id.as_bytes()]);
    hex::encode(&digest)
}

/// 由房间口令派生中继键。
///
/// 两端各自算出来的必须一致：房间号加上两个 id（按字典序排过），
/// 谁先谁后不影响结果。
pub fn relay_key(room: &str, id_a: &str, id_b: &str) -> String {
    let (lo, hi) = if id_a <= id_b {
        (id_a, id_b)
    } else {
        (id_b, id_a)
    };
    format!("{room}|{lo}|{hi}")
}

/// 计算 HMAC-SHA256。
pub fn mac(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    for part in parts {
        m.update(part);
    }
    m.finalize().into_bytes().to_vec()
}

/// 计算握手证明：`HMAC(密钥, 角色 | EKM)`。
pub fn proof(secret: &[u8], role: &[u8], ekm: &[u8]) -> [u8; PROOF_LEN] {
    let mut out = [0u8; PROOF_LEN];
    out.copy_from_slice(&mac(secret, &[role, ekm]));
    out
}

/// 握手密钥的**摘要**（前 8 个 hex 字符）。
///
/// **只用于排查**：两端必须用同一个密钥，但密钥本身不能进日志。
/// 摘要一样 → 密钥一样；不一样 → 两端的密钥不一致（去比对这个值）。
pub fn secret_digest(secret: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret);
    hex::encode(hasher.finalize())[..8].to_string()
}

/// 校验证明（定长比较，避免时序侧信道）。
pub fn verify_proof(expected: &[u8], got: &[u8]) -> bool {
    if expected.len() != got.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(got.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// 会合注册的**挑战应答**证明（协议 v5）。
///
/// ```text
/// proof = HMAC-SHA256(设备凭据, "meshlink-reg-v5|" + 随机数 + "|" + 房间号 + "|" + 节点ID)
/// ```
///
/// **为什么要有它**：以前注册报文里带的是**设备凭据本身**（每 500 ms 明文一次），
/// 任何能嗅探到会合 UDP 的人都能拿到长期凭据 → 冒名进网。
/// 现在服务端先发一个随机数（`/C`），客户端拿它算证明 —— **凭据不上网**。
///
/// 随机数是一次性的（服务端每次挑战都换新的）→ 截获的证明**不能重放**。
///
/// **服务端必须用同一个算法**（`crates/meshlink-server` 里有一份）——
/// 算出来不一样，设备就注册不上去（单测里钉了常量向量，两边对同一个常量）。
pub const REG_TAG: &[u8] = b"meshlink-reg-v5|";

/// 算注册证明。
///
/// 消息的拼法：`"meshlink-reg-v5|" + 随机数 + "|" + 房间号 + "|" + 节点ID`
/// （**与服务端那份逐字节一致** —— 随机数后面那个 `|` 别漏）。
pub fn reg_proof(credential: &[u8], nonce: &[u8], room: &str, id: &str) -> Vec<u8> {
    mac(
        credential,
        &[REG_TAG, nonce, b"|", room.as_bytes(), b"|", id.as_bytes()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 房间号与口令一一对应且不泄露口令() {
        let secret = b"super-secret-room";
        let id = room_id(secret);
        assert_eq!(id.len(), 32);
        assert!(!id.contains("super"));
        assert_ne!(id, room_id(b"other-room"));
    }

    #[test]
    fn 中继键两端一致() {
        let key = relay_key("room", "host.aa", "view.bb");
        assert_eq!(key, relay_key("room", "view.bb", "host.aa"));
        assert_ne!(key, relay_key("room", "host.aa", "view.cc"));
    }

    #[test]
    fn 证明绑定角色和握手材料() {
        let secret = b"k";
        let ekm = [1u8; 32];
        let client = proof(secret, ROLE_CLIENT, &ekm);
        let server = proof(secret, ROLE_SERVER, &ekm);
        assert_ne!(client, server);
        assert!(verify_proof(&client, &client));
        assert!(!verify_proof(&client, &server));
    }

    #[test]
    fn 注册证明绑定了随机数房间与节点() {
        let cred = b"device-credential";
        let nonce = [7u8; 16];
        let base = reg_proof(cred, &nonce, "room", "node.1");
        // 随机数、房间、节点、凭据，任何一个变了证明就变。
        assert_ne!(base, reg_proof(cred, &[8u8; 16], "room", "node.1"));
        assert_ne!(base, reg_proof(cred, &nonce, "room2", "node.1"));
        assert_ne!(base, reg_proof(cred, &nonce, "room", "node.2"));
        assert_ne!(base, reg_proof(b"other", &nonce, "room", "node.1"));
        // 同一个输入必须算出同一个值（服务端与客户端要对上）。
        assert_eq!(base, reg_proof(cred, &nonce, "room", "node.1"));
    }

    /// **常量向量**：客户端与服务端各有一份实现，
    /// 这个向量钉住「算出来必须一模一样」——
    /// 两边不一致的话，设备注册不上去（而且现象很隐蔽：日志里只有「注册被拒」）。
    #[test]
    fn 注册证明的常量向量() {
        let proof = reg_proof(
            b"0123456789abcdef0123456789abcdef",
            &[1, 2, 3, 4],
            "room",
            "node.1",
        );
        assert_eq!(
            hex::encode(proof),
            "2b135fbcd2b53049e33b55b2eca5817d5f95716b9b9fb7b4e2c34d8572a54221"
        );
    }
}
