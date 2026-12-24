import type { GlobalThemeOverrides } from 'naive-ui'

/**
 * Naive UI 主题覆盖（浅色 / 深色），与 styles/tokens.css 保持完全同色同尺度。
 */

export const PRIMARY_COLOR = '#2563eb'

export const FONT_FAMILY =
  "'Inter', -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', 'Helvetica Neue', Arial, sans-serif"

export const MONO_FAMILY =
  "'JetBrains Mono', 'SF Mono', Menlo, Consolas, 'Courier New', monospace"

export const RADIUS = '14px'
export const RADIUS_SMALL = '10px'

const SHARED_TYPOGRAPHY = {
  fontFamily: FONT_FAMILY,
  fontFamilyMono: MONO_FAMILY,
  fontSize: '14px',
  fontSizeSmall: '13px',
  fontSizeTiny: '12px',
  fontSizeMedium: '15px',
  fontSizeLarge: '18px',
  borderRadius: RADIUS,
  borderRadiusSmall: RADIUS_SMALL,
}

export const themeOverrides: GlobalThemeOverrides = {
  common: {
    ...SHARED_TYPOGRAPHY,
    primaryColor: PRIMARY_COLOR,
    primaryColorHover: '#1d4ed8',
    primaryColorPressed: '#1e40af',
    primaryColorSuppl: PRIMARY_COLOR,
    infoColor: '#0369a1',
    successColor: '#15803d',
    warningColor: '#b45309',
    errorColor: '#b91c1c',
    bodyColor: '#f5f7fb',
    cardColor: '#ffffff',
    modalColor: '#ffffff',
    popoverColor: '#ffffff',
    tableColor: '#ffffff',
    inputColor: '#f8fafd',
    borderColor: '#e2e8f0',
    dividerColor: '#e2e8f0',
    textColorBase: '#0f172a',
    textColor1: '#0f172a',
    textColor2: '#475569',
    textColor3: '#64748b',
    hoverColor: '#edf1f7',
  },
  Card: {
    borderRadius: RADIUS,
    color: '#ffffff',
    borderColor: '#e2e8f0',
    boxShadow: '0 1px 2px rgba(15, 23, 42, 0.04), 0 4px 12px rgba(15, 23, 42, 0.03)',
  },
  Input: {
    borderRadius: RADIUS_SMALL,
    heightMedium: '42px',
    heightLarge: '46px',
    color: '#f8fafd',
    colorFocus: '#ffffff',
    border: '1px solid #e2e8f0',
    borderHover: '1px solid #cbd5e1',
    borderFocus: '1px solid #2563eb',
  },
  Button: {
    borderRadiusMedium: RADIUS_SMALL,
    borderRadiusSmall: '8px',
    heightMedium: '40px',
    heightLarge: '46px',
    fontWeight: '500',
  },
  Select: {
    peers: {
      InternalSelection: {
        borderRadius: RADIUS_SMALL,
        heightMedium: '42px',
        heightLarge: '46px',
        color: '#f8fafd',
        border: '1px solid #e2e8f0',
      },
    },
  },
  Tag: {
    borderRadius: '8px',
  },
  Alert: {
    borderRadius: RADIUS,
  },
  Modal: {
    borderRadius: RADIUS,
  },
  Dialog: {
    borderRadius: RADIUS,
  },
  Drawer: {
    borderRadius: RADIUS,
  },
  Popover: {
    borderRadius: RADIUS,
  },
  Result: {
    padding: '24px 0',
  },
  Statistic: {
    fontSize: '20px',
  },
}

export const darkThemeOverrides: GlobalThemeOverrides = {
  common: {
    ...SHARED_TYPOGRAPHY,
    primaryColor: '#60a5fa',
    primaryColorHover: '#93c5fd',
    primaryColorPressed: '#3b82f6',
    primaryColorSuppl: '#60a5fa',
    infoColor: '#38bdf8',
    successColor: '#4ade80',
    warningColor: '#fbbf24',
    errorColor: '#f87171',
    bodyColor: '#0b0f17',
    cardColor: '#131924',
    modalColor: '#131924',
    popoverColor: '#1a2232',
    tableColor: '#131924',
    inputColor: '#0e131c',
    borderColor: '#222c3c',
    dividerColor: '#222c3c',
    textColorBase: '#f1f5f9',
    textColor1: '#f1f5f9',
    textColor2: '#94a3b8',
    textColor3: '#7c8ba1',
    hoverColor: '#1a2232',
  },
  Card: {
    borderRadius: RADIUS,
    color: '#131924',
    borderColor: '#222c3c',
    boxShadow: '0 1px 2px rgba(0, 0, 0, 0.35), 0 6px 20px rgba(0, 0, 0, 0.25)',
  },
  Input: {
    borderRadius: RADIUS_SMALL,
    heightMedium: '42px',
    heightLarge: '46px',
    color: '#0e131c',
    colorFocus: '#131924',
    border: '1px solid #222c3c',
    borderHover: '1px solid #334155',
    borderFocus: '1px solid #60a5fa',
  },
  Button: {
    borderRadiusMedium: RADIUS_SMALL,
    borderRadiusSmall: '8px',
    heightMedium: '40px',
    heightLarge: '46px',
    fontWeight: '500',
  },
  Select: {
    peers: {
      InternalSelection: {
        borderRadius: RADIUS_SMALL,
        heightMedium: '42px',
        heightLarge: '46px',
        color: '#0e131c',
        border: '1px solid #222c3c',
      },
    },
  },
  Tag: {
    borderRadius: '8px',
  },
  Alert: {
    borderRadius: RADIUS,
  },
}
