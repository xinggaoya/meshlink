//! 虚拟 IP 表：`设备 id → IP`，持久化到 `--data-dir/vip.json`。
//!
//! 规则（见规格 §2.2、§6.1）：
//!
//! * 服务端按**设备 id**（全局唯一）分配虚拟 IP，**重启后不变** —— 所以要落盘。
//! * 新设备取网段里**最小的空闲地址**。
//! * 默认网段 `100.66.0.0/16`（CGNAT 保留段，避开家里/公司常用的 `10.0.0.0/8`）。
//! * 文件损坏时**留证据**（改名成 `.corrupt`）并从空表继续，不能崩 ——
//!   服务端起不来，整张网就废了。
//!
//! ## 为什么键是设备 id 而不是 `(房间, id)`
//!
//! 以前按房间分表：不同房间是两张独立的虚拟网，地址可以重叠。
//! 账号体系里房间号 = 账号，两台**不同账号**的设备可能被分到同一个 `100.66.0.1` ——
//! 在同一台机器（当路由器 / 跑虚拟网卡的宿主机）上路由直接打架。
//!
//! → **裁决：表的键改成设备 id（全局唯一）**，一张表、一个地址空间。
//! 同一账号的设备照样互相直连（它们在同一个房间里），但 IP 不再跨账号冲突。
//!
//! ## 文件格式
//!
//! ```json
//! { "node.0f1e2d3c4b5a6978": "100.66.0.1", "node.1122334455667788": "100.66.0.2" }
//! ```
//!
//! 旧格式（按房间分组：`{"cidr": ..., "entries": {房间: {id: ip}}}`）读不了 ——
//! 当成坏文件处理：改名 `.corrupt`，从空表继续。
//!
//! ## 影子地址（冒名者用）
//!
//! 节点 ID 是**自声明**的：同一个房间里可能有人拿别人的 ID 注册
//! （见 [`crate::rendezvous::Directory::register`]）。冒名者必须拿到**另一个**地址，
//! 而受害者原来那条 `ID → IP` 的映射**一个字都不能动** ——
//! 两台设备拿着同一个 `100.66.x.y` 时，一台的包会被另一台当 spoof 丢掉，
//! 受害者的流量直接断。
//!
//! 所以影子地址记在**另一个表项**下（[`shadow_key`]）：受害者的表项原封不动，
//! 冒名者用新表项另拿一个地址。

use std::collections::{BTreeMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 网段：基地址 + 前缀长度。
pub type Cidr = (Ipv4Addr, u8);

/// 虚拟 IP 表的文件名（放在 `--data-dir` 下面）。
pub const VIP_FILE: &str = "vip.json";

/// 把 io 错误说清楚：路径 + 做了什么 + 原因 + errno。
///
/// errno 是操作系统给的错误码（`EACCES` = 13、`ENOENT` = 2 …），
/// 排查权限/属主问题时比「Permission denied」这句话有用得多。
pub fn io_error_message(path: &Path, what: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("{what}：路径 {}，原因 {e}，errno={code}", path.display()),
        None => format!("{what}：路径 {}，原因 {e}", path.display()),
    }
}

/// 解析 `100.66.0.0/16` 这样的网段。
pub fn parse_cidr(s: &str) -> anyhow::Result<Cidr> {
    let s = s.trim();
    let (addr, prefix) = s
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("网段要写成 a.b.c.d/前缀长度：{s}"))?;
    let base: Ipv4Addr = addr
        .trim()
        .parse()
        .map_err(|e| anyhow::anyhow!("网段地址不合法（{addr}）：{e}"))?;
    let prefix: u8 = prefix
        .trim()
        .parse()
        .map_err(|e| anyhow::anyhow!("网段前缀长度不合法（{prefix}）：{e}"))?;
    if prefix > 32 {
        anyhow::bail!("网段前缀长度不能超过 32：{prefix}");
    }
    Ok((base, prefix))
}

/// 影子键：冒名者的成员键 / 虚拟 IP 表项键。
///
/// 格式：`原 ID` + `#` + `区分记号`。
///
/// 原成员那条 `ID → IP` 的映射不动，冒名者用这条另拿一个地址
/// （见 [`VipTable::assign_shadow`]）。
pub fn shadow_key(id: &str, tag: &str) -> String {
    format!("{id}#{tag}")
}

/// 落盘的文件内容：`设备 id → 虚拟 IP`。
///
/// 旧版本是 `{房间: {id: ip}}`（外面还包了一层 `cidr`）—— 那种格式读不了，
/// 当成坏文件处理（见 [`VipTable::load`]）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
struct VipDoc {
    entries: BTreeMap<String, Ipv4Addr>,
}

