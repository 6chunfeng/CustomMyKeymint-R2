<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  MiuixButton,
  MiuixCard,
  MiuixIcon,
  MiuixIconButton,
  MiuixProgressIndicator,
  MiuixSwitchPreference,
} from 'miuix-vue'
import { Close } from 'miuix-vue/icons'
import MiuixBottomSheet from './StableBottomSheet.vue'
import { type Cli, type KeyboxFeed, type KeyboxFeedChannel } from '../cli'
import { afterPaint } from '../app_list/app_list'
import { i18n } from '../i18n'
import { isDev } from '../utils/dev'

const props = defineProps<{ modelValue: boolean, cli: Cli }>()
const emit = defineEmits<{
  'update:modelValue': [open: boolean]
  notify: [message: string, isError?: boolean]
  installed: []
}>()

const feed = ref<KeyboxFeed | null>(null)
const loading = ref(false)
const error = ref('')
const busyId = ref<number | null>(null)
/// Earliest expiry the user is willing to accept, as `YYYY-MM-DD`.
const notBefore = ref('')
const hideExpired = ref(true)
const autoUpdateEnabled = ref(false)
const autoUpdateLoading = ref(false)
const autoUpdateBusy = ref(false)
let generation = 0

const title = computed(() => i18n.t('keybox_feed_title'))

function daysLeft(channel: KeyboxFeedChannel): number | null {
  if (channel.expires_at === null) return null
  return Math.ceil((channel.expires_at - Date.now()) / 86_400_000)
}

function isExpired(channel: KeyboxFeedChannel): boolean {
  const left = daysLeft(channel)
  return left !== null && left <= 0
}

function expiryTone(channel: KeyboxFeedChannel): 'error' | 'warning' | 'normal' {
  const left = daysLeft(channel)
  if (left === null) return 'normal'
  if (left <= 0) return 'error'
  return left <= 3 ? 'warning' : 'normal'
}

function expiryText(channel: KeyboxFeedChannel): string {
  if (!channel.expires) return i18n.t('keybox_feed_expiry_unknown')
  const left = daysLeft(channel)
  if (left === null) return channel.expires
  if (left <= 0) return i18n.t('keybox_feed_expired_at', channel.expires)
  return i18n.t('keybox_feed_expires_in', channel.expires, left)
}

const channels = computed<KeyboxFeedChannel[]>(() => {
  const all = feed.value?.channels ?? []
  return all.filter(channel => {
    if (hideExpired.value && isExpired(channel)) return false
    if (notBefore.value && channel.expires_date && channel.expires_date < notBefore.value) return false
    return true
  })
})

const hiddenByFilter = computed(() => (feed.value?.channels.length ?? 0) - channels.value.length)

async function load(): Promise<void> {
  const current = ++generation
  feed.value = null
  error.value = ''
  loading.value = true
  try {
    await afterPaint()
    const value: KeyboxFeed = isDev()
      ? { host: 'feed.invalid', updated: '', stale: false, channels: [] }
      : await props.cli.fetchKeyboxFeed()
    if (current !== generation || !props.modelValue) return
    feed.value = value
  } catch (reason) {
    if (current === generation) error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (current === generation) loading.value = false
  }
}

async function loadAutoUpdateSetting(): Promise<void> {
  if (isDev()) return
  autoUpdateLoading.value = true
  try {
    autoUpdateEnabled.value = await props.cli.getAutoKeyboxUpdate()
  } catch (reason) {
    emit('notify', reason instanceof Error ? reason.message : String(reason), true)
  } finally {
    autoUpdateLoading.value = false
  }
}

async function setAutoUpdate(enabled: boolean): Promise<void> {
  if (autoUpdateBusy.value || isDev()) return
  autoUpdateBusy.value = true
  try {
    await props.cli.setAutoKeyboxUpdate(enabled)
    autoUpdateEnabled.value = enabled
    emit('notify', i18n.t(enabled
      ? 'keybox_feed_auto_update_enabled'
      : 'keybox_feed_auto_update_disabled'))
  } catch (reason) {
    emit('notify', reason instanceof Error ? reason.message : String(reason), true)
  } finally {
    autoUpdateBusy.value = false
  }
}

async function install(channel: KeyboxFeedChannel): Promise<void> {
  if (busyId.value !== null || isDev()) return
  busyId.value = channel.id
  try {
    await afterPaint()
    const result = await props.cli.installKeyboxFromFeed(channel.id)
    emit('notify', i18n.t('prompt_keybox_replaced'))
    emit('installed')
    requestClose()
    void result
  } catch (reason) {
    emit('notify', reason instanceof Error ? reason.message : String(reason), true)
  } finally {
    busyId.value = null
  }
}

function requestClose(): boolean {
  if (busyId.value !== null) return false
  emit('update:modelValue', false)
  return true
}

defineExpose({ busy: computed(() => busyId.value !== null), requestClose })

watch(() => props.modelValue, open => {
  if (open) {
    notBefore.value = ''
    void load()
    void loadAutoUpdateSetting()
  } else {
    generation++
  }
}, { immediate: true })
</script>

