#!/usr/bin/env node
// 串流远程桌面的**端到端验收**（协议级，判定自动出）。
//
// 用法（在**主控端**这一侧跑，被控端不用装任何东西）：
//
//   node scripts/verify-remote-desktop.mjs --api 127.0.0.1:47842 \
//        --token-file <主控端守护进程的 api-token> --host node.xxxxxxxxxxxxxxxx
//
// 主控端**在另一台机器**上时，用端口转发把它的 API 与帧流搬到本机：
//
//   node scripts/verify-remote-desktop.mjs --api 127.0.0.1:47900 \
//        --token-file <主控端 api-token> --host node.xxxxxxxxxxxxxxxx \
//        --frame-listen 47901 --forward-api 127.0.0.1:47832 \
//        --forward-token <本机 api-token> --forward-peer node.yyyyyyyyyyyyyyyy
//
// 它依次做六件事，每件都给出**可判定的结论**：
//
//   1) 开会话（按 v4 主控端声明能力位：ALL | CURSOR_CHANNEL | LATENCY_PROBE）；
//   2) 拉帧流，按帧类型计数：视频 / 心跳 / 光标状态 / 光标形状；
//   3) 下发一次分辨率切换，量「从下发到被控端回执（SetDisplayAck）」的耗时；
//   4) 塞一轮拥塞反馈，确认守护进程**收下了**（不能被 422 拒掉）；
//   5) 发一次延迟探测，读守护进程 ping/pong 算出的往返延迟；
//   6) 关会话，打印判定表。
//
// 为什么要有它：§5.2·一 的验收清单是**手工点界面**的，
// 跨公网验收时人在两台机器之间来回、手点不出毫秒级数字。
// 这个脚本把其中能自动判的部分固化成一条命令。

import net from 'node:net';
import fs from 'node:fs';

const args = parseArgs(process.argv.slice(2));
if (!args.api || !args['token-file'] || !args.host) {
  console.error(
    '用法：node scripts/verify-remote-desktop.mjs --api <host:port> --token-file <路径> --host <节点ID>',
  );
  process.exit(2);
}

const HOST = args.host;
const LABEL = args.label || '验收';
const SECONDS = Number(args.seconds || 12);
const TARGET = parseTarget(args.display || '1600x900@30');
// **主控端声明的能力位**。
//
// 63 = 一期的四个 + 光标通道 + 延迟探测 —— 与真界面（桌面端 / Web / 安卓）一致。
//
// **控制通道（0x40）不在这里声明**：它由守护进程自己加 ——
// 它不引入新帧类型，只是「控制帧走哪条流」的约定 ⇒ 主控端界面一行都不用改。
// 客户端自己声明这一位的话，守护进程在**关掉**控制通道时也会把它剥掉
// （开关必须说了算，否则对照实测会变成「两轮都开着控制通道」）。
const CAPS = args.caps === undefined ? 63 : Number(args.caps);
/** 延迟探测发几次（取最小值与中位数，抗链路抖动）。 */
const PINGS = Number(args.pings || 5);
/** 帧流走本机的哪个监听口（主控端在别的机器上时用）。 */
const FRAME_LISTEN = args['frame-listen'] ? Number(String(args['frame-listen']).split(':').pop()) : 0;

// ── 帧类型（与 crates/meshlink-core/src/desktop/frame.rs 一致）────────────
const FRAME = {
  VIDEO: 0x03,
  FEEDBACK: 0x06,
  END: 0x07,
  HEARTBEAT: 0x08,
  SET_DISPLAY_ACK: 0x0b,
  CURSOR_STATE: 0x0f,
  CURSOR_SHAPE: 0x10,
  PING: 0x11,
  PONG: 0x12,
};

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const item = argv[i];
    if (!item.startsWith('--')) continue;
    const key = item.slice(2);
    const next = argv[i + 1];
    if (next === undefined || next.startsWith('--')) {
      out[key] = true;
    } else {
      out[key] = next;
      i += 1;
    }
  }
  return out;
}