/// 虚拟 IP 表。
#[derive(Debug, Clone)]
pub struct VipTable {
    cidr: Cidr,
    /// 落盘路径；`None` 表示只在内存里（不持久化）。
    path: Option<PathBuf>,
    doc: VipDoc,
    /// 已经用掉的地址（全局一个集合：地址跨账号也不能重复）。
    used: HashSet<Ipv4Addr>,
    /// 下一个候选地址（只往前找：地址分配出去就不回收）。
    cursor: u32,
}

impl VipTable {
    /// 读表。`path` 为 `None` 时不落盘（纯内存）。
    ///
    /// 文件存在但读不了时：把它改名成 `<文件>.corrupt` **留证据**，
    /// 然后从空表继续 —— 服务端照常启动。
    ///
    /// 旧格式（按房间分组）也算「读不了」：改名 `.corrupt`，从空表继续。
    pub fn load(path: Option<&Path>, cidr: Cidr) -> std::io::Result<Self> {
        let mut table = VipTable {
            cidr,
            path: path.map(|p| p.to_path_buf()),
            doc: VipDoc::default(),
            used: HashSet::new(),
            cursor: 0,
        };
        let Some(path) = table.path.clone() else {
            return Ok(table);
        };
        match std::fs::read(&path) {
            Ok(bytes) => match parse_doc(&bytes) {
                Ok(doc) => {
                    table.doc = doc;
                }
                Err(e) => {
                    // 坏文件（含旧格式）：留证据，从空表继续。
                    let corrupt = corrupt_path(&path);
                    tracing::warn!(
                        "虚拟 IP 表 {} 解析失败（{e}），改名成 {} 后从空表继续",
                        path.display(),
                        corrupt.display()
                    );
                    if let Err(e) = std::fs::rename(&path, &corrupt) {
                        tracing::error!("改名保留坏文件失败（{e}），原文件仍在 {}", path.display());
                    }
                    table.doc = VipDoc::default();
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                // 读不了（多半是属主/权限问题，比如 docker 里 bind mount 的 ./data 是 root 的）：
                // 服务端起不来，整张网就废了 —— 说清楚（路径 + errno），然后从空表继续。
                tracing::error!(
                    "{}：从空表继续（虚拟 IP 不会持久化）",
                    io_error_message(&path, "读虚拟 IP 表失败", &e)
                );
                table.doc = VipDoc::default();
            }
        }
        table.rebuild_used();
        Ok(table)
    }

    /// 取（并在需要时分配）一个设备的虚拟 IP。
    ///
    /// 已经有就原样返回；没有就取**全局**最小的空闲地址，并落盘。
    /// 网段里没有空闲地址时返回 `None`。
    ///
    /// 键是**设备 id**（全局唯一）—— 不同账号的设备也不会撞同一个 `100.66.x.y`。
    pub fn assign(&mut self, id: &str) -> Option<Ipv4Addr> {
        self.assign_key(id)
    }

    /// 给冒名者另分配一个虚拟 IP：**受害者原来那条映射原封不动**。
    ///
    /// 新地址记在 `id#<tag>` 下（见 [`shadow_key`]），
    /// 所以受害者继续用它的地址，冒名者拿另一个 —— 同一张网里两个不同地址。
    ///
    /// 用途：节点 ID 是自声明的，同一个房间里可能有人冒用别人的 ID
    /// （见 [`crate::rendezvous::Directory::register`]）。
    pub fn assign_shadow(&mut self, id: &str, tag: &str) -> Option<Ipv4Addr> {
        self.assign_key(&shadow_key(id, tag))
    }

    /// 分配（或查回）某个键的虚拟 IP。
    fn assign_key(&mut self, key: &str) -> Option<Ipv4Addr> {
        if let Some(ip) = self.get(key) {
            return Some(ip);
        }
        let ip = self.next_free()?;
        self.doc.entries.insert(key.to_string(), ip);
        self.used.insert(ip);
        if let Err(e) = self.save() {
            // 落盘失败不能影响在线服务：这次的分配只在内存里，重启后会变。
            tracing::error!("虚拟 IP 表落盘失败（{e}），本次分配不会持久化");
        }
        Some(ip)
    }

    /// 查一个设备的虚拟 IP。
    pub fn get(&self, id: &str) -> Option<Ipv4Addr> {
        self.doc.entries.get(id).copied()
    }

    /// 落盘（先写临时文件再改名：中途崩了也不会留下半个 JSON）。
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let bytes = serde_json::to_vec_pretty(&self.doc).map_err(std::io::Error::other)?;
        let tmp = tmp_path(path);
        std::fs::write(&tmp, &bytes)?;
        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) => {
                // 改名失败（Windows 上目标存在、或跨设备）：退回直接写。
                let _ = std::fs::remove_file(&tmp);
                tracing::warn!("改名为 {} 失败（{e}），直接写文件", path.display());
                std::fs::write(path, &bytes)
            }
        }
    }

    /// 表里一共记了多少个设备。
    pub fn len(&self) -> usize {
        self.doc.entries.len()
    }

    /// 表是空的。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 网段。
    pub fn cidr(&self) -> Cidr {
        self.cidr
    }

    /// 从表里重建「已用地址」集合。
    fn rebuild_used(&mut self) {
        self.used.clear();
        for ip in self.doc.entries.values() {
            self.used.insert(*ip);
        }
        // 游标从最小地址重新扫（表里的地址不一定连续）。
        self.cursor = 0;
    }

    /// 全局最小的空闲地址。
    fn next_free(&mut self) -> Option<Ipv4Addr> {
        let (base, prefix) = self.cidr;
        // 网段里的地址个数：2^(32-prefix)
        let count: u64 = 1u64 << (32 - prefix as u32);
        let net: u64 = if prefix == 0 {
            0
        } else {
            (u32::from(base) as u64) & !(count - 1)
        };
        // 网络地址和广播地址都不给
        let first = net + 1;
        let last = net + count.saturating_sub(2);
        if first > last {
            return None;
        }
        let mut candidate = if self.cursor == 0 {
            first as u32
        } else {
            self.cursor.max(first as u32)
        };
        while (candidate as u64) <= last {
            let ip = Ipv4Addr::from(candidate);
            if !self.used.contains(&ip) {
                self.cursor = candidate.saturating_add(1);
                return Some(ip);
            }
            candidate += 1;
        }
        None
    }
}

