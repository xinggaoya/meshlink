//! 圆桌法（factorization coloring）边着色。
//!
//! 房间里的节点两两成一条链路，每条链路要一个中继端口；
//! **同一个节点的不同链路必须用不同端口** —— 交换板按「中继别名地址」路由，
//! 两个 peer 共用一个中继端口就分不清谁是谁（6.2 的前提）。
//!
//! 圆桌法给完全图 K_n 的边着色：
//!
//! * n 偶数：n-1 轮（每轮一个完美匹配），用 n-1 种颜色；
//! * n 奇数：n 轮（每轮一个点轮空），用 n 种颜色。
//!
//! 两种情况下**每个点 incident 的边颜色两两不同**，正好满足上面的要求。
//!
//! 颜色只决定「优先用哪个端口」；端口不够时由
//! [`crate::rendezvous::Directory`] 退让（同一节点的其它链路用过的端口不能重复）。

/// 给 K_n 的边 `(i, j)`（`0 ≤ i < j < n`）着色，返回颜色号（`< n`）。
///
/// n 为偶数时用 n-1 色（圆桌法：固定 n-1 号点每轮都上场），
/// n 为奇数时用 n 色（每轮一个点轮空，边 `(i,j)` 落在第 `(i+j) mod n` 轮）。
///
/// # Panics
///
/// `i >= j` 或 `n < 2` 时 panic —— 调用方要保证 `0 ≤ i < j < n`。
pub fn factorization_color(i: usize, j: usize, n: usize) -> usize {
    assert!(n >= 2, "至少要两个节点才有边");
    assert!(i < j && j < n, "边的端点必须满足 0 ≤ i < j < n");
    if n % 2 == 1 {
        // 奇数个点：n 轮，每轮一个点轮空；边 (i,j) 在第 (i+j) mod n 轮。
        (i + j) % n
    } else {
        // 偶数个点：n-1 轮，n-1 号点固定不动，其余点在圆上转。
        let rounds = n - 1;
        if j == n - 1 {
            // 边连着固定点：它在第 i 轮上场。
            i
        } else {
            // 圆上两点相遇的轮次：半圈之和，能整除时取 (i+j)/2，否则多走半圈。
            let sum = i + j;
            if sum % 2 == 0 {
                (sum / 2) % rounds
            } else {
                ((sum + rounds) / 2) % rounds
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn 同一个节点的各条链路颜色互不相同() {
        for n in 2..=9usize {
            for v in 0..n {
                let colors: HashSet<usize> = (0..n)
                    .filter(|&u| u != v)
                    .map(|u| factorization_color(v.min(u), v.max(u), n))
                    .collect();
                assert_eq!(colors.len(), n - 1, "n={n} 节点 {v} 的链路颜色有重复");
            }
        }
    }

    #[test]
    fn 颜色号在范围内() {
        for n in 2..=16usize {
            for i in 0..n {
                for j in i + 1..n {
                    let c = factorization_color(i, j, n);
                    assert!(c < n, "n={n} 边 ({i},{j}) 的颜色 {c} 越界");
                    // 偶数个点时只用 n-1 种颜色（省一个中继端口）
                    if n % 2 == 0 {
                        assert!(c < n - 1, "n={n} 边 ({i},{j}) 的颜色 {c} 超出 n-1");
                    }
                }
            }
        }
    }

    #[test]
    fn 同样的输入给出同样的颜色() {
        for n in 2..=9usize {
            for i in 0..n {
                for j in i + 1..n {
                    assert_eq!(factorization_color(i, j, n), factorization_color(i, j, n));
                }
            }
        }
    }

    #[test]
    fn 奇数个点时颜色数是_n_偶数个点是_n减一() {
        // 3 个点：3 条边，颜色 3 种（0/1/2）
        let colors: HashSet<usize> = (0..3)
            .flat_map(|i| ((i + 1)..3).map(move |j| factorization_color(i, j, 3)))
            .collect();
        assert_eq!(colors.len(), 3);
        // 4 个点：6 条边，颜色 3 种
        let colors: HashSet<usize> = (0..4)
            .flat_map(|i| ((i + 1)..4).map(move |j| factorization_color(i, j, 4)))
            .collect();
        assert_eq!(colors.len(), 3);
    }
}