function parseTarget(text) {
  const m = /^(\d+)x(\d+)@(\d+)$/.exec(text);
  if (!m) throw new Error('分辨率写错了：' + text + '（要 1600x900@30 这种）');
  return { w: Number(m[1]), h: Number(m[2]), fps: Number(m[3]) };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * 守护进程的 NDJSON 客户端。
 *
 * 线格式：连上先发 {"token":…}，服务端回一行确认，之后一行一个请求、一行一个回执；
 * **事件**（{"type":"event"}）会插在回执中间（延迟事件、设备事件……）。
 */
class Daemon {
  constructor(host, port, token) {
    this.host = host;
    this.port = port;
    this.token = token;
    this.pending = [];
    this.events = [];
  }

  connect() {
    return new Promise((resolve, reject) => {
      this.sock = net.connect(this.port, this.host);
      this.buffer = '';
      this.handshaked = false;
      this.sock.on('connect', () => this.sock.write(JSON.stringify({ token: this.token }) + '\n'));
      this.sock.on('error', reject);
      this.sock.on('data', (chunk) => {
        this.buffer += chunk.toString('utf8');
        let idx;
        while ((idx = this.buffer.indexOf('\n')) >= 0) {
          const line = this.buffer.slice(0, idx).trim();
          this.buffer = this.buffer.slice(idx + 1);
          if (!line) continue;
          let msg;
          try {
            msg = JSON.parse(line);
          } catch {
            continue;
          }
          if (msg.type === 'event') {
            this.events.push(msg.result || {});
            continue;
          }
          if (!this.handshaked) {
            this.handshaked = true;
            resolve(msg);
            continue;
          }
          const waiter = this.pending.shift();
          if (waiter) waiter.resolve(msg);
        }
      });
    });
  }

  /**
   * 调一个接口。
   *
   * **必须有超时**：会话已经结束之后，守护进程可能**不回这个调用**
   * （实测踩过：会话被掐死之后 `desktop_session_close` 一直没有回执，
   * 脚本就这么永远挂着 —— 验收脚本挂住 = 这一轮验收没有结果）。
   * 超时就当「调用失败」返回，判定表里会显示成不通过。
   */
  call(method, params, timeoutMs = 15000) {
    return new Promise((resolve) => {
      let timer = null;
      const waiter = {
        resolve: (msg) => {
          if (timer) clearTimeout(timer);
          resolve(msg);
        },
      };
      timer = setTimeout(() => {
        const idx = this.pending.indexOf(waiter);
        if (idx >= 0) this.pending.splice(idx, 1);
        resolve({ type: 'err', code: 'timeout', message: `调用超时（${timeoutMs} ms）` });
      }, timeoutMs);
      this.pending.push(waiter);
      this.sock.write(JSON.stringify(params ? { method, params } : { method }) + '\n');
    });
  }

  /** 等一个事件（按 result.type 匹配），超时返回 null。 */
  async waitEvent(type, timeoutMs) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const hit = this.events.find((e) => e.type === type);
      if (hit) return hit;
      if (Date.now() > deadline) return null;
      await sleep(100);
    }
  }

  close() {
    try {
      this.sock?.end();
    } catch {
      /* 已经断了就算了 */
    }
  }
}

/**
 * 等到攒够 `count` 个延迟事件为止（超时返回已经攒到的那些）。
 *
 * 不能用 `waitEvent`：它只返回**第一个**匹配的事件，而且不消费 ——
 * 连续采样时会把上一次的当成这一次的。
 */
async function waitLatency(daemon, count, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const hits = daemon.events.filter((e) => e.type === 'desktop_latency');
    if (hits.length >= count) return hits;
    if (Date.now() > deadline) return hits;
    await sleep(100);
  }
}

/** 帧端口：读 [u32 len][u8 kind][payload]，按类型计数。 */
class FrameReader {
  constructor(port, token, sessionId) {
    this.port = port;
    this.token = token;
    this.sessionId = sessionId;
    this.counts = new Map();
    this.acks = [];
  }

  start() {
    return new Promise((resolve, reject) => {
      this.sock = net.connect(this.port, '127.0.0.1');
      this.buffer = Buffer.alloc(0);
      this.sock.on('connect', () => {
        this.sock.write(JSON.stringify({ token: this.token }) + '\n' + this.sessionId + '\n');
        resolve();
      });
      this.sock.on('error', reject);
      this.sock.on('data', (chunk) => {
        this.buffer = Buffer.concat([this.buffer, chunk]);
        for (;;) {
          if (this.buffer.length < 4) return;
          const len = this.buffer.readUInt32BE(0);
          if (this.buffer.length < 4 + len) return;
          const kind = this.buffer[4];
          const payload = this.buffer.subarray(5, 4 + len);
          this.buffer = this.buffer.subarray(4 + len);
          this.counts.set(kind, (this.counts.get(kind) || 0) + 1);
          if (kind === FRAME.SET_DISPLAY_ACK) this.acks.push({ at: Date.now(), payload });
        }
      });
    });
  }

  count(kind) {
    return this.counts.get(kind) || 0;
  }

  close() {
    try {
      this.sock?.destroy();
    } catch {
      /* 忽略 */
    }
  }
}

function decodeAck(payload) {
  // SetDisplayAck 的载荷是 **JSON**（见 core 的 encode_set_display_ack）。
  try {
    const value = JSON.parse(payload.toString('utf8'));
    return {
      w: Number(value.w),
      h: Number(value.h),
      fps: Number(value.fps),
      bitrate_kbps: Number(value.bitrate_kbps),
      encoder: String(value.encoder || ''),
    };
  } catch {
    return null;
  }
}

