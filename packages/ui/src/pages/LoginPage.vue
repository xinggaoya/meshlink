<script setup lang="ts">
/**
 * 登录 / 注册页。
 *
 * 桌面端采用双栏品牌与认证卡片布局，移动端为紧凑单栏布局；不展示主导航。
 */
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import AppShell from '../components/AppShell.vue'
import AppIcon from '../components/AppIcon.vue'
import BrandMark from '../components/BrandMark.vue'
import { BRAND_NAME, BRAND_TAGLINE } from '../brand'
import { DEFAULT_ACCOUNT_SERVER, normalizeServer } from '../api/defaults'
import { useMeshStore } from '../stores/mesh'

const store = useMeshStore()
const router = useRouter()

const mode = ref<'login' | 'register'>('login')
const username = ref('')
const password = ref('')
const deviceName = ref('')
const server = ref(DEFAULT_ACCOUNT_SERVER)

const usernameError = ref<string | null>(null)
const passwordError = ref<string | null>(null)
const submitError = ref<string | null>(null)
const submitting = ref(false)

const isRegister = computed(() => mode.value === 'register')
const actionLabel = computed(() => (isRegister.value ? '注册' : '登录'))

const HIGHLIGHTS = [
  { icon: 'globe' as const, text: '固定虚拟 IP，设备直连互访' },
  { icon: 'shield' as const, text: '端到端 QUIC 加密链路' },
  { icon: 'layers' as const, text: '桌面端与移动端统一接入' },
]

onMounted(() => {
  if (username.value === '' && store.lastUsername !== '') {
    username.value = store.lastUsername
  }
  if (store.state === 'loading') {
    void store.refresh()
  }
})

function switchMode(next: 'login' | 'register'): void {
  mode.value = next
  submitError.value = null
  usernameError.value = null
  passwordError.value = null
}

async function submit(): Promise<void> {
  usernameError.value = username.value.trim() ? null : '请输入账号'
  passwordError.value = password.value ? null : '请输入密码'
  submitError.value = null

  if (usernameError.value !== null || passwordError.value !== null) {
    return
  }

  submitting.value = true
  const input = {
    username: username.value.trim(),
    password: password.value,
    device_name: deviceName.value.trim(),
    server: normalizeServer(server.value),
  }
  const result = isRegister.value ? await store.register(input) : await store.login(input)
  submitting.value = false
  password.value = ''

  if (result.ok) {
    void router.push('/devices')
    return
  }
  submitError.value = result.error ?? null
}
</script>

<template>
  <AppShell :title="BRAND_NAME" :nav="false" headless>
    <div class="ml-login">
      <section v-if="store.isOnline" class="ml-card ml-login__panel ml-login__done">
        <n-result status="success" title="已登录">
          <template #footer>
            <n-button type="primary" @click="router.push('/devices')">返回</n-button>
          </template>
        </n-result>
      </section>

      <div v-else class="ml-login__frame">
        <!-- 品牌面板（桌面端左侧展示，移动端顶部精简展示） -->
        <aside class="ml-login__brand">
          <div class="ml-login__brand-head">
            <BrandMark class="ml-login__mark" :size="48" variant="tile" />
            <div>
              <h1 class="ml-login__name">{{ BRAND_NAME }}</h1>
              <p class="ml-login__tagline">{{ BRAND_TAGLINE }}</p>
            </div>
          </div>

          <ul class="ml-login__highlights">
            <li v-for="item in HIGHLIGHTS" :key="item.text" class="ml-login__highlight">
              <span class="ml-login__highlight-icon">
                <AppIcon :name="item.icon" :size="16" />
              </span>
              <span>{{ item.text }}</span>
            </li>
          </ul>
        </aside>

        <!-- 认证表单卡片 -->
        <section class="ml-card ml-login__panel">
          <div class="ml-login__head">
            <h2 class="ml-login__heading">{{ actionLabel }}</h2>
            <div class="ml-switch" role="tablist" aria-label="认证模式">
              <button
                type="button"
                class="ml-switch__btn"
                :class="{ 'ml-switch__btn--active': mode === 'login' }"
                :aria-selected="mode === 'login'"
                @click="switchMode('login')"
              >
                登录
              </button>
              <button
                type="button"
                class="ml-switch__btn"
                :class="{ 'ml-switch__btn--active': mode === 'register' }"
                :aria-selected="mode === 'register'"
                @click="switchMode('register')"
              >
                注册
              </button>
            </div>
          </div>

          <n-alert v-if="submitError" type="error" :bordered="false" class="ml-alert">
            {{ submitError }}
          </n-alert>

          <n-form label-placement="top" @submit.prevent="submit">
            <n-form-item
              label="账号"
              required
              :validation-status="usernameError ? 'error' : undefined"
              :feedback="usernameError ?? ''"
            >
              <n-input
                v-model:value="username"
                placeholder="用户名"
                autocomplete="username"
                :status="usernameError ? 'error' : undefined"
              />
            </n-form-item>

            <n-form-item
              label="密码"
              required
              :validation-status="passwordError ? 'error' : undefined"
              :feedback="passwordError ?? ''"
            >
              <n-input
                v-model:value="password"
                type="password"
                show-password-on="click"
                placeholder="密码"
                :autocomplete="isRegister ? 'new-password' : 'current-password'"
                :status="passwordError ? 'error' : undefined"
                @keyup.enter="submit"
              />
            </n-form-item>

            <n-form-item label="设备名">
              <n-input v-model:value="deviceName" placeholder="留空自动命名" />
            </n-form-item>

            <n-collapse class="ml-collapse">
              <n-collapse-item title="自建服务器">
                <n-form-item label="服务器地址">
                  <n-input v-model:value="server" placeholder="https://host:port" />
                </n-form-item>
              </n-collapse-item>
            </n-collapse>

            <n-button
              type="primary"
              size="large"
              block
              class="ml-submit"
              :loading="submitting"
              @click="submit"
            >
              {{ actionLabel }}
            </n-button>
          </n-form>
        </section>
      </div>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-login {
  width: 100%;
  max-width: 440px;
  margin: 0 auto;
  padding: var(--ml-space-4) 0;
}

