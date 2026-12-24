<script setup lang="ts">
/**
 * 安全桌面的**密码输入框**（被控端锁屏 / 停在登录界面时出现）。
 *
 * 密码走 `Text` 事件（Unicode，不依赖被控端的键盘布局）——
 * 锁屏界面时主控端的普通按键**不发**，避免两条输入路径打架。
 *
 * **安全**：输入框是 `type="password"`，发送后立刻清空；密码不进日志。
 */
import { ref, watch } from 'vue'

const props = defineProps<{
  /** 锁屏画面 / 登录界面 / UAC 同意框（决定提示文案）。 */
  state: number
}>()

const emit = defineEmits<{
  /** 提交一段文本（密码）。 */
  (event: 'submit', text: string): void
}>()

/** 输入框里的内容（只在内存里，提交后清空）。 */
const text = ref('')

/** 状态变化时清空（不留上一次的密码）。 */
watch(
  () => props.state,
  () => {
    text.value = ''
  },
)

/** 提示文案。 */
const hint = () => {
  switch (props.state) {
    case 1:
      return '对方已锁定'
    case 3:
      return '对方有提权确认，请确认'
    default:
      return '请输入对方的登录密码'
  }
}

/** 提交（回车）。 */
function submit() {
  const value = text.value
  if (!value) {
    return
  }
  emit('submit', value)
  // 立刻清空 —— 密码不留在界面上。
  text.value = ''
}
</script>

<template>
  <div class="ml-unlock">
    <div
      class="ml-unlock__box"
      @pointerdown.stop
      @pointerup.stop
      @pointermove.stop
      @keydown.stop
      @keyup.stop
    >
      <p class="ml-unlock__hint">{{ hint() }}</p>
      <input
        class="ml-unlock__input"
        type="password"
        autocomplete="off"
        spellcheck="false"
        aria-label="登录密码"
        :placeholder="state === 3 ? '' : '密码'"
        v-model="text"
        @keydown.enter.prevent="submit"
      />
      <button class="ml-unlock__submit" type="button" @click="submit">发送</button>
    </div>
  </div>
</template>

<style scoped>
.ml-unlock {
  position: absolute;
  inset: 0;
  z-index: 3;
  display: flex;
  align-items: flex-start;
  justify-content: center;
  padding-top: calc(var(--ml-space-8) + var(--ml-space-6) + var(--ml-space-2));
  pointer-events: none;
}

.ml-unlock__box {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  padding: var(--ml-space-2) var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  box-shadow: var(--ml-shadow-float);
  pointer-events: auto;
}

.ml-unlock__hint {
  margin: 0;
  color: var(--ml-color-text-muted);
  font-size: var(--ml-size-body);
  white-space: nowrap;
}

.ml-unlock__input {
  min-width: 180px;
  padding: var(--ml-space-1) var(--ml-space-2);
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  font-size: var(--ml-size-body);
}

.ml-unlock__input:focus {
  outline: none;
  border-color: var(--ml-color-primary);
}

.ml-unlock__submit {
  padding: var(--ml-space-1) var(--ml-space-3);
  border: none;
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-primary);
  color: var(--ml-color-text-inverse);
  font-size: var(--ml-size-body);
  cursor: pointer;
}
</style>
