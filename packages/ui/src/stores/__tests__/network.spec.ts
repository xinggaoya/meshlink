import { describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { useNetworkStore } from '../network'
import { useMeshStore } from '../mesh'
import { bridgeError, createFakeBridge, sampleNetwork } from './fakeBridge'
import type { AccountNetwork } from '../../api/types'

/** 另一个网络样本。 */
const otherNetwork: AccountNetwork = {
  ...sampleNetwork,
  id: 'net.fedcba9876543210',
  name: '公司',
  role: 'member',
}

describe('network store', () => {
  it('加载后拿到网络列表', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({ networks: async () => [sampleNetwork] })
    useMeshStore(bridge)
    const store = useNetworkStore()

    await store.load()

    expect(store.networks).toHaveLength(1)
    expect(store.networks[0]?.name).toBe('家里')
    expect(store.error).toBeNull()
  })

  it('加载失败时记下原因', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      networks: async () => {
        throw bridgeError('api', '守护进程没在跑')
      },
    })
    useMeshStore(bridge)
    const store = useNetworkStore()

    await store.load()

    expect(store.error).toBe('守护进程没在跑')
    expect(store.networks).toHaveLength(0)
  })

  it('新建成功后刷新列表并记住当前网络', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      networks: async () => [sampleNetwork],
    })
    useMeshStore(bridge)
    const store = useNetworkStore()

    const result = await store.create('家里')

    expect(result.ok).toBe(true)
    expect(bridge.calls.createNetwork).toEqual(['家里'])
    expect(store.networks).toHaveLength(1)
    expect(store.current?.id).toBe(sampleNetwork.id)
  })

  it('加入网络把口令传下去', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      networks: async () => [otherNetwork],
    })
    useMeshStore(bridge)
    const store = useNetworkStore()

    const result = await store.join('口令-1')

    expect(result.ok).toBe(true)
    expect(bridge.calls.joinNetwork).toEqual(['口令-1'])
    expect(store.networks).toHaveLength(1)
  })

  it('退出网络后列表里没有了', async () => {
    setActivePinia(createPinia())
    let networks = [sampleNetwork]
    const bridge = createFakeBridge({
      networks: async () => networks,
      leaveNetwork: async () => {
        networks = []
      },
    })
    useMeshStore(bridge)
    const store = useNetworkStore()
    await store.load()

    const result = await store.leave(sampleNetwork.id)

    expect(result.ok).toBe(true)
    expect(bridge.calls.leaveNetwork).toEqual([sampleNetwork.id])
    expect(store.networks).toHaveLength(0)
    expect(store.currentId).toBeNull()
  })

  it('切换网络不用密码', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      networks: async () => [sampleNetwork, otherNetwork],
    })
    useMeshStore(bridge)
    const store = useNetworkStore()
    await store.load()

    const result = await store.switchTo(otherNetwork.id)

    expect(result.ok).toBe(true)
    expect(bridge.calls.switchNetwork).toEqual([otherNetwork.id])
    expect(store.current?.name).toBe('公司')
  })

  it('平台不支持共享网络时直接说不支持', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge()
    // 平台没这个能力：桥接里没有这些方法。
    delete (bridge as { networks?: unknown }).networks
    useMeshStore(bridge)
    const store = useNetworkStore()

    const result = await store.load()

    expect(store.supported).toBe(false)
    expect(result.ok).toBe(false)
    expect(result.error).toContain('不支持')
  })
})