/// 解析表文件。
///
/// 旧格式（`{"cidr": ..., "entries": {房间: {id: ip}}}`）**读不了** —— 报错，
/// 由调用方改名 `.corrupt` 并从空表继续。
fn parse_doc(bytes: &[u8]) -> Result<VipDoc, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("不是合法 JSON：{e}"))?;
    let serde_json::Value::Object(map) = &value else {
        return Err("不是一个 JSON 对象".to_string());
    };
    // 旧格式的键：房间分组 / 网段记录 —— 一律当坏文件。
    if map.contains_key("cidr") || map.contains_key("entries") {
        return Err("旧格式（按房间分组）的表，读不了".to_string());
    }
    let mut entries = BTreeMap::new();
    for (id, raw) in map {
        let Some(text) = raw.as_str() else {
            return Err(format!("条目 {id} 不是字符串"));
        };
        let Ok(ip) = text.parse::<Ipv4Addr>() else {
            return Err(format!("条目 {id} 不是合法 IP：{text}"));
        };
        entries.insert(id.clone(), ip);
    }
    Ok(VipDoc { entries })
}

/// 坏文件的证据路径：`<原文件名>.corrupt`。
fn corrupt_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".corrupt");
    path.with_file_name(name)
}

/// 临时文件路径：`<原文件名>.tmp`。
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidr16() -> Cidr {
        ("100.66.0.0".parse().unwrap(), 16)
    }

    #[test]
    fn 分配是稳定的且取最小空闲地址() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert_eq!(t.assign("node.b"), Some("100.66.0.2".parse().unwrap()));
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert_eq!(t.assign("node.c"), Some("100.66.0.3".parse().unwrap()));
    }

    #[test]
    fn 不同账号的设备不会拿到同一个地址() {
        // 表的键是**设备 id**（全局唯一）：不同账号的设备也不能撞同一个 IP，
        // 否则同一台机器上路由打架（规格 §2.2）。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        let a = t.assign("node.alice1").unwrap();
        let b = t.assign("node.bob00001").unwrap();
        assert_ne!(a, b, "不同账号的设备不能拿到同一个虚拟 IP");
        assert_eq!(a, "100.66.0.1".parse::<Ipv4Addr>().unwrap());
        assert_eq!(b, "100.66.0.2".parse::<Ipv4Addr>().unwrap());
    }

    #[test]
    fn 同一个设备反复分配拿到同一个地址() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        let first = t.assign("node.a").unwrap();
        // 别的设备插进来也不影响它
        t.assign("node.b");
        assert_eq!(t.assign("node.a"), Some(first));
        // 重启后还是同一个
        t.save().unwrap();
        let t2 = VipTable::load(Some(&path), cidr16()).unwrap();
        assert_eq!(t2.get("node.a"), Some(first));
    }

    #[test]
    fn 落盘后重启分配不变() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        {
            let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
            t.assign("node.a");
            t.assign("node.b");
            t.save().unwrap();
        }
        let t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert_eq!(t.get("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert_eq!(t.get("node.b"), Some("100.66.0.2".parse().unwrap()));
        // 重启后新节点接着往后排，不会和已有的撞
        let mut t = t;
        assert_eq!(t.assign("node.c"), Some("100.66.0.3".parse().unwrap()));
    }

    #[test]
    fn 文件格式是_设备id_到_ip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        {
            let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
            t.assign("node.0f1e2d3c4b5a6978");
            t.assign("node.1122334455667788");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let map = value.as_object().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("node.0f1e2d3c4b5a6978").unwrap().as_str().unwrap(),
            "100.66.0.1"
        );
        assert_eq!(
            map.get("node.1122334455667788").unwrap().as_str().unwrap(),
            "100.66.0.2"
        );
    }

    #[test]
    fn 旧格式的表按空表处理并改名_corrupt() {
        // 旧格式：按房间分组（外面还包了一层 cidr）—— 读不了就当坏文件。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let legacy = br#"{"cidr":"100.66.0.0/16","entries":{"room1":{"node.a":"100.66.0.1"}}}"#;
        std::fs::write(&path, legacy).unwrap();
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert!(t.is_empty(), "旧格式的表不能直接读");
        assert!(
            dir.path().join("vip.json.corrupt").exists(),
            "旧文件要留证据"
        );
        // 新表照常分配
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert!(path.exists(), "新分配的地址要落盘");
    }

    #[test]
    fn 坏文件不崩_而且留证据() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        std::fs::write(&path, b"{not json").unwrap();
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert!(
            dir.path().join("vip.json.corrupt").exists(),
            "坏文件要留证据"
        );
        // 证据里是原来那个坏文件
        assert_eq!(
            std::fs::read(dir.path().join("vip.json.corrupt")).unwrap(),
            b"{not json"
        );
        // 新表照常落盘
        assert!(path.exists(), "新分配的地址要落盘");
    }

    #[test]
    fn 文件不存在时从空表开始() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert!(t.is_empty());
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert!(path.exists(), "分配完要落盘");
    }

    #[test]
    fn 读不了表时也能起来_从空表继续() {
        // 模拟 docker 里 bind mount 的属主问题：表文件在，但读不了。
        // 这里用「路径是个目录」来稳定地触发一个读错误（跨平台都能复现）。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vip.json");
        std::fs::create_dir(&path).unwrap();
        // 不崩：从空表继续
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert!(t.is_empty());
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
    }

    #[test]
    fn 网段用完就返回空() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        // /30 只有两个可用地址
        let mut t = VipTable::load(Some(&path), ("100.66.0.0".parse().unwrap(), 30)).unwrap();
        assert_eq!(t.assign("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert_eq!(t.assign("node.b"), Some("100.66.0.2".parse().unwrap()));
        assert_eq!(t.assign("node.c"), None, "地址用完了");
    }

    #[test]
    fn 网段前缀为零时也能用() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), ("0.0.0.0".parse().unwrap(), 0)).unwrap();
        assert_eq!(t.assign("node.a"), Some("0.0.0.1".parse().unwrap()));
    }

    #[test]
    fn 解析网段() {
        assert_eq!(
            parse_cidr("100.66.0.0/16").unwrap(),
            ("100.66.0.0".parse::<Ipv4Addr>().unwrap(), 16)
        );
        assert!(parse_cidr("100.66.0.0").is_err());
        assert!(parse_cidr("100.66.0.0/33").is_err());
        assert!(parse_cidr("300.66.0.0/16").is_err());
    }

    #[test]
    fn 冒名者另拿一个地址_受害者那条不动() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
        let victim = t.assign("node.a").unwrap();
        let impostor = t.assign_shadow("node.a", "1").unwrap();
        assert_ne!(victim, impostor, "冒名者不能和受害者撞虚拟 IP");
        assert_eq!(t.get("node.a"), Some(victim), "受害者那条映射不能被覆盖");
        assert_eq!(t.get(&shadow_key("node.a", "1")), Some(impostor));
        // 同一个影子再要一次 → 还是同一个地址
        assert_eq!(t.assign_shadow("node.a", "1"), Some(impostor));
        // 别的影子 → 又一个地址
        let other = t.assign_shadow("node.a", "2").unwrap();
        assert_ne!(other, impostor);
        assert_ne!(other, victim);
    }

    #[test]
    fn 影子地址落盘后不变() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIP_FILE);
        {
            let mut t = VipTable::load(Some(&path), cidr16()).unwrap();
            t.assign("node.a");
            t.assign_shadow("node.a", "1");
        }
        let t = VipTable::load(Some(&path), cidr16()).unwrap();
        assert_eq!(t.get("node.a"), Some("100.66.0.1".parse().unwrap()));
        assert_eq!(
            t.get(&shadow_key("node.a", "1")),
            Some("100.66.0.2".parse().unwrap())
        );
    }
}
