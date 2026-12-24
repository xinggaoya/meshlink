//! TLS：自签证书。
//!
//! 设计文档 §2.3：**TLS 是必须的** —— 设备凭据与会话令牌是长期密钥，
//! 明文过公网等于把账号交出去。
//!
//! * 证书由 [`rcgen`] 生成，持久化到 `--data-dir/tls/{cert.pem,key.pem}`；
//!   首次启动生成，之后**复用**（换了证书，客户端记住的指纹就对不上，会被 TOFU 拦下来）。
//! * 证书带 SAN（DNS 名 + IP），客户端连 `https://<host>:8443` 时名字要对得上。
//! * 有效期很长（rcgen 默认 1975 → 4096），省得几年后要重来一轮指纹确认。
//!
//! ## 指纹算法（客户端要用同一个）
//!
//! ```text
//! fingerprint = hex(sha256(证书的 DER))
//! ```
//!
//! DER 就是把 PEM 去掉 `-----BEGIN/END CERTIFICATE-----` 两行和换行之后的 base64 解码结果。
//! 客户端从 TLS 握手里拿到的本来就是 DER，直接 `sha256` 再 hex 即可。
//! 见 [`fingerprint`] 与 [`fingerprint_der`]。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};

/// 证书文件名（放在 `--data-dir/tls/` 下面）。
pub const CERT_FILE: &str = "cert.pem";
/// 私钥文件名。
pub const KEY_FILE: &str = "key.pem";

/// 证书里带的 SAN：DNS 名 + IP。
///
/// 客户端连的是 `https://<host>:8443`，`<host>` 必须在 SAN 里；
/// 本机测试用 `localhost` / `127.0.0.1` / `::1`。
pub const SUBJECT_ALT_NAMES: &[&str] = &[
    "localhost",
    "meshlink-server",
    "meshlink.local",
    "127.0.0.1",
    "::1",
];

/// 服务端支持的 ALPN。
///
/// 客户端**不**发 ALPN 也行（rustls 的客户端不要求服务端选中）；
/// 发了的话必须在上面这几个里，否则握手直接被拒（`no_application_protocol`）。
pub const ALPN_PROTOCOLS: &[&[u8]] = &[b"meshlink/3", b"meshlink/2", b"http/1.1"];

/// 确保数据目录里有自签证书；没有就生成一份。
///
/// 返回 `(证书路径, 私钥路径)`。已有就**复用**（不重新生成 —— 换了指纹客户端要重新确认）。
pub fn ensure_cert(dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(dir)?;
    let cert_path = dir.join(CERT_FILE);
    let key_path = dir.join(KEY_FILE);
    if cert_path.exists() && key_path.exists() {
        return Ok((cert_path, key_path));
    }

    let mut params = rcgen::CertificateParams::new(
        SUBJECT_ALT_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<String>>(),
    )
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("证书参数不合法：{e}")))?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "meshlink-server");
    dn.push(rcgen::DnType::OrganizationName, "meshlink");
    params.distinguished_name = dn;
    // **不能**标成 CA：webpki 不许把 CA 证书当服务端证书用（`CaUsedAsEndEntity`）。
    // 客户端要么用 TOFU 自定义校验器（推荐），要么把这张自签证书放进 `RootCertStore` 直接信任。

    let key_pair =
        rcgen::KeyPair::generate().map_err(|e| io::Error::other(format!("生成私钥失败：{e}")))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| io::Error::other(format!("自签失败：{e}")))?;

    write_atomic(&cert_path, cert.pem().as_bytes())?;
    write_atomic(&key_path, key_pair.serialize_pem().as_bytes())?;
    tracing::info!(
        "生成自签证书 {}（SAN：{}）",
        cert_path.display(),
        SUBJECT_ALT_NAMES.join("、")
    );
    Ok((cert_path, key_path))
}

/// 由证书与私钥装配 TLS 服务端配置。
pub fn server_config(cert: &Path, key: &Path) -> io::Result<Arc<ServerConfig>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("读证书 {}：{e}", cert.display()),
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("解析证书 {}：{e}", cert.display()),
            )
        })?;
    if certs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("证书 {} 里没有证书", cert.display()),
        ));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("读私钥 {}：{e}", key.display()),
        )
    })?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("装配 TLS 配置失败：{e}"),
            )
        })?;
    config.alpn_protocols = ALPN_PROTOCOLS.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(config))
}

/// 证书指纹：`hex(sha256(DER))`。
///
/// 输入是 PEM（`cert.pem` 的内容）；客户端从握手拿到的是 DER，用 [`fingerprint_der`]。
pub fn fingerprint(cert_pem: &[u8]) -> String {
    match pem_to_der(cert_pem) {
        Some(der) => fingerprint_der(&der),
        // 不是 PEM 就按原始字节算（总比报错强，但正常路径不会走到这里）。
        None => fingerprint_der(cert_pem),
    }
}

/// 证书指纹：`hex(sha256(DER))`。
pub fn fingerprint_der(der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(der);
    hex::encode(hasher.finalize())
}

/// PEM → DER（去掉头尾两行，剩下的 base64 解码）。
pub fn pem_to_der(pem: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(pem).ok()?;
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN") {
            inside = true;
            continue;
        }
        if line.starts_with("-----END") {
            break;
        }
        if inside {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return None;
    }
    STANDARD.decode(body).ok()
}

/// 原子写（临时文件 + rename）。
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn 证书会生成一次_之后复用() {
        let dir = TempDir::new().unwrap();
        let tls_dir = dir.path().join("tls");
        let (cert, key) = ensure_cert(&tls_dir).unwrap();
        assert!(cert.exists() && key.exists());
        let first = fs::read(&cert).unwrap();
        // 再来一次：还是同一张证书
        let (cert2, _) = ensure_cert(&tls_dir).unwrap();
        assert_eq!(cert, cert2);
        assert_eq!(fs::read(&cert2).unwrap(), first);
    }

    #[test]
    fn 证书能装成_tls_配置() {
        let dir = TempDir::new().unwrap();
        let (cert, key) = ensure_cert(&dir.path().join("tls")).unwrap();
        let config = server_config(&cert, &key).expect("装配 TLS 配置");
        assert_eq!(config.alpn_protocols.len(), ALPN_PROTOCOLS.len());
    }

    #[test]
    fn 指纹是_sha256_的_der() {
        let dir = TempDir::new().unwrap();
        let (cert, _key) = ensure_cert(&dir.path().join("tls")).unwrap();
        let pem = fs::read(&cert).unwrap();
        let der = pem_to_der(&pem).expect("PEM 能解出 DER");
        assert!(!der.is_empty());
        // 指纹 = hex(sha256(DER))
        assert_eq!(fingerprint(&pem), fingerprint_der(&der));
        assert_eq!(fingerprint(&pem).len(), 64);
        // 同一张证书两次算出来一样
        assert_eq!(fingerprint(&pem), fingerprint(&pem));
    }

    #[test]
    fn 指纹认得出_不同的证书() {
        let dir = TempDir::new().unwrap();
        let (cert_a, _) = ensure_cert(&dir.path().join("a")).unwrap();
        let (cert_b, _) = ensure_cert(&dir.path().join("b")).unwrap();
        assert_ne!(
            fingerprint(&fs::read(&cert_a).unwrap()),
            fingerprint(&fs::read(&cert_b).unwrap())
        );
    }
}