/// 对端桌面端的登记还没到位时的提示文案（守护进程给的人话）。
const NO_HOST_TEXT = '对方桌面端没有开着';

/// 开会话；**对端说「桌面端没开着」时等它登记完再重试**。
///
/// **为什么要有**（实测踩过，2026-12-02）：被控端的桌面端刚起来时，
/// 主控端可能比它先到 ⇒ 对端回「对方桌面端没有开着（无法被控）」。
/// 那不是「对方没开」，是**还没登记完**；实测差 233 ms 就够让整轮作废。
/// 只重试这一种拒绝（busy / denied / unsupported 重试没有意义）。
async function openSession(daemon) {
  const deadline = Date.now() + 45000;
  for (;;) {
    const opened = await daemon.call('desktop_session_open', {
      peer: HOST,
      caps: CAPS,
      max_w: 0,
      max_h: 0,
      max_fps: 30,
      bitrate_kbps: 0,
      controls: true,
      monitor: null,
      prefer_hw: true,
      scale_mode: 'custom',
      viewer_w: 0,
      viewer_h: 0,
    });
    if (opened.type !== 'err') return opened;
    if (!String(opened.message || '').includes(NO_HOST_TEXT)) return opened;
    if (Date.now() >= deadline) return opened;
    console.log('对端桌面端还没登记成被控宿主，等一下再试…');
    await new Promise((resolve) => setTimeout(resolve, 1500));
  }
}