<template>
  <MiuixBottomSheet :model-value="modelValue" :title="title" :close-on-click-modal="busyId === null"
    :allow-dismiss="busyId === null"
    @update:model-value="value => { if (!value) requestClose() }">
    <template #start-action>
      <MiuixIconButton :disabled="busyId !== null" :aria-label="i18n.t('functional_button_cancel')"
        @click="requestClose()">
        <MiuixIcon :icon="Close" />
      </MiuixIconButton>
    </template>
    <div class="keybox-feed" :aria-busy="loading || busyId !== null">
      <p class="keybox-feed-note">{{ i18n.t('keybox_feed_desc') }}</p>

      <MiuixCard press-feedback="none">
        <MiuixSwitchPreference :model-value="autoUpdateEnabled"
          :disabled="autoUpdateLoading || autoUpdateBusy || isDev()"
          :title="i18n.t('keybox_feed_auto_update')"
          :summary="i18n.t('keybox_feed_auto_update_desc')"
          @update:model-value="setAutoUpdate" />
      </MiuixCard>

      <div class="keybox-feed-toolbar">
        <label class="keybox-feed-date">
          <span>{{ i18n.t('keybox_feed_not_before') }}</span>
          <input v-model="notBefore" type="date" :disabled="loading || busyId !== null">
        </label>
        <MiuixButton v-if="notBefore" :disabled="busyId !== null" @click="notBefore = ''">
          {{ i18n.t('keybox_feed_clear_date') }}
        </MiuixButton>
      </div>

      <MiuixCard press-feedback="none">
        <MiuixSwitchPreference :model-value="hideExpired" :disabled="busyId !== null"
          :title="i18n.t('keybox_feed_hide_expired')"
          :summary="i18n.t('keybox_feed_hide_expired_desc')"
          @update:model-value="value => { hideExpired = value }" />
      </MiuixCard>

      <MiuixProgressIndicator v-if="loading && !feed" type="circular" :size="30" />

      <template v-if="feed">
        <p class="keybox-feed-meta">
          {{ feed.updated || i18n.t('keybox_feed_updated_unknown') }}
          <span v-if="feed.stale"> · {{ i18n.t('keybox_feed_stale') }}</span>
        </p>

        <MiuixCard v-for="channel in channels" :key="channel.id" press-feedback="none">
          <div class="keybox-feed-row">
            <div class="keybox-feed-row-main">
              <strong>{{ channel.name || i18n.t('keybox_feed_unnamed', channel.id) }}</strong>
              <span class="keybox-feed-sub">
                {{ channel.brand || i18n.t('keybox_feed_brand_unknown') }}
                <template v-if="channel.serial"> · {{ channel.serial }}</template>
              </span>
              <span class="keybox-feed-expiry" :data-tone="expiryTone(channel)">
                {{ expiryText(channel) }}
              </span>
              <span v-if="channel.incomplete" class="keybox-feed-warn">
                {{ i18n.t('keybox_feed_incomplete') }}
              </span>
            </div>
            <MiuixButton type="primary" :disabled="busyId !== null || isDev()"
              @click="install(channel)">
              <MiuixProgressIndicator v-if="busyId === channel.id" type="circular" :size="18" />
              {{ i18n.t('keybox_feed_install') }}
            </MiuixButton>
          </div>
        </MiuixCard>

        <p v-if="!channels.length" class="keybox-feed-note">
          {{ feed.channels.length ? i18n.t('keybox_feed_filtered_all', hiddenByFilter) : i18n.t('keybox_feed_empty') }}
        </p>
        <p v-else-if="hiddenByFilter > 0" class="keybox-feed-note">
          {{ i18n.t('keybox_feed_filtered_some', hiddenByFilter) }}
        </p>

        <MiuixButton :disabled="loading || busyId !== null" @click="load">
          {{ i18n.t('keybox_feed_refresh') }}
        </MiuixButton>
      </template>

      <p v-if="error" role="alert" class="keybox-feed-error">{{ error }}</p>
      <MiuixButton v-if="error && !feed" :disabled="loading" @click="load">
        {{ i18n.t('functional_button_retry') }}
      </MiuixButton>
    </div>
  </MiuixBottomSheet>
</template>

<style scoped>
.keybox-feed { display: grid; gap: 12px; padding: 0 4px 24px; }
.keybox-feed-note {
  margin: 0;
  color: var(--m-color-on-surface-variant-summary);
  font-size: 13px;
  line-height: 1.55;
}
.keybox-feed-meta { margin: 0; color: var(--m-color-on-surface-variant-summary); font-size: 12.5px; }
.keybox-feed-toolbar { display: flex; align-items: end; gap: 12px; flex-wrap: wrap; }
.keybox-feed-date { display: grid; gap: 6px; font-size: 13px; }
.keybox-feed-date input {
  box-sizing: border-box;
  min-height: 44px;
  padding: 8px 12px;
  border: 1px solid var(--m-color-outline-variant);
  border-radius: 14px;
  background: var(--m-color-surface-container);
  color: inherit;
  font: inherit;
}
.keybox-feed-row { display: flex; align-items: center; gap: 12px; padding: 16px; }
.keybox-feed-row-main { display: grid; gap: 4px; min-width: 0; flex: 1; }
.keybox-feed-row-main strong { overflow-wrap: anywhere; }
.keybox-feed-sub {
  color: var(--m-color-on-surface-variant-summary);
  font-size: 12.5px;
  overflow-wrap: anywhere;
}
.keybox-feed-expiry { font-size: 12.5px; color: var(--m-color-on-surface-variant-summary); }
.keybox-feed-expiry[data-tone='warning'] { color: var(--m-color-warning, #b26a00); }
.keybox-feed-expiry[data-tone='error'] { color: var(--m-color-error); }
.keybox-feed-warn { font-size: 12.5px; color: var(--m-color-error); }
.keybox-feed-error { margin: 0; color: var(--m-color-error); overflow-wrap: anywhere; }
</style>