.ml-login__done {
  width: 100%;
}

.ml-login__frame {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-5);
}

.ml-login__brand {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-login__brand-head {
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
}

.ml-login__mark {
  border-radius: var(--ml-radius-md);
}

.ml-login__name {
  font-size: 20px;
  font-weight: var(--ml-weight-bold);
  letter-spacing: -0.02em;
  color: var(--ml-color-text);
}

.ml-login__tagline {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  margin-top: 2px;
}

.ml-login__highlights {
  display: none;
  margin: 0;
  padding: 0;
  list-style: none;
}

.ml-login__panel {
  padding: var(--ml-space-6);
}

.ml-login__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  margin-bottom: var(--ml-space-5);
}

.ml-login__heading {
  font-size: 20px;
  font-weight: var(--ml-weight-bold);
  letter-spacing: -0.02em;
  color: var(--ml-color-text);
}

.ml-switch {
  display: inline-flex;
  padding: 3px;
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface-sunken);
  border: 1px solid var(--ml-color-border);
}

.ml-switch__btn {
  height: 30px;
  padding: 0 14px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--ml-color-text-muted);
  font-family: inherit;
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  cursor: pointer;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-switch__btn--active {
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}

.ml-alert {
  margin-bottom: var(--ml-space-4);
}

.ml-collapse {
  margin-bottom: var(--ml-space-4);
}

.ml-submit {
  margin-top: var(--ml-space-1);
}

@media (min-width: 900px) {
  .ml-login {
    max-width: 840px;
    padding: 0;
  }

  .ml-login__frame {
    grid-template-columns: minmax(0, 1fr) minmax(0, 420px);
    align-items: stretch;
    gap: var(--ml-space-6);
  }

  .ml-login__brand {
    justify-content: space-between;
    padding: var(--ml-space-8);
    border-radius: var(--ml-radius-lg);
    background: var(--ml-color-surface);
    border: 1px solid var(--ml-color-border);
    box-shadow: var(--ml-shadow-card);
  }

  .ml-login__brand-head {
    flex-direction: column;
    align-items: flex-start;
    gap: var(--ml-space-4);
  }

  .ml-login__name {
    font-size: 26px;
  }

  .ml-login__tagline {
    font-size: var(--ml-size-body);
  }

  .ml-login__highlights {
    display: flex;
    flex-direction: column;
    gap: var(--ml-space-3);
    padding-top: var(--ml-space-6);
    border-top: 1px solid var(--ml-color-border);
  }

  .ml-login__highlight {
    display: flex;
    align-items: center;
    gap: var(--ml-space-3);
    font-size: var(--ml-size-caption);
    color: var(--ml-color-text-muted);
  }

  .ml-login__highlight-icon {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 30px;
    border-radius: var(--ml-radius-xs);
    background: var(--ml-color-primary-soft);
    color: var(--ml-color-primary-strong);
    flex-shrink: 0;
  }
}
</style>
