import { describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { useForwardStore } from '../forward'
import { useMeshStore } from '../mesh'
import { createFakeBridge, bridgeError } from './fakeBridge'
import type { Forward } from '../../api/types'

/** 一条转发规则样本。 */
const rule: Forward = {
  listen: '0.0.0.0:3390',
  peer: 'peer-1',
  target: '127.0.0.1:3389',
  created: 1700000000,
}

describe('forward store', () => {
  it('加载后拿到规则列表', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({ listForwards: async () => [rule] })
    useMeshStore(bridge)
    const store = useForwardStore()

    await store.load()

    expect(store.rules).toHaveLength(1)
    expect(store.rules[0]?.listen).toBe('0.0.0.0:3390')
    expect(store.error).toBeNull()
  })

  it('加载失败时记下原因', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      listForwards: async () => {
        throw bridgeError('api', '守护进程没在跑')
      },
    })
    useMeshStore(bridge)
    const store = useForwardStore()

    await store.load()

    expect(store.error).toBe('守护进程没在跑')
    expect(store.rules).toHaveLength(0)
  })

  it('新增成功后刷新列表', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      listForwards: async () => [rule],
    })
    useMeshStore(bridge)
    const store = useForwardStore()

    const result = await store.add({
      listen: '0.0.0.0:3390',
      peer: 'peer-1',
      target: '127.0.0.1:3389',
    })

    expect(result.ok).toBe(true)
    expect(bridge.calls.addForward).toHaveLength(1)
    expect(store.rules).toHaveLength(1)
  })

  it('新增失败时不动列表', async () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({
      listForwards: async () => [rule],
      addForward: async () => {
        throw bridgeError('api', '已经有转发在监听 0.0.0.0:3390 了')
      },
    })
    useMeshStore(bridge)
    const store = useForwardStore()
    await store.load()

    const result = await store.add({
      listen: '0.0.0.0:3390',
      peer: 'peer-1',
      target: '127.0.0.1:3389',
    })

    expect(result.ok).toBe(false)
    expect(result.error).toBe('已经有转发在监听 0.0.0.0:3390 了')
    expect(store.rules).toHaveLength(1)
  })

  it('删除成功后刷新列表', async () => {
    setActivePinia(createPinia())
    // 假后端的转发表：删掉了就真的没了。
    const rules: Forward[] = [rule]
    const bridge = createFakeBridge({
      listForwards: async () => [...rules],
      removeForward: async () => {
        rules.splice(0, rules.length)
      },
    })
    useMeshStore(bridge)
    const store = useForwardStore()
    await store.load()

    const result = await store.remove('0.0.0.0:3390')

    expect(result.ok).toBe(true)
    expect(bridge.calls.removeForward).toEqual(['0.0.0.0:3390'])
    expect(store.rules).toHaveLength(0)
  })

  it('平台不支持端口转发时 supported 为 false', () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge({ portForwarding: false })
    useMeshStore(bridge)
    const store = useForwardStore()

    expect(store.supported).toBe(false)
  })

  it('平台支持时 supported 为 true', () => {
    setActivePinia(createPinia())
    const bridge = createFakeBridge()
    useMeshStore(bridge)
    const store = useForwardStore()

    expect(store.supported).toBe(true)
  })
})
