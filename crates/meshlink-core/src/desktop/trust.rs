//! 「谁可以控我」的判定（**纯函数**，fail-closed）。
//!
//! ## 为什么有两种模式
//!
//! 仓库已经去掉房间口令、改成**共享网络**：在共享网络里账号设备表
//! 查的是**全网设备**（含别人账号的），而且设备项**没有「属于哪个账号」的字段**
//! —— 按现有数据，「同账号」与「同共享网络」分不开。
//!
//! * [`TrustMode::SameAccount`] —— 只有**同账号**的设备可以控（严格；
//!   设备项缺账号字段时**拒绝**）。
//! * [`TrustMode::SameNetwork`] —— 设备表里的都算（宽松；同共享网络即可）。
//!
//! 两种模式都在这里，服务端给设备表补上账号字段后可以直接切，**协议不用改**。

/// 信任判定模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustMode {
    /// 只有本账号的设备可以控。
    SameAccount,
    /// 同一个网络里的设备都可以控。
    SameNetwork,
}

/// 设备表里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    /// 设备 ID（`node.<16 hex>`，与链路的 `peer_id` 同一 ID 空间）。
    pub id: String,
    /// 所属账号 ID（`None` = 服务端还没给这个字段）。
    pub account_id: Option<String>,
}

/// 对端能不能控我。
///
/// **fail-closed**：设备表是空的、或者对端不在表里，一律拒绝。
pub fn peer_trusted(
    peer_id: &str,
    devices: &[TrustedDevice],
    my_account_id: Option<&str>,
    mode: TrustMode,
) -> bool {
    let Some(device) = devices.iter().find(|device| device.id == peer_id) else {
        // 对端不在设备表里 → 拒绝。
        return false;
    };
    match mode {
        TrustMode::SameNetwork => true,
        TrustMode::SameAccount => {
            // 设备项没有账号字段 → 判不出来 → 拒绝（不能因为「查不到」就放行）。
            let Some(device_account) = device.account_id.as_deref() else {
                return false;
            };
            let Some(my_account) = my_account_id else {
                return false;
            };
            device_account == my_account
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同账号模式接受自己账号的设备() {
        let devices = vec![
            TrustedDevice {
                id: "node.aaaa".into(),
                account_id: Some("acct.1".into()),
            },
            TrustedDevice {
                id: "node.bbbb".into(),
                account_id: Some("acct.2".into()),
            },
        ];
        assert!(peer_trusted(
            "node.aaaa",
            &devices,
            Some("acct.1"),
            TrustMode::SameAccount
        ));
        assert!(!peer_trusted(
            "node.bbbb",
            &devices,
            Some("acct.1"),
            TrustMode::SameAccount
        ));
    }

    #[test]
    fn 同账号模式在设备缺账号字段时拒绝() {
        let devices = vec![TrustedDevice {
            id: "node.aaaa".into(),
            account_id: None,
        }];
        assert!(!peer_trusted(
            "node.aaaa",
            &devices,
            Some("acct.1"),
            TrustMode::SameAccount
        ));
    }

    #[test]
    fn 同网络模式接受设备表里的任何设备() {
        let devices = vec![TrustedDevice {
            id: "node.bbbb".into(),
            account_id: Some("acct.2".into()),
        }];
        assert!(peer_trusted(
            "node.bbbb",
            &devices,
            Some("acct.1"),
            TrustMode::SameNetwork
        ));
    }

    #[test]
    fn 设备表为空一律拒绝() {
        assert!(!peer_trusted(
            "node.aaaa",
            &[],
            Some("acct.1"),
            TrustMode::SameNetwork
        ));
    }

    #[test]
    fn 对端不在设备表里拒绝() {
        let devices = vec![TrustedDevice {
            id: "node.aaaa".into(),
            account_id: Some("acct.1".into()),
        }];
        assert!(!peer_trusted(
            "node.cccc",
            &devices,
            Some("acct.1"),
            TrustMode::SameNetwork
        ));
    }

    #[test]
    fn 本机没登录时一律拒绝() {
        let devices = vec![TrustedDevice {
            id: "node.aaaa".into(),
            account_id: Some("acct.1".into()),
        }];
        assert!(!peer_trusted(
            "node.aaaa",
            &devices,
            None,
            TrustMode::SameAccount
        ));
    }
}
