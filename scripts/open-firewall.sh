#!/usr/bin/env bash
# 放行 meshlink 需要的 UDP 端口。
#
#   ./scripts/open-firewall.sh 7000 7001 7002 7011 7012 7013 7014 7015 7016 7017
#
# 为什么需要它：1Panel 的防火墙里，`1PANEL_BASIC_AFTER` 链默认 DROP 掉所有 UDP，
# 只有在 `1PANEL_BASIC` 链里显式 ACCEPT 的端口才通。直接在面板里加规则也可以，
# 这个脚本是给不方便点面板的场景用的（会写进内核规则，1Panel 改防火墙时可能被冲掉，
# 所以配套的 meshlink-firewall.timer 会定时补回）。
#
# 幂等：规则已存在就不重复添加。

set -euo pipefail

CHAIN="${MESHLINK_FIREWALL_CHAIN:-1PANEL_BASIC}"
PORTS=("$@")
# 默认：会合 7000/7002，中继端口组 7001 + 7011-7017
[[ ${#PORTS[@]} -eq 0 ]] && PORTS=(7000 7001 7002 7011 7012 7013 7014 7015 7016 7017)

if ! iptables -S "$CHAIN" >/dev/null 2>&1; then
  echo "找不到 iptables 链 $CHAIN，跳过（这台机器可能不是 1Panel 环境，INPUT 默认放行即可）"
  exit 0
fi

for port in "${PORTS[@]}"; do
  if iptables -C "$CHAIN" -p udp --dport "$port" -m comment --comment "meshlink" -j ACCEPT 2>/dev/null; then
    echo "UDP $port 已放行"
  else
    iptables -I "$CHAIN" -p udp --dport "$port" -m comment --comment "meshlink" -j ACCEPT
    echo "已放行 UDP $port"
  fi
done
