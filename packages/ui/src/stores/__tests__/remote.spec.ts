import { describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'

import { useMeshStore } from '../mesh'
import { useRemoteStore } from '../remote'
import { createFakeBridge } from './fakeBridge'

describe('串流会话 store', () => {
  it('上报反馈时把耗时取整（协议要的是整数毫秒）', async () => {
    setActivePinia(createPinia())
    const sent: number[] = []
    const bridge = createFakeBridge({
      remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1280, h: 720, fps: 30 }),
      remoteDesktopFeedback: async (_sessionId, feedback) => {
        sent.push(feedback.dec_ms, feedback.queue_ms)
      },
    })
    useMeshStore(bridge)
    const store = useRemoteStore()

    await store.open({ peer: 'node.peer' })
    await store.sendFeedback({
      recv_frames: 10,
      lost_frames: 0,
      dec_ms: 8.899999998509884,
      queue_ms: 0.4,
    })

    // **协议里的耗时是 u32**：小数会让守护进程拒掉整条反馈（422），
    // 拥塞信号就送不到被控端。
    expect(sent).toEqual([9, 0])
  })
})
