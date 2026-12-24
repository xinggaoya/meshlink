<script setup lang="ts">
import { inject } from 'vue'
import { darkTheme, dateZhCN, zhCN } from 'naive-ui'
import { titleBarKey } from './titleBar'
import { darkThemeOverrides, themeOverrides } from './styles/theme'
import { useThemeStore } from './stores/theme'

/** 平台标题栏（桌面端有，安卓端没有）。 */
const titleBar = inject(titleBarKey, null)

/** 主题（浅色 / 深色 / 跟随系统）。 */
const theme = useThemeStore()
</script>

<template>
  <n-config-provider
    :theme="theme.isDark ? darkTheme : null"
    :theme-overrides="theme.isDark ? darkThemeOverrides : themeOverrides"
    :locale="zhCN"
    :date-locale="dateZhCN"
  >
    <n-message-provider placement="top">
      <n-dialog-provider>
        <!--
          标题栏在第一行，内容在第二行。
          没有标题栏时第一行是空的（高度 0），内容照样占满。
        -->
        <div class="ml-app">
          <component :is="titleBar" v-if="titleBar" />
          <div class="ml-app__content">
            <router-view />
          </div>
        </div>
      </n-dialog-provider>
    </n-message-provider>
  </n-config-provider>
</template>

<style scoped>
.ml-app {
  display: grid;
  grid-template-rows: auto minmax(0, 1fr);
  height: 100%;
  min-height: 0;
}

.ml-app__content {
  /* 内容永远在第二行（没有标题栏时第一行高度为 0）。 */
  grid-row: 2;
  min-height: 0;
}
</style>