(async () => {
  const token = fs.readFileSync(args['token-file'], 'utf8').trim();
  const [apiHost, apiPort] = String(args.api).split(':');
  const daemon = new Daemon(apiHost, Number(apiPort), token);
  const handshake = await daemon.connect();
  if (handshake.type === 'err') {
    console.error('连主控端守护进程失败：' + handshake.message);
    process.exit(1);
  }
  await daemon.call('subscribe');

  console.log('== ' + LABEL + ' ==');
  console.log('主控端 API：' + args.api + '，被控端：' + HOST);

  // 1) 开会话
  //
  // **对端桌面端「还没登记完」时要等一等**（实测踩过，2026-12-02）：
  // 主控端去连被控端时，被控端的桌面端可能刚起来、还没走完登记
  // ⇒ 对端回「对方桌面端没有开着（无法被控）」。
  // 那句话**不等于「对方没开桌面端」**，只是登记还没到位 —— 直接失败会白跑一轮。
  // 实测里登记比会话请求晚 **233 ms** 就够让整轮作废。
  const opened = await openSession(daemon);
  if (opened.type === 'err') {
    console.error('开会话失败：' + opened.message);
    daemon.close();
    process.exit(1);
  }
  const session = opened.result;
  console.log(
    '会话已开：' + session.session_id +
      '，协商 ' + session.w + 'x' + session.h + '@' + session.fps +
      '，编码器 ' + session.encoder,
  );

  // 2) 帧流：主控端在别的机器上时，用端口转发把帧流搬到本机
  let forwardDaemon = null;
  let framePort = session.frame_port;
  if (FRAME_LISTEN) {
    if (!args['forward-api'] || !args['forward-token'] || !args['forward-peer']) {
      console.error('--frame-listen 需要配套的 --forward-api / --forward-token / --forward-peer');
      process.exit(2);
    }
    const fwdToken = fs.readFileSync(args['forward-token'], 'utf8').trim();
    const [fwdHost, fwdPort] = String(args['forward-api']).split(':');
    forwardDaemon = new Daemon(fwdHost, Number(fwdPort), fwdToken);
    await forwardDaemon.connect();
    const rule = await forwardDaemon.call('forward', {
      listen: '127.0.0.1:' + FRAME_LISTEN,
      peer: String(args['forward-peer']),
      target: '127.0.0.1:' + session.frame_port,
    });
    if (rule.type === 'err') {
      console.error('加转发规则失败：' + rule.message);
      process.exit(1);
    }
    framePort = FRAME_LISTEN;
    console.log('帧流走转发：127.0.0.1:' + FRAME_LISTEN + ' → ' + args['forward-peer'] + ' 的帧端口');
  }
  const reader = new FrameReader(framePort, session.frame_token, session.session_id);
  await reader.start();
  await sleep(SECONDS * 1000);

  // 3) 分辨率切换：量「下发 → 回执」的耗时
  const switchAt = Date.now();
  await daemon.call('desktop_session_display', {
    session_id: session.session_id,
    scale_mode: 'custom',
    w: TARGET.w,
    h: TARGET.h,
    fps: TARGET.fps,
    bitrate_kbps: 0,
  });
  let ackMs = null;
  let ack = null;
  // **等 20 秒**：慢链路上控制帧会排在视频字节后面（实测往返 2.5 秒），
  // 6 秒太紧 —— 但要把「迟到」和「丢失」分开看，所以给足时间。
  for (let i = 0; i < 200; i += 1) {
    if (reader.acks.length > 0) break;
    await sleep(100);
  }
  if (reader.acks.length > 0) {
    ackMs = reader.acks[0].at - switchAt;
    ack = decodeAck(reader.acks[0].payload);
  }
  console.log(
    '分辨率切换：请求 ' + TARGET.w + 'x' + TARGET.h + '@' + TARGET.fps +
      '，回执 ' + (ack ? ack.w + 'x' + ack.h + '@' + ack.fps : '没收到') +
      '，耗时 ' + (ackMs === null ? '（超时）' : ackMs + ' ms'),
  );

  // 4) 拥塞反馈：确认守护进程收下了（422 就说明被拒了）
  const feedback = await daemon.call('desktop_session_feedback', {
    session_id: session.session_id,
    recv_frames: 0,
    lost_frames: 30,
    dec_ms: 60,
    queue_ms: 20,
  });
  const feedbackOk = feedback.type === 'ok';
  console.log('拥塞反馈：' + (feedbackOk ? '收下了' : '被拒 → ' + feedback.message));

  // 5) 延迟探测：读守护进程 ping/pong 算出的往返延迟
  //
  // **发好几次，取最小值与中位数**（2026-12-02 加）：
  // 公网链路的抖动很大（同一份代码实测 2026 ms ~ 4192 ms），
  // 单次采样没法区分「路径本身的延迟」与「链路抖动」。
  // **最小值 ≈ 路径本身**（抖动只会往上加，不会往下减），
  // 中位数才是用户实际感受到的那个数。两个都报出来。
  const before = daemon.events.filter((e) => e.type === 'desktop_latency').length;
  for (let i = 0; i < PINGS; i += 1) {
    await daemon.call('desktop_session_ping', { session_id: session.session_id });
    await sleep(1200);
  }
  const hits = await waitLatency(daemon, before + PINGS, 8000);
  const rtts = hits
    .slice(before)
    .map((e) => Number(e.rtt_ms))
    .filter((n) => Number.isFinite(n))
    .sort((a, b) => a - b);
  const latency = rtts.length > 0 ? { rtt_ms: rtts[Math.floor(rtts.length / 2)] } : null;
  console.log(
    '往返延迟：' +
      (rtts.length > 0
        ? '中位 ' + rtts[Math.floor(rtts.length / 2)] + ' ms（最小 ' + rtts[0] +
          ' / 最大 ' + rtts[rtts.length - 1] + '，共 ' + rtts.length + ' 次采样）'
        : '没收到延迟事件'),
  );

  // 6) 收摊
  await daemon.call('desktop_session_close', { session_id: session.session_id });
  reader.close();
  daemon.close();
  if (forwardDaemon) {
    await forwardDaemon.call('forward_remove', { listen: '127.0.0.1:' + FRAME_LISTEN });
    forwardDaemon.close();
  }

  // ── 判定 ──────────────────────────────────────────────────────────────
  const video = reader.count(FRAME.VIDEO);
  const heartbeat = reader.count(FRAME.HEARTBEAT);
  const cursorState = reader.count(FRAME.CURSOR_STATE);
  const cursorShape = reader.count(FRAME.CURSOR_SHAPE);
  const rows = [
    ['视频帧', video, video > 0],
    ['心跳帧', heartbeat, heartbeat > 0],
    ['光标状态帧', cursorState, cursorState > 0],
    ['光标形状帧', cursorShape, cursorShape <= cursorState],
    [
      '分辨率切换回执',
      ackMs === null ? '没收到' : ackMs + ' ms',
      // 回执要有**合理的数值**（被控端可能按码率上限夹尺寸，所以不强求与请求一致）。
      ackMs !== null && Boolean(ack) && ack.w > 0 && ack.h > 0 && ack.fps > 0,
    ],
    ['拥塞反馈', feedbackOk ? '收下了' : '被拒', feedbackOk],
    [
      '往返延迟',
      rtts.length > 0
        ? '中位 ' + rtts[Math.floor(rtts.length / 2)] + ' ms（最小 ' + rtts[0] + '）'
        : '没收到',
      rtts.length > 0,
    ],
  ];
  console.log('');
  console.log('| 项 | 实测 | 判定 |');
  console.log('|---|---|---|');
  for (const [name, value, ok] of rows) {
    console.log('| ' + name + ' | ' + value + ' | ' + (ok ? '✅' : '❌') + ' |');
  }
  const allOk = rows.every((r) => r[2]);
  console.log('');
  console.log(allOk ? '判定：全部通过' : '判定：有不通过项（见上表）');
  process.exit(allOk ? 0 : 1);
})().catch((err) => {
  console.error('验收脚本出错：' + (err && err.message ? err.message : err));
  process.exit(1);
});
