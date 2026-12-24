#!/usr/bin/env bash
#
# meshlink 对端（Linux）一键升级：换新守护进程 + 换新 Web 控制台 + 让服务顺带起控制台。
#
# 用法（把整个包拷到对端后）：
#   tar xzf peer-upgrade.zip && cd peer-upgrade && sudo bash upgrade-peer.sh
#
# 幂等：可以重复跑。新版本起不来会自动退回旧二进制。
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$HERE/meshlinkd-linux-x86_64"
WEB="$HERE/web-dist"
DEST_BIN=/usr/bin/meshlinkd
WEB_DIR=/opt/meshlink/web
DATA_DIR=/var/lib/meshlink
UNIT=/etc/systemd/system/meshlinkd.service.d/web.conf
WEB_PORT=47831

# ── Web 控制台绑在哪个地址上 ─────────────────────────────────────
# 优先绑**虚拟网段的 IP**（100.66.0.x）：只有组网里的设备够得着，
# 这台机器的局域网/公网上不暴露控制台。
# 找不到虚拟 IP 才退回 0.0.0.0 —— 那时局域网里也开着，令牌就是钥匙。
detect_vip() {
  local vip=""
  if command -v ip >/dev/null 2>&1; then
    vip="$(ip -4 -o addr show 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | grep -E '^100\.66\.' | head -n1 || true)"
  fi
  if [ -z "$vip" ] && command -v hostname >/dev/null 2>&1; then
    vip="$(hostname -I 2>/dev/null | tr ' ' '\n' | grep -E '^100\.66\.' | head -n1 || true)"
  fi
  printf '%s' "$vip"
}

if [ "$(id -u)" -ne 0 ]; then
  echo "要用 root 跑：sudo bash $0" >&2
  exit 1
fi
if [ ! -f "$BIN" ]; then
  echo "找不到 $BIN（包解压完整吗？）" >&2
  exit 1
fi

VIP="$(detect_vip)"
if [ -n "$VIP" ]; then
  WEB_ADDR="$VIP:$WEB_PORT"
  echo "==> Web 控制台只绑虚拟网段地址 $WEB_ADDR（局域网/公网上打不开）"
else
  WEB_ADDR="0.0.0.0:$WEB_PORT"
  echo "==> 没找到虚拟网段地址（100.66.0.x），控制台退回 $WEB_ADDR" >&2
  echo "    这台机器的局域网里也能访问它，令牌就是钥匙。" >&2
fi

echo "==> 1/7 停服务（旧二进制留一份备份，起不来能退回去）"
systemctl stop meshlinkd || true
if [ -f "$DEST_BIN" ]; then
  cp -a "$DEST_BIN" "$DEST_BIN.bak"
fi

echo "==> 2/7 换二进制"
install -m 755 "$BIN" "$DEST_BIN"

echo "==> 3/7 放新的 Web 控制台前端"
mkdir -p "$WEB_DIR"
cp -r "$WEB"/. "$WEB_DIR"/

echo "==> 4/7 让服务顺带起 Web 控制台"
mkdir -p "$(dirname "$UNIT")"
cat > "$UNIT" <<EOF
[Service]
ExecStart=
ExecStart=$DEST_BIN run --data-dir $DATA_DIR --web --web-addr $WEB_ADDR --web-root $WEB_DIR
EOF
systemctl daemon-reload

echo "==> 5/7 起服务"
systemctl start meshlinkd
sleep 3

echo "==> 6/7 自检"
if ! systemctl is-active --quiet meshlinkd; then
  echo "新版本没起来 —— 退回旧二进制" >&2
  if [ -f "$DEST_BIN.bak" ]; then
    cp -a "$DEST_BIN.bak" "$DEST_BIN"
  fi
  systemctl start meshlinkd || true
  echo "日志：" >&2
  journalctl -u meshlinkd -n 20 --no-pager >&2
  exit 1
fi
echo -n "    版本："
"$DEST_BIN" --version || echo "（读不到版本号）"
echo "    服务：$(systemctl is-active meshlinkd)"
if command -v ss >/dev/null 2>&1 && ss -tln 2>/dev/null | grep -q ":$WEB_PORT"; then
  echo "    控制台：在听 $WEB_ADDR"
else
  echo "    控制台：没听到 $WEB_PORT（看 journalctl -u meshlinkd）" >&2
fi
VIP_NOW="$(ip -4 -o addr show 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | grep -E '^100\.66\.' | head -n1 || true)"
echo "    虚拟 IP：${VIP_NOW:-没拿到（组网还没起来？）}"
echo "    日志尾部："
journalctl -u meshlinkd -n 8 --no-pager | sed 's/^/      /'

echo "==> 7/7 完成"
TOKEN="$(cat "$DATA_DIR/api-token" 2>/dev/null || true)"
if [ -n "$VIP" ]; then
  echo "主控端打开（同一账号的另一台设备上）："
  echo "  http://$VIP:$WEB_PORT/?token=$TOKEN"
else
  echo "主控端打开（把这台机器在局域网里的 IP 填进去）："
  echo "  http://<这台机器的IP>:$WEB_PORT/?token=$TOKEN"
fi
echo "（也可以在这台机器上跑 'meshlink web url' 打印带令牌的地址）"
echo "验收清单见仓库 docs/HANDOFF.md 5.2 一节。"


