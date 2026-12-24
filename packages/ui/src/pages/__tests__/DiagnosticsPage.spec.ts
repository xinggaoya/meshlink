import { describe, expect, it } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import DiagnosticsPage from '../DiagnosticsPage.vue'
import { mountPage, pageButton } from '../../__tests__/pageHarness'
import { loggedInStatus } from '../../stores/__tests__/fakeBridge'
import type { DoctorReport } from '../../api/types'

/** 一份有正常、有警告、有失败的报告。 */
const report: DoctorReport = {
  checks: [
    {
      name: '账号',
      status: 'ok',
      detail: '已登录 alice（本机设备 书房机）',
      hint: null,
    },
    {
      name: '入站 UDP',
      status: 'warn',
      detail: '没放行：只能走中继，直连打不通（延迟高）',
      hint: '在界面点「授权放行」，或手工放行守护进程的 UDP 入站',
    },
    {
      name: '路由',
      status: 'fail',
      detail: '虚拟网段 100.66.0.0/16 的路由落在「Clash」上，不是 meshlink0',
      hint: '先退出占用的 VPN / 代理软件，再重新加入网络',
    },
  ],
}

describe('DiagnosticsPage', () => {
  it('跑一遍诊断并逐项显示结论', async () => {
    const { wrapper, bridge } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
      },
      '/diagnostics',
    )
    await flushPromises()

    expect(bridge.calls.doctor).toBe(1)
    expect(wrapper.text()).toContain('账号')
    expect(wrapper.text()).toContain('入站 UDP')
    expect(wrapper.text()).toContain('路由')
    expect(wrapper.text()).toContain('正常')
    expect(wrapper.text()).toContain('警告')
    expect(wrapper.text()).toContain('失败')
  })

  it('有问题时显示建议动作', async () => {
    const { wrapper } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
      },
      '/diagnostics',
    )
    await flushPromises()

    expect(wrapper.text()).toContain('先退出占用的 VPN / 代理软件，再重新加入网络')
  })

  it('失败项排在最前面', async () => {
    const { wrapper } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
      },
      '/diagnostics',
    )
    await flushPromises()

    const names = wrapper.findAll('.ml-diag__name').map((item) => item.text())
    expect(names[0]).toBe('路由')
    expect(names[names.length - 1]).toBe('账号')
  })

  it('点「重新检查」再跑一遍', async () => {
    const { wrapper, bridge } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
      },
      '/diagnostics',
    )
    await flushPromises()

    await pageButton(wrapper, '重新检查')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.doctor).toBe(2)
  })

  it('点「导出支持包」把包导出并显示路径', async () => {
    const { wrapper, bridge } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
        exportSupportBundle: async () => ({
          path: 'C:\Users\me\meshlink-support.zip',
          files: ['doctor.json', 'logs/meshlinkd.log'],
        }),
      },
      '/diagnostics',
    )
    await flushPromises()

    await pageButton(wrapper, '导出支持包')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.supportBundle).toBe(1)
    expect(wrapper.text()).toContain('meshlink-support.zip')
  })

  it('平台不支持导出时不显示按钮', async () => {
    const { wrapper } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        doctor: async () => report,
        supportBundle: false,
      },
      '/diagnostics',
    )
    await flushPromises()

    expect(pageButton(wrapper, '导出支持包')).toBeUndefined()
  })

  it('平台不支持诊断时给出提示', async () => {
    const { wrapper } = await mountPage(
      DiagnosticsPage,
      {
        getStatus: async () => loggedInStatus,
        diagnostics: false,
      },
      '/diagnostics',
    )
    await flushPromises()

    expect(wrapper.text()).toContain('当前平台不支持诊断')
  })
})
