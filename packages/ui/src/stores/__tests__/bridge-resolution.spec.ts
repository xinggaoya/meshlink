import { describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { useMeshStore } from '../mesh'

describe('桥接解析', () => {
  it('没有安装桥接实现时给出明确错误', () => {
    setActivePinia(createPinia())

    expect(() => useMeshStore()).toThrow(/桥接实现/)
  })
})
