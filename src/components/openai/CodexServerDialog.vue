<template>
  <BaseModal
    :visible="true"
    :title="''"
    :modal-class="'max-w-[1100px]'"
    :body-scroll="false"
    @close="$emit('close')"
  >
    <template #header>
      <div class="flex w-full flex-wrap items-center justify-between gap-2 pr-2">
        <div class="flex items-center gap-1 rounded-md border border-border p-1">
          <button
            class="btn btn--sm"
            :class="activeTab === 'overview' ? 'btn--primary' : 'btn--ghost'"
            @click="activeTab = 'overview'"
          >
            {{ $t('platform.openai.codexDialog.tabOverview') }}
          </button>
          <button
            class="btn btn--sm"
            :class="activeTab === 'logs' ? 'btn--primary' : 'btn--ghost'"
            @click="activeTab = 'logs'"
          >
            {{ $t('platform.openai.codexDialog.tabRequestLogs') }}
          </button>
        </div>
        <div class="flex items-center gap-2">
          <button class="btn btn--secondary btn--sm" :disabled="isLoading" @click="manualRefresh">{{ $t('platform.openai.codexDialog.refresh') }}</button>
          <button
            class="btn btn--sm"
            :class="serverStatus.running ? 'btn--danger' : 'btn--primary'"
            :disabled="isToggling"
            @click="toggleServer"
          >
            <span v-if="isToggling" class="btn-spinner" aria-hidden="true"></span>
            {{ serverStatus.running ? $t('platform.openai.codexDialog.stopService') : $t('platform.openai.codexDialog.startService') }}
          </button>
        </div>
      </div>
    </template>

    <div :class="activeTab === 'overview' ? 'max-h-[80vh] overflow-y-auto pr-1' : 'h-[80vh] overflow-hidden'">
      <div v-if="activeTab === 'overview'" class="space-y-4 p-1">
        <div class="grid gap-4 md:grid-cols-3">
          <div class="space-y-2 rounded-lg border border-border p-3">
            <label class="label mb-0">{{ $t('platform.openai.codexDialog.accessBaseUrl') }}</label>
            <div class="flex gap-2">
              <input class="input font-mono" :value="accessConfig.baseUrl" readonly />
              <button
                class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                v-tooltip="$t('common.copy')"
                @click="copyText(accessConfig.baseUrl)"
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  <rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect>
                  <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>
                </svg>
              </button>
            </div>
          </div>

          <div class="space-y-2 rounded-lg border border-border p-3">
            <label class="label mb-0">{{ $t('platform.openai.codexDialog.publicBaseUrl') }}</label>
            <input
              v-model="publicBaseUrlInput"
              type="text"
              class="input font-mono"
              :placeholder="$t('platform.openai.codexDialog.publicBaseUrlPlaceholder')"
            />
            <div class="text-[12px] text-text-muted">
              {{ $t('platform.openai.codexDialog.publicBaseUrlHint', { localUrl: accessConfig.localBaseUrl }) }}
            </div>
          </div>

          <div class="space-y-2 rounded-lg border border-border p-3">
            <label class="label mb-0">
              {{ $t('platform.openai.codexDialog.apiKey') }}
              <span class="text-danger">*</span>
            </label>
            <div class="flex gap-2">
              <input
                v-model="apiKeyInput"
                :type="showApiKey ? 'text' : 'password'"
                class="input font-mono"
                :class="{ '!border-danger': !apiKeyInput?.trim() }"
                :placeholder="$t('platform.openai.codexDialog.apiKeyPlaceholder')"
              />
              <button
                class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                v-tooltip="showApiKey ? $t('platform.openai.codexDialog.hideApiKey') : $t('platform.openai.codexDialog.showApiKey')"
                @click="showApiKey = !showApiKey"
              >
                <svg v-if="showApiKey" width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                  <path d="M12 7c2.76 0 5 2.24 5 5 0 .65-.13 1.26-.36 1.83l2.92 2.92c1.51-1.26 2.7-2.89 3.43-4.75-1.73-4.39-6-7.5-11-7.5-1.4 0-2.74.25-3.98.7l2.16 2.16C10.74 7.13 11.35 7 12 7zM2 4.27l2.28 2.28.46.46C3.08 8.3 1.78 10.02 1 12c1.73 4.39 6 7.5 11 7.5 1.55 0 3.03-.3 4.38-.84l.42.42L19.73 22 21 20.73 3.27 3 2 4.27z"/>
                </svg>
                <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                  <path d="M12 4.5C7 4.5 2.73 7.61 1 12c1.73 4.39 6 7.5 11 7.5s9.27-3.11 11-7.5c-1.73-4.39-6-7.5-11-7.5zM12 17c-2.76 0-5-2.24-5-5s2.24-5 5-5 5 2.24 5 5-2.24 5-5 5zm0-8c-1.66 0-3 1.34-3 3s1.34 3 3 3 3-1.34 3-3-1.34-3-3-3z"/>
                </svg>
              </button>
              <button
                class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                v-tooltip="$t('platform.openai.codexDialog.generateApiKey')"
                @click="generateApiKey"
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="3" y="3" width="18" height="18" rx="3"></rect>
                  <path d="M12 8v8M8 12h8"></path>
                </svg>
              </button>
              <button
                class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                v-tooltip="$t('common.copy')"
                @click="copyText(apiKeyInput)"
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  <rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect>
                  <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>
                </svg>
              </button>
            </div>
          </div>
        </div>

        <div class="rounded-lg border border-border p-3">
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="space-y-1">
              <div class="label mb-0">{{ $t('platform.openai.codexDialog.relayTitle') }}</div>
              <div class="flex flex-wrap items-center gap-2">
                <span :class="['badge badge--sm', getRelayBadgeClass()]">{{ getRelayStatusText() }}</span>
                <span class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.relayDescription') }}</span>
              </div>
            </div>
            <div class="flex items-center gap-2">
              <button class="btn btn--secondary btn--sm" :disabled="isRefreshingRelay" @click="refreshRelayHealth">
                <span v-if="isRefreshingRelay" class="btn-spinner" aria-hidden="true"></span>
                {{ $t('platform.openai.codexDialog.relayCheckNow') }}
              </button>
              <button class="btn btn--secondary btn--sm" :disabled="isRepairingRelay" @click="repairRelayHealth">
                <span v-if="isRepairingRelay" class="btn-spinner" aria-hidden="true"></span>
                {{ $t('platform.openai.codexDialog.relayRepairNow') }}
              </button>
            </div>
          </div>

          <div class="mt-3 grid gap-3 md:grid-cols-2">
            <div class="rounded-lg border border-border/60 bg-muted/10 p-3">
              <div class="flex items-center justify-between gap-2">
                <div class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.relayLocalEndpoint') }}</div>
                <span :class="['badge badge--sm', relayHealth.local?.healthy ? 'badge--success-tech' : 'badge--danger-tech']">
                  {{ relayHealth.local?.healthy ? $t('platform.openai.codexDialog.relayLayerHealthy') : $t('platform.openai.codexDialog.relayLayerUnknown') }}
                </span>
              </div>
              <div class="mt-2 break-all font-mono text-[12px]">{{ accessConfig.localBaseUrl }}</div>
              <div class="mt-2 text-[12px]" :class="relayHealth.local?.healthy ? 'text-success' : 'text-danger'">
                {{ getRelayLayerSummary(relayHealth.local) }}
              </div>
              <div class="mt-1 text-[11px] text-text-muted">
                {{ getRelayLayerMeta(relayHealth.local) }}
              </div>
            </div>

            <div class="rounded-lg border border-border/60 bg-muted/10 p-3">
              <div class="flex items-center justify-between gap-2">
                <div class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.relayPublicEndpoint') }}</div>
                <span :class="['badge badge--sm', relayHealth.public?.healthy ? 'badge--success-tech' : 'badge--warning-tech']">
                  {{ relayHealth.public?.healthy ? $t('platform.openai.codexDialog.relayLayerHealthy') : $t('platform.openai.codexDialog.relayLayerUnknown') }}
                </span>
              </div>
              <div class="mt-2 break-all font-mono text-[12px]">{{ accessConfig.publicBaseUrl || $t('platform.openai.codexDialog.relayUnavailable') }}</div>
              <div class="mt-2 text-[12px]" :class="relayHealth.public?.healthy ? 'text-success' : 'text-warning'">
                {{ getRelayLayerSummary(relayHealth.public) }}
              </div>
              <div class="mt-1 text-[11px] text-text-muted">
                {{ getRelayLayerMeta(relayHealth.public) }}
              </div>
            </div>
          </div>
        </div>

        <div class="rounded-lg border border-border p-3">
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <div class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfilesTitle') }}</div>
                <span class="badge badge--sm badge--success-tech">
                  {{ $t('platform.openai.codexDialog.gatewayProfilesCount', { enabled: enabledGatewayProfileCount, total: visibleGatewayProfiles.length }) }}
                </span>
              </div>
              <div class="text-[12px] text-text-muted">
                {{ $t('platform.openai.codexDialog.gatewayProfilesHint') }}
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <button class="btn btn--ghost btn--sm" @click="isGatewayProfilesExpanded = !isGatewayProfilesExpanded">
                {{ isGatewayProfilesExpanded ? $t('platform.openai.codexDialog.gatewayProfilesCollapse') : $t('platform.openai.codexDialog.gatewayProfilesExpand') }}
              </button>
              <button
                class="btn btn--secondary btn--sm"
                :disabled="isImportingGatewayProfiles"
                @click="importGatewayProfilesFromTeamTemplate"
              >
                <span v-if="isImportingGatewayProfiles" class="btn-spinner" aria-hidden="true"></span>
                {{ $t('platform.openai.codexDialog.gatewayProfileImportTemplate') }}
              </button>
              <button
                class="btn btn--secondary btn--sm"
                :disabled="isExportingGatewayProfiles || memberScopeProfiles.length === 0"
                @click="exportGatewayProfilesAsTxt"
              >
                <span v-if="isExportingGatewayProfiles" class="btn-spinner" aria-hidden="true"></span>
                {{ $t('platform.openai.codexDialog.gatewayProfileExportTxt') }}
              </button>
              <button class="btn btn--primary btn--sm" @click="openCreateGatewayProfile">
                {{ $t('platform.openai.codexDialog.gatewayProfileAdd') }}
              </button>
            </div>
          </div>

          <div
            v-if="!isGatewayProfilesExpanded && !gatewayProfileDraft"
            class="mt-4 rounded-lg border border-dashed border-border/70 bg-muted/10 px-4 py-3"
          >
            <div class="text-[12px] text-text-muted">
              {{
                visibleGatewayProfiles.length === 0
                  ? $t('platform.openai.codexDialog.gatewayProfilesEmptyHint')
                  : $t('platform.openai.codexDialog.gatewayProfilesHiddenSummary', {
                    enabled: enabledGatewayProfileCount,
                    total: visibleGatewayProfiles.length
                  })
              }}
            </div>
          </div>

          <div
            v-else
            :class="[
              'mt-4 grid gap-4',
              isGatewayProfilesExpanded ? 'lg:grid-cols-[minmax(0,360px)_minmax(0,1fr)]' : 'lg:grid-cols-1'
            ]"
          >
            <div v-if="gatewayProfileDraft" class="rounded-lg border border-border/60 bg-muted/10 p-3">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="text-[13px] font-semibold">
                  {{ editingGatewayProfileId ? $t('common.edit') : $t('platform.openai.codexDialog.gatewayProfileAdd') }}
                </div>
                <span
                  v-if="editingGatewayProfileId && gatewayProfiles.find(profile => profile.id === editingGatewayProfileId)?.isPrimary"
                  class="badge badge--sm badge--warning-tech"
                >
                  {{ $t('platform.openai.codexDialog.gatewayProfilePrimary') }}
                </span>
              </div>

              <div class="mt-3 space-y-3">
                <div class="space-y-2">
                  <label class="label mb-0">
                    {{ $t('platform.openai.codexDialog.gatewayProfileName') }}
                    <span class="text-danger">*</span>
                  </label>
                  <input
                    v-model="gatewayProfileDraft.name"
                    type="text"
                    class="input"
                    :placeholder="$t('platform.openai.codexDialog.gatewayProfileNamePlaceholder')"
                  />
                </div>

                <div class="grid gap-3 md:grid-cols-2">
                  <div class="space-y-2">
                    <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileMemberCode') }}</label>
                    <input
                      v-model="gatewayProfileDraft.memberCode"
                      type="text"
                      class="input font-mono"
                      :placeholder="$t('platform.openai.codexDialog.gatewayProfileMemberCodePlaceholder')"
                    />
                  </div>

                  <div class="space-y-2">
                    <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileRoleTitle') }}</label>
                    <input
                      v-model="gatewayProfileDraft.roleTitle"
                      type="text"
                      class="input"
                      :placeholder="$t('platform.openai.codexDialog.gatewayProfileRoleTitlePlaceholder')"
                    />
                  </div>
                </div>

                <div class="space-y-2">
                  <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfilePersonaSummary') }}</label>
                  <textarea
                    v-model="gatewayProfileDraft.personaSummary"
                    rows="3"
                    class="input min-h-[88px] resize-y"
                    :placeholder="$t('platform.openai.codexDialog.gatewayProfilePersonaSummaryPlaceholder')"
                  ></textarea>
                </div>

                <div class="grid gap-3 md:grid-cols-2">
                  <div class="space-y-2">
                    <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileColor') }}</label>
                    <input
                      v-model="gatewayProfileDraft.color"
                      type="text"
                      class="input font-mono"
                      :placeholder="$t('platform.openai.codexDialog.gatewayProfileColorPlaceholder')"
                    />
                  </div>

                  <div class="space-y-2">
                    <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileEnabled') }}</label>
                    <label class="flex h-[38px] items-center gap-2 rounded-lg border border-border bg-bg-base px-3 text-[13px] text-text">
                      <input v-model="gatewayProfileDraft.enabled" type="checkbox" class="accent-accent" />
                      <span>{{ $t('platform.openai.codexDialog.gatewayProfileEnabled') }}</span>
                    </label>
                  </div>
                </div>

                <div class="space-y-2">
                  <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileNotes') }}</label>
                  <textarea
                    v-model="gatewayProfileDraft.notes"
                    rows="2"
                    class="input min-h-[72px] resize-y"
                    :placeholder="$t('platform.openai.codexDialog.gatewayProfileNotesPlaceholder')"
                  ></textarea>
                </div>

                <div class="space-y-2">
                  <label class="label mb-0">{{ $t('platform.openai.codexDialog.gatewayProfileApiKey') }}</label>
                  <div class="flex gap-2">
                    <input
                      v-model="gatewayProfileDraft.apiKey"
                      :type="showGatewayProfileApiKey ? 'text' : 'password'"
                      class="input font-mono"
                      :placeholder="$t('platform.openai.codexDialog.gatewayProfileApiKeyPlaceholder')"
                    />
                    <button
                      class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                      v-tooltip="showGatewayProfileApiKey ? $t('platform.openai.codexDialog.hideApiKey') : $t('platform.openai.codexDialog.showApiKey')"
                      @click="showGatewayProfileApiKey = !showGatewayProfileApiKey"
                    >
                      <svg v-if="showGatewayProfileApiKey" width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                        <path d="M12 7c2.76 0 5 2.24 5 5 0 .65-.13 1.26-.36 1.83l2.92 2.92c1.51-1.26 2.7-2.89 3.43-4.75-1.73-4.39-6-7.5-11-7.5-1.4 0-2.74.25-3.98.7l2.16 2.16C10.74 7.13 11.35 7 12 7zM2 4.27l2.28 2.28.46.46C3.08 8.3 1.78 10.02 1 12c1.73 4.39 6 7.5 11 7.5 1.55 0 3.03-.3 4.38-.84l.42.42L19.73 22 21 20.73 3.27 3 2 4.27z"/>
                      </svg>
                      <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                        <path d="M12 4.5C7 4.5 2.73 7.61 1 12c1.73 4.39 6 7.5 11 7.5s9.27-3.11 11-7.5c-1.73-4.39-6-7.5-11-7.5zM12 17c-2.76 0-5-2.24-5-5s2.24-5 5-5 5 2.24 5 5-2.24 5-5 5zm0-8c-1.66 0-3 1.34-3 3s1.34 3 3 3 3-1.34 3-3-1.34-3-3-3z"/>
                      </svg>
                    </button>
                    <button
                      class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                      v-tooltip="$t('platform.openai.codexDialog.generateApiKey')"
                      @click="generateGatewayProfileApiKey"
                    >
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                        <rect x="3" y="3" width="18" height="18" rx="3"></rect>
                        <path d="M12 8v8M8 12h8"></path>
                      </svg>
                    </button>
                    <button
                      class="btn btn--icon btn--ghost !h-[34px] !w-[34px] shrink-0"
                      v-tooltip="$t('common.copy')"
                      @click="copyText(gatewayProfileDraft.apiKey)"
                    >
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                        <rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect>
                        <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>
                      </svg>
                    </button>
                  </div>
                  <div class="text-[11px] text-text-muted">
                    {{ $t('platform.openai.codexDialog.gatewayProfileApiKeyHint') }}
                  </div>
                </div>

                <div class="flex flex-wrap items-center justify-end gap-2 pt-1">
                  <button class="btn btn--secondary btn--sm" @click="cancelGatewayProfileEdit">
                    {{ $t('platform.openai.codexDialog.gatewayProfileCancel') }}
                  </button>
                  <button class="btn btn--primary btn--sm" :disabled="isSavingGatewayProfile" @click="saveGatewayProfile">
                    <span v-if="isSavingGatewayProfile" class="btn-spinner" aria-hidden="true"></span>
                    {{ $t('platform.openai.codexDialog.gatewayProfileSave') }}
                  </button>
                </div>
              </div>
            </div>

            <div v-else class="flex min-h-[240px] flex-col items-start justify-center rounded-lg border border-dashed border-border/70 bg-muted/10 p-4">
              <div class="text-[13px] font-semibold">{{ $t('platform.openai.codexDialog.gatewayProfileAdd') }}</div>
              <div class="mt-2 text-[12px] text-text-muted">
                {{ $t('platform.openai.codexDialog.gatewayProfilesEmptyHint') }}
              </div>
              <button class="btn btn--primary btn--sm mt-4" @click="openCreateGatewayProfile">
                {{ $t('platform.openai.codexDialog.gatewayProfileAdd') }}
              </button>
            </div>

            <div v-if="isGatewayProfilesExpanded" class="space-y-3">
              <div
                v-if="visibleGatewayProfiles.length === 0 && gatewayProfileDraft"
                class="rounded-lg border border-dashed border-border/70 bg-muted/10 p-4 text-center"
              >
                <div class="text-[13px] font-semibold">{{ $t('platform.openai.codexDialog.gatewayProfilesEmpty') }}</div>
                <div class="mt-2 text-[12px] text-text-muted">
                  {{ $t('platform.openai.codexDialog.gatewayProfilesEmptyHint') }}
                </div>
              </div>

              <div
                v-for="profile in visibleGatewayProfiles"
                :key="profile.id"
                class="rounded-lg border border-border/60 bg-muted/10 p-3"
              >
                <div class="flex flex-wrap items-start justify-between gap-3">
                  <div class="min-w-0 flex-1">
                    <div class="flex flex-wrap items-center gap-2">
                      <span class="status-dot" :style="{ color: profile.color || '#94a3b8' }"></span>
                      <div class="truncate text-[13px] font-semibold">{{ profile.name }}</div>
                      <span v-if="profile.memberCode" class="badge badge--sm">{{ profile.memberCode }}</span>
                      <span :class="['badge badge--sm', profile.enabled ? 'badge--success-tech' : 'badge--danger-tech']">
                        {{ profile.enabled ? $t('platform.openai.codexDialog.gatewayProfileStatusEnabled') : $t('platform.openai.codexDialog.gatewayProfileStatusDisabled') }}
                      </span>
                      <span v-if="profile.isPrimary" class="badge badge--sm badge--warning-tech">
                        {{ $t('platform.openai.codexDialog.gatewayProfilePrimary') }}
                      </span>
                    </div>

                    <div class="mt-1 text-[12px] text-text-muted">
                      {{ buildGatewayProfileSummary(profile) }}
                    </div>

                    <div v-if="profile.personaSummary" class="mt-2 text-[12px] text-text">
                      {{ profile.personaSummary }}
                    </div>

                    <div class="mt-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.gatewayProfileKeyPreview') }}</div>
                      <div
                        class="mt-1 rounded-lg border border-border/60 bg-bg-base px-3 py-2 font-mono text-[12px]"
                        v-tooltip="profile.apiKey"
                      >
                        {{ maskApiKey(profile.apiKey) }}
                      </div>
                    </div>

                    <div v-if="profile.notes" class="mt-2 text-[11px] text-text-muted">
                      {{ profile.notes }}
                    </div>
                  </div>

                  <div class="flex flex-wrap items-center justify-end gap-2">
                    <button class="btn btn--secondary btn--sm" @click="copyGatewayProfileAccess(profile)">
                      {{ $t('platform.openai.codexDialog.gatewayProfileCopyAccess') }}
                    </button>
                    <button class="btn btn--ghost btn--sm" @click="openEditGatewayProfile(profile)">
                      {{ $t('common.edit') }}
                    </button>
                    <button class="btn btn--ghost btn--sm" :disabled="isSavingGatewayProfile" @click="regenerateGatewayProfileApiKey(profile)">
                      {{ $t('platform.openai.codexDialog.gatewayProfileRegenerate') }}
                    </button>
                    <button class="btn btn--ghost btn--sm" :disabled="isSavingGatewayProfile" @click="toggleGatewayProfileEnabled(profile)">
                      {{ profile.enabled ? $t('platform.openai.codexDialog.gatewayProfileDisable') : $t('platform.openai.codexDialog.gatewayProfileEnable') }}
                    </button>
                    <button class="btn btn--ghost btn--sm text-danger" :disabled="isSavingGatewayProfile" @click="deleteGatewayProfile(profile)">
                      {{ $t('platform.openai.codexDialog.gatewayProfileDelete') }}
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>

        <!-- 策略选择器 + 快捷切换 -->
        <div class="grid gap-4 md:grid-cols-3">
          <div class="flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/20 px-3 py-2">
            <span class="text-[13px] text-text-secondary">{{ $t('platform.openai.codexDialog.poolStrategy') }}</span>
            <div class="flex items-center gap-2">
              <FloatingDropdown placement="bottom-end" :offset="4" :disabled="isChangingStrategy">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px]">{{ getStrategyLabel(poolStrategy) }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      v-for="strategy in strategyOptions"
                      :key="strategy.value"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': strategy.value === poolStrategy }"
                      :disabled="isChangingStrategy"
                      @click="selectStrategy(strategy.value, close)"
                    >
                      <span>{{ strategy.label }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
              <!-- 单个模式下的账号选择器 -->
              <FloatingDropdown v-if="poolStrategy === 'single'" placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    v-tooltip="poolStatus.selectedAccountEmail || $t('platform.openai.codexDialog.selectAccount')"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="truncate max-w-[100px]">{{ poolStatus.selectedAccountEmail || $t('platform.openai.codexDialog.selectAccount') }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      v-for="account in availableAccounts"
                      :key="account.id"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': account.id === selectedAccountId }"
                      @click="selectAccount(account.id, close)"
                    >
                      <span class="truncate">{{ account.email }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
            </div>
          </div>
          <!-- 快捷切换 -->
          <div class="flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/20 px-3 py-2">
            <span class="text-[13px] text-text-secondary">{{ $t('platform.openai.codexDialog.quickSwitch') }}</span>
            <div class="flex items-center gap-2">
              <button
                class="btn btn--secondary btn--sm h-8 px-3"
                v-tooltip="$t('platform.openai.codexDialog.clickToUseAccount')"
                @click="showQuickSwitchModal = 'codex'"
              >
                Codex
              </button>
              <button
                class="btn btn--secondary btn--sm h-8 px-3"
                v-tooltip="$t('platform.openai.codexDialog.clickToUseAccount')"
                @click="showQuickSwitchModal = 'droid'"
              >
                Droid
              </button>
            </div>
          </div>
          <div class="flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/20 px-3 py-2">
            <span class="text-[13px] text-text-secondary">{{ $t('platform.openai.codexDialog.memberScope') }}</span>
            <FloatingDropdown placement="bottom-end" :offset="4">
              <template #trigger="{ isOpen }">
                <button
                  class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                  :class="{ 'btn--light': !isOpen }"
                  type="button"
                >
                  <span class="truncate max-w-[140px] text-[13px]">{{ selectedMemberScopeLabel }}</span>
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                    <path d="M6 9l6 6 6-6"/>
                  </svg>
                </button>
              </template>
              <template #default="{ close }">
                <div class="py-1">
                  <button
                    class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                    :class="{ 'bg-primary/10': !selectedMemberCode }"
                    @click="selectMemberScope('', close)"
                  >
                    <span>{{ $t('platform.openai.codexDialog.memberScopeAll') }}</span>
                  </button>
                  <button
                    v-for="profile in memberScopeProfiles"
                    :key="profile.id"
                    class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                    :class="{ 'bg-primary/10': profile.memberCode === selectedMemberCode }"
                    @click="selectMemberScope(profile.memberCode, close)"
                  >
                    <span class="status-dot" :style="{ color: profile.color || '#94a3b8' }"></span>
                    <span class="truncate">{{ buildMemberScopeLabel(profile) }}</span>
                  </button>
                </div>
              </template>
            </FloatingDropdown>
          </div>
        </div>

        <div class="grid gap-4 md:grid-cols-3">
          <div class="rounded-lg border border-border p-3">
            <div class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.totalAccounts') }}</div>
            <div class="text-[18px] font-semibold">{{ poolStatus.totalAccounts }}</div>
          </div>
          <div class="rounded-lg border border-border p-3">
            <div class="flex items-center justify-between">
              <div class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.totalRequests') }}</div>
              <div class="text-[11px] text-success">+{{ formatNumber(periodStats.todayRequests) }}</div>
            </div>
            <div class="text-[18px] font-semibold">{{ formatNumber(allTimeStats.requests) }}</div>
          </div>
          <div class="rounded-lg border border-border p-3">
            <div class="flex items-center justify-between">
              <div class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.allTimeTokens') }}</div>
              <div class="text-[11px] text-success">+{{ formatTokens(periodStats.todayTokens) }}</div>
            </div>
            <div class="text-[18px] font-semibold">{{ formatTokens(allTimeStats.tokens) }}</div>
          </div>
        </div>

        <!-- 月度趋势图 -->
        <CodexUsageChart
          :loading="isLoadingChart"
          :chart-data="dailyStats"
          :member-series="resolvedDailyStatsSeries"
          :scope-label="selectedMemberScopeLabel"
        />
      </div>

      <div v-else class="flex h-full flex-col gap-2 p-1">
        <div class="flex min-h-0 flex-1 flex-col gap-2 rounded-lg border border-border p-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <h4 class="text-[13px] font-semibold">{{ $t('platform.openai.codexDialog.logsTitle') }}</h4>
            <div class="flex flex-wrap items-center gap-2">
              <!-- 时间范围筛选 -->
              <FloatingDropdown placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px]">{{ getLogRangeLabel(logRange) }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      v-for="range in logRangeOptions"
                      :key="range.value"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': range.value === logRange }"
                      @click="selectLogRange(range.value, close)"
                    >
                      <span>{{ range.label }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
              <!-- 成员筛选 -->
              <FloatingDropdown placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px] truncate max-w-[140px]">{{ selectedMemberScopeLabel }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': !selectedMemberCode }"
                      @click="selectMemberScope('', close)"
                    >
                      <span>{{ $t('platform.openai.codexDialog.memberScopeAll') }}</span>
                    </button>
                    <button
                      v-for="profile in memberScopeProfiles"
                      :key="profile.id"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': profile.memberCode === selectedMemberCode }"
                      @click="selectMemberScope(profile.memberCode, close)"
                    >
                      <span class="status-dot" :style="{ color: profile.color || '#94a3b8' }"></span>
                      <span class="truncate">{{ buildMemberScopeLabel(profile) }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
              <!-- 账号筛选 -->
              <FloatingDropdown placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px] truncate max-w-[120px]">{{ getLogAccountLabel() }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': !logAccountFilter }"
                      @click="selectLogAccount('', close)"
                    >
                      <span>{{ $t('platform.openai.codexDialog.allAccounts') }}</span>
                    </button>
                    <button
                      v-for="account in availableAccounts"
                      :key="account.id"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': account.id === logAccountFilter }"
                      @click="selectLogAccount(account.id, close)"
                    >
                      <span class="truncate">{{ account.email }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
              <!-- 模型筛选 -->
              <input v-model="logModelFilter" class="input h-8 w-[140px]" :placeholder="$t('platform.openai.codexDialog.modelFilterPlaceholder')" />
              <!-- 状态筛选 -->
              <FloatingDropdown placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px]">{{ getLogStatusLabel(logStatusFilter) }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      v-for="status in logStatusOptions"
                      :key="status.value"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': status.value === logStatusFilter }"
                      @click="selectLogStatus(status.value, close)"
                    >
                      <span>{{ status.label }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
              <FloatingDropdown placement="bottom-end" :offset="4">
                <template #trigger="{ isOpen }">
                  <button
                    class="btn btn--secondary btn--sm h-8 flex items-center gap-1 px-2"
                    :class="{ 'btn--light': !isOpen }"
                    type="button"
                  >
                    <span class="text-[13px]">{{ getLogTransportLabel(logTransportFilter) }}</span>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                      <path d="M6 9l6 6 6-6"/>
                    </svg>
                  </button>
                </template>
                <template #default="{ close }">
                  <div class="py-1">
                    <button
                      v-for="transport in logTransportOptions"
                      :key="transport.value"
                      class="dropdown-item flex items-center gap-2 px-3 py-1.5 text-[13px]"
                      :class="{ 'bg-primary/10': transport.value === logTransportFilter }"
                      @click="selectLogTransport(transport.value, close)"
                    >
                      <span>{{ transport.label }}</span>
                    </button>
                  </div>
                </template>
              </FloatingDropdown>
            </div>
          </div>

          <div class="grid min-h-0 flex-1 gap-3 lg:grid-cols-[minmax(0,1.65fr)_minmax(320px,1fr)]">
            <div class="flex min-h-0 flex-col rounded-lg border border-border/60">
              <div class="flex flex-wrap items-center gap-2 border-b border-border/60 px-3 py-2 text-[11px]">
                <span class="text-text-muted">{{ $t('platform.openai.codexDialog.transportOverview') }}</span>
                <span class="badge badge--sm">
                  {{ $t('platform.openai.codexDialog.transportVisibleCount', { count: visibleLogTransportSummary.total }) }}
                </span>
                <span class="badge badge--sm" :class="visibleLogTransportSummary.websocket > 0 ? 'badge--success-tech' : ''">
                  {{ $t('platform.openai.codexDialog.transportSummaryWebSocket', { count: visibleLogTransportSummary.websocket }) }}
                </span>
                <span class="badge badge--sm">
                  {{ $t('platform.openai.codexDialog.transportSummaryHttp', { count: visibleLogTransportSummary.http }) }}
                </span>
                <span
                  class="badge badge--sm"
                  :class="visibleLogTransportSummary.upgraded > 0 ? 'badge--success-tech' : ''"
                >
                  {{ $t('platform.openai.codexDialog.transportSummaryUpgraded', { count: visibleLogTransportSummary.upgraded }) }}
                </span>
              </div>
              <div class="min-h-0 flex-1 overflow-y-auto rounded-t-lg">
                <table class="table table-fixed">
                  <thead class="sticky top-0 z-10 overflow-hidden rounded-t-lg bg-bg-base">
                    <tr>
                      <th class="w-[11%] first:rounded-tl-lg">{{ $t('platform.openai.codexDialog.time') }}</th>
                      <th class="w-[13%]">{{ $t('platform.openai.codexDialog.account') }}</th>
                      <th class="w-[13%]">{{ $t('platform.openai.codexDialog.member') }}</th>
                      <th class="w-[13%]">{{ $t('platform.openai.codexDialog.model') }}</th>
                      <th class="w-[11%]">{{ $t('platform.openai.codexDialog.format') }}</th>
                      <th class="w-[7%] text-right">{{ $t('platform.openai.codexDialog.inputTokens') }}</th>
                      <th class="w-[7%] text-right">{{ $t('platform.openai.codexDialog.outputTokens') }}</th>
                      <th class="w-[7%] text-right">{{ $t('platform.openai.codexDialog.totalTokens') }}</th>
                      <th class="w-[5%]">{{ $t('platform.openai.codexDialog.status') }}</th>
                      <th class="w-[6%] text-right">{{ $t('platform.openai.codexDialog.duration') }}</th>
                      <th class="w-[9%] last:rounded-tr-lg">{{ $t('platform.openai.codexDialog.error') }}</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-if="logPage.items.length === 0">
                      <td colspan="11" class="text-center text-text-muted">{{ $t('platform.openai.codexDialog.noLogs') }}</td>
                    </tr>
                    <tr
                      v-for="log in logPage.items"
                      :key="log.id"
                      :class="[
                        'cursor-pointer transition-colors hover:bg-muted/20',
                        selectedLogId === log.id ? 'bg-primary/5' : ''
                      ]"
                      @click="selectLog(log.id)"
                    >
                      <td class="font-mono text-[11px]">{{ formatTs(log.timestamp) }}</td>
                      <td class="text-[11px] truncate"><span class="inline-block -mb-1" v-tooltip="log.accountEmail">{{ log.accountEmail || '-' }}</span></td>
                      <td class="text-[11px] truncate">
                        <span class="inline-flex max-w-full items-center gap-1">
                          <span
                            v-if="buildLogMemberLabel(log) !== '-'"
                            class="status-dot shrink-0"
                            :style="{ color: log.color || '#94a3b8' }"
                          ></span>
                          <span class="inline-block -mb-1 truncate" v-tooltip="buildLogMemberTooltip(log) || buildLogMemberLabel(log)">
                            {{ buildLogMemberLabel(log) }}
                          </span>
                        </span>
                      </td>
                      <td class="font-mono text-[11px] truncate"><span class="inline-block -mb-1" v-tooltip="log.model">{{ log.model }}</span></td>
                      <td class="text-[11px]">
                        <span class="inline-flex max-w-full items-center gap-1" v-tooltip="buildLogRouteTooltip(log)">
                          <span class="inline-block -mb-1 truncate">
                            {{ buildLogFormatLabel(log) }}
                          </span>
                          <span v-if="isWebsocketLog(log)" class="badge badge--sm">WS</span>
                        </span>
                        <span class="mt-0.5 block truncate font-mono text-[10px] text-text-muted" v-tooltip="buildLogRouteTooltip(log)">
                          {{ buildLogPrimaryPath(log) }}
                        </span>
                      </td>
                      <td class="text-right text-[11px]">{{ formatTokens(log.inputTokens) }}</td>
                      <td class="text-right text-[11px]">{{ formatTokens(log.outputTokens) }}</td>
                      <td class="text-right text-[11px] font-semibold">{{ formatTokens(log.totalTokens) }}</td>
                      <td class="text-center">
                        <span class="inline-flex items-center gap-1" v-tooltip="buildLogStatusTooltip(log)">
                          <span
                            class="status-dot inline-block"
                            :class="log.status === 'success' ? 'text-success' : 'text-danger'"
                          ></span>
                          <span v-if="log.upstreamStatusCode" class="font-mono text-[10px] text-text-muted">
                            {{ log.upstreamStatusCode }}
                          </span>
                        </span>
                      </td>
                      <td class="text-right text-[11px]">{{ formatDuration(log.requestDurationMs) }}</td>
                      <td class="text-[11px] text-danger truncate">
                        <span class="inline-block -mb-1" v-tooltip="buildLogErrorTooltip(log)">{{ log.errorMessage || '-' }}</span>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <div class="flex items-center justify-between border-t border-border/60 px-3 py-2">
                <span class="text-[12px] text-text-muted">{{ $t('platform.openai.codexDialog.totalRecords', { total: logPage.total }) }}</span>
                <div class="flex items-center gap-2">
                  <button class="btn btn--secondary btn--sm" :disabled="logOffset === 0" @click="prevLogPage">{{ $t('platform.openai.codexDialog.prevPage') }}</button>
                  <button
                    class="btn btn--secondary btn--sm"
                    :disabled="logOffset + logLimit >= logPage.total"
                    @click="nextLogPage"
                  >{{ $t('platform.openai.codexDialog.nextPage') }}</button>
                </div>
              </div>
            </div>

            <div class="min-h-0 overflow-y-auto rounded-lg border border-border/60 bg-muted/10 p-3">
              <div v-if="!selectedLog" class="flex min-h-[220px] items-center justify-center rounded-lg border border-dashed border-border/70 bg-bg-base/70 px-4 text-center text-[12px] text-text-muted">
                {{ $t('platform.openai.codexDialog.noRequestSelected') }}
              </div>

              <div v-else class="space-y-4">
                <div>
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <h5 class="text-[13px] font-semibold">{{ $t('platform.openai.codexDialog.requestDetails') }}</h5>
                    <span
                      :class="[
                        'badge badge--sm',
                        selectedLog.status === 'success' ? 'badge--success-tech' : 'badge--danger-tech'
                      ]"
                    >
                      {{ selectedLog.status || '-' }}
                    </span>
                  </div>

                  <div class="mt-3 grid gap-2 sm:grid-cols-2">
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3 sm:col-span-2">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.requestId') }}</div>
                      <div class="mt-1 break-all font-mono text-[12px]">{{ selectedLog.id }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.time') }}</div>
                      <div class="mt-1 text-[12px]">{{ formatTs(selectedLog.timestamp) }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.duration') }}</div>
                      <div class="mt-1 text-[12px]">{{ formatDuration(selectedLog.requestDurationMs) }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.account') }}</div>
                      <div class="mt-1 break-all text-[12px]">{{ selectedLog.accountEmail || '-' }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.member') }}</div>
                      <div class="mt-1 break-all text-[12px]">{{ buildLogMemberLabel(selectedLog) }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.model') }}</div>
                      <div class="mt-1 break-all font-mono text-[12px]">{{ selectedLog.model || '-' }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.transport') }}</div>
                      <div class="mt-1 flex flex-wrap items-center gap-2 text-[12px]">
                        <span>{{ buildLogTransportLabel(selectedLog) }}</span>
                        <span v-if="isWebsocketLog(selectedLog)" class="badge badge--sm">WS</span>
                      </div>
                      <div class="mt-1 text-[11px] text-text-muted">{{ buildLogTransportHint(selectedLog) }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.format') }}</div>
                      <div class="mt-1 flex flex-wrap items-center gap-2 text-[12px]">{{ formatLogFormat(selectedLog.format) }}</div>
                    </div>
                    <div
                      :class="[
                        'p-3 text-[12px] sm:col-span-2 rounded-lg border',
                        getLogTransportMeaningCardClass(selectedLog)
                      ]"
                    >
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.transportMeaning') }}</div>
                      <div class="mt-1 leading-5">{{ buildLogTransportMeaning(selectedLog) }}</div>
                    </div>
                    <div class="rounded-lg border border-border/60 bg-bg-base/70 p-3 sm:col-span-2">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.requestPath') }}</div>
                      <div class="mt-1 break-all font-mono text-[12px]">{{ selectedLog.requestPath || '-' }}</div>
                      <div class="mt-2 text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.upstreamPath') }}</div>
                      <div class="mt-1 break-all font-mono text-[12px]">{{ selectedLog.upstreamPath || '-' }}</div>
                    </div>
                    <div v-if="selectedLog.errorMessage" class="rounded-lg border border-danger/40 bg-danger/5 p-3 sm:col-span-2">
                      <div class="text-[11px] text-text-muted">{{ $t('platform.openai.codexDialog.error') }}</div>
                      <div class="mt-1 whitespace-pre-wrap break-words text-[12px] text-danger">{{ selectedLog.errorMessage }}</div>
                    </div>
                  </div>
                </div>

                <div>
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <h5 class="text-[13px] font-semibold">{{ $t('platform.openai.codexDialog.requestTimeline') }}</h5>
                    <span class="text-[11px] text-text-muted">
                      {{ $t('platform.openai.codexDialog.timelineEventsCount', { count: requestEvents.length }) }}
                    </span>
                  </div>

                  <div
                    v-if="isLoadingRequestEvents"
                    class="mt-3 rounded-lg border border-dashed border-border/70 bg-bg-base/70 px-4 py-6 text-center text-[12px] text-text-muted"
                  >
                    {{ $t('platform.openai.codexDialog.timelineLoading') }}
                  </div>

                  <div
                    v-else-if="requestEvents.length === 0"
                    class="mt-3 rounded-lg border border-dashed border-border/70 bg-bg-base/70 px-4 py-6 text-center text-[12px] text-text-muted"
                  >
                    {{ $t('platform.openai.codexDialog.noTimelineEvents') }}
                  </div>

                  <div v-else class="mt-3 space-y-2">
                    <div
                      v-for="event in requestEvents"
                      :key="event.id"
                      class="rounded-lg border border-border/60 bg-bg-base/70 p-3"
                    >
                      <div class="flex flex-wrap items-center gap-2">
                        <span class="font-mono text-[11px] text-text-muted">#{{ event.sequence }}</span>
                        <span class="font-mono text-[11px] text-text-muted">{{ formatEventTs(event.timestampMs) }}</span>
                        <span :class="['badge badge--sm', getRequestEventStatusBadgeClass(event.status)]">{{ event.status }}</span>
                        <span class="badge badge--sm">{{ event.source || '-' }}</span>
                        <span v-if="event.eventType" class="font-mono text-[11px] text-text-muted">{{ event.eventType }}</span>
                      </div>

                      <div class="mt-2 whitespace-pre-wrap break-words text-[12px] leading-5">{{ event.message }}</div>

                      <div class="mt-2 flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-text-muted">
                        <span>{{ $t('platform.openai.codexDialog.stage') }}: {{ event.stage || '-' }}</span>
                        <span>{{ $t('platform.openai.codexDialog.source') }}: {{ event.source || '-' }}</span>
                        <span>{{ $t('platform.openai.codexDialog.eventType') }}: {{ event.eventType || '-' }}</span>
                        <span>{{ $t('platform.openai.codexDialog.sequence') }}: {{ event.sequence }}</span>
                        <span v-if="event.upstreamStatusCode">{{ $t('platform.openai.codexDialog.httpStatus') }}: {{ event.upstreamStatusCode }}</span>
                        <span v-if="event.websocketStage">{{ $t('platform.openai.codexDialog.websocketStage') }}: {{ event.websocketStage }}</span>
                        <span v-if="event.websocketProxyType">{{ $t('platform.openai.codexDialog.websocketProxyType') }}: {{ event.websocketProxyType }}</span>
                        <span v-if="event.websocketProxyEndpoint">{{ $t('platform.openai.codexDialog.websocketProxyEndpoint') }}: {{ event.websocketProxyEndpoint }}</span>
                        <span v-if="event.websocketUpstreamTarget">{{ $t('platform.openai.codexDialog.websocketUpstreamTarget') }}: {{ event.websocketUpstreamTarget }}</span>
                        <span v-if="typeof event.websocketRetryable === 'boolean'">{{ $t('platform.openai.codexDialog.websocketRetryable') }}: {{ String(event.websocketRetryable) }}</span>
                      </div>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- 快捷切换 Modal -->
    <CodexQuickSwitchModal
      v-if="showQuickSwitchModal"
      :type="showQuickSwitchModal"
      :base-url="accessConfig.baseUrl"
      :api-key="apiKeyInput"
      @close="showQuickSwitchModal = ''"
      @switched="showQuickSwitchModal = ''"
    />
  </BaseModal>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { useI18n } from 'vue-i18n'
import BaseModal from '@/components/common/BaseModal.vue'
import FloatingDropdown from '@/components/common/FloatingDropdown.vue'
import CodexUsageChart from '@/components/openai/CodexUsageChart.vue'
import CodexQuickSwitchModal from '@/components/openai/CodexQuickSwitchModal.vue'

defineEmits(['close'])

const { t: $t } = useI18n()

const isLoading = ref(false)
const isToggling = ref(false)
const isSavingConfig = ref(false)
const isRefreshingRelay = ref(false)
const isRepairingRelay = ref(false)
const showApiKey = ref(false)
const activeTab = ref('overview')
const showQuickSwitchModal = ref('') // 'codex' | 'droid' | ''
const SHARED_PORT = 8766
const DEFAULT_GATEWAY_PROFILE_ID = 'codex-default'

const serverStatus = ref({ running: false, address: `http://127.0.0.1:${SHARED_PORT}`, port: SHARED_PORT, poolStatus: null })
const accessConfig = ref({
  serverUrl: `http://127.0.0.1:${SHARED_PORT}`,
  localBaseUrl: `http://127.0.0.1:${SHARED_PORT}/v1`,
  publicBaseUrl: '',
  baseUrl: `http://127.0.0.1:${SHARED_PORT}/v1`,
  apiKey: ''
})
const poolStatus = ref({
  totalAccounts: 0,
  activeAccounts: 0,
  expiredAccounts: 0,
  coolingAccounts: 0,
  unauthorizedAccounts: 0,
  paymentRequiredAccounts: 0,
  totalRequestsToday: 0,
  totalTokensUsed: 0,
  strategy: 'round-robin',
  selectedAccountId: ''
})
const periodStats = ref({ todayRequests: 0, todayTokens: 0, weekRequests: 0, weekTokens: 0, monthRequests: 0, monthTokens: 0 })
const allTimeStats = ref({ requests: 0, tokens: 0 })
const relayHealth = ref({
  overall: { state: 'unknown' },
  local: {},
  public: {}
})

const apiKeyInput = ref('')
const publicBaseUrlInput = ref('')
const isApiKeyDirty = ref(false)
const isPublicBaseUrlDirty = ref(false)
const poolStrategy = ref('round-robin')
const selectedAccountId = ref('')
const isChangingStrategy = ref(false)
const availableAccounts = ref([])
const gatewayProfiles = ref([])
const isSavingGatewayProfile = ref(false)
const isImportingGatewayProfiles = ref(false)
const isExportingGatewayProfiles = ref(false)
const isGatewayProfilesExpanded = ref(false)
const selectedMemberCode = ref('')
const gatewayProfileDraft = ref(null)
const editingGatewayProfileId = ref('')
const showGatewayProfileApiKey = ref(false)

const visibleGatewayProfiles = computed(() =>
  gatewayProfiles.value.filter(profile => profile.id !== DEFAULT_GATEWAY_PROFILE_ID)
)

const memberScopeProfiles = computed(() =>
  visibleGatewayProfiles.value.filter(profile => profile.memberCode)
)

const enabledGatewayProfileCount = computed(() =>
  visibleGatewayProfiles.value.filter(profile => profile.enabled).length
)

const selectedMemberProfile = computed(() =>
  memberScopeProfiles.value.find(profile => profile.memberCode === selectedMemberCode.value) || null
)

const selectedMemberScopeLabel = computed(() =>
  selectedMemberProfile.value
    ? buildMemberScopeLabel(selectedMemberProfile.value)
    : $t('platform.openai.codexDialog.memberScopeAll')
)

const applyPoolStatus = (rawStatus) => {
  poolStatus.value = toCamel(rawStatus)
  selectedAccountId.value = poolStatus.value.selectedAccountId || ''

  if (poolStatus.value.strategy) {
    const strategyMap = {
      RoundRobin: 'round-robin',
      Single: 'single',
      Smart: 'smart'
    }
    poolStrategy.value = strategyMap[poolStatus.value.strategy] || 'round-robin'
  }
}

// 策略选项
const strategyOptions = [
  { value: 'round-robin', label: $t('platform.openai.codexDialog.strategyRoundRobin') },
  { value: 'single', label: $t('platform.openai.codexDialog.strategySingle') },
  { value: 'smart', label: $t('platform.openai.codexDialog.strategySmart') }
]

// 日志时间范围选项
const logRangeOptions = [
  { value: 'today', label: $t('platform.openai.codexDialog.rangeToday') },
  { value: '7d', label: $t('platform.openai.codexDialog.range7d') },
  { value: '30d', label: $t('platform.openai.codexDialog.range30d') },
  { value: 'all', label: $t('platform.openai.codexDialog.rangeAll') }
]

// 日志状态选项
const logStatusOptions = [
  { value: '', label: $t('platform.openai.codexDialog.allStatus') },
  { value: 'success', label: 'success' },
  { value: 'error', label: 'error' }
]

const logTransportOptions = [
  { value: '', label: $t('platform.openai.codexDialog.allTransport') },
  { value: 'http', label: $t('platform.openai.codexDialog.transportHttp') },
  { value: 'websocket', label: $t('platform.openai.codexDialog.transportWebSocket') }
]

const logPage = ref({ total: 0, items: [] })
const logLimit = ref(50)
const logOffset = ref(0)
const logAccountFilter = ref('')
const logModelFilter = ref('')
const logStatusFilter = ref('')
const logTransportFilter = ref('')
const logRange = ref('7d')
const selectedLogId = ref('')
const requestEvents = ref([])
const isLoadingRequestEvents = ref(false)

// 图表相关状态
const isLoadingChart = ref(false)
const dailyStats = ref([])
const dailyStatsSeries = ref([])
const selectedLog = computed(() =>
  logPage.value.items.find(log => log.id === selectedLogId.value) || null
)
const visibleLogTransportSummary = computed(() => {
  const items = Array.isArray(logPage.value.items) ? logPage.value.items : []
  let websocket = 0
  let upgraded = 0

  for (const log of items) {
    if (isWebsocketLog(log)) {
      websocket += 1
      if (Number(log?.upstreamStatusCode || 0) === 101) {
        upgraded += 1
      }
    }
  }

  return {
    total: items.length,
    websocket,
    http: Math.max(0, items.length - websocket),
    upgraded
  }
})

const resolvedDailyStatsSeries = computed(() => {
  if (!Array.isArray(dailyStatsSeries.value) || dailyStatsSeries.value.length === 0) {
    return []
  }

  const profilesByCode = new Map(
    memberScopeProfiles.value.map(profile => [profile.memberCode, profile])
  )

  return dailyStatsSeries.value.map((series, index) => {
    const memberCode = series?.memberCode || ''
    const profile = profilesByCode.get(memberCode)
    return {
      memberCode,
      displayLabel: profile
        ? buildMemberScopeLabel(profile)
        : (series?.displayLabel || memberCode || `Member ${index + 1}`),
      color: profile?.color || series?.color || '',
      stats: Array.isArray(series?.stats) ? series.stats : []
    }
  })
})

let pollTimer = null
let accessConfigSaveTimer = null
let unlistenRelayHealth = null
let requestEventsLoadToken = 0

// 防抖保存访问配置
const saveAccessConfigDebounced = () => {
  if (accessConfigSaveTimer) {
    clearTimeout(accessConfigSaveTimer)
  }
  accessConfigSaveTimer = setTimeout(() => {
    saveAccessConfig()
  }, 800)
}

const toCamel = (obj) => {
  if (Array.isArray(obj)) return obj.map(toCamel)
  if (!obj || typeof obj !== 'object') return obj
  const out = {}
  for (const [key, value] of Object.entries(obj)) {
    const camel = key.replace(/_([a-z])/g, (_, c) => c.toUpperCase())
    out[camel] = toCamel(value)
  }
  return out
}

const normalizeRelayHealth = (payload) => {
  const data = toCamel(payload || {})
  return {
    overall: data.overall || { state: 'unknown' },
    local: data.local || {},
    public: data.public || {}
  }
}

const getLogRange = () => {
  const now = Math.floor(Date.now() / 1000)
  if (logRange.value === 'all') {
    return { startTs: null, endTs: null }
  }
  if (logRange.value === 'today') {
    const startDate = new Date()
    startDate.setHours(0, 0, 0, 0)
    return { startTs: Math.floor(startDate.getTime() / 1000), endTs: now }
  }
  if (logRange.value === '30d') {
    return { startTs: now - 30 * 24 * 3600, endTs: now }
  }
  return { startTs: now - 7 * 24 * 3600, endTs: now }
}

const formatCompactNumber = (v) => {
  const n = Number(v || 0)
  if (n < 1000) return n.toLocaleString()
  if (n < 1000000) return (n / 1000).toFixed(1).replace(/\.0$/, '') + 'K'
  if (n < 1000000000) return (n / 1000000).toFixed(2).replace(/\.00$/, '') + 'M'
  if (n < 1000000000000) return (n / 1000000000).toFixed(2).replace(/\.00$/, '') + 'B'
  return (n / 1000000000000).toFixed(2).replace(/\.00$/, '') + 'T'
}

const formatNumber = (v) => formatCompactNumber(v)

const formatTokens = (v) => formatCompactNumber(v)

const formatTs = (ts) => {
  if (!ts) return '-'
  const date = new Date(ts * 1000)
  if (Number.isNaN(date.getTime())) return '-'
  const pad = (n) => String(n).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`
}

const formatDuration = (ms) => {
  const n = Number(ms || 0)
  if (n < 1000) return `${n}ms`
  if (n < 60000) return `${(n / 1000).toFixed(1)}s`
  if (n < 3600000) return `${(n / 60000).toFixed(1)}m`
  return `${(n / 3600000).toFixed(1)}h`
}

const formatEventTs = (timestampMs) => {
  const n = Number(timestampMs || 0)
  if (!n) return '-'
  const date = new Date(n)
  if (Number.isNaN(date.getTime())) return '-'
  const pad = (value, width = 2) => String(value).padStart(width, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`
}

const normalizeLogFormatValue = (value) => String(value || '').trim()

const isWebsocketLog = (log) => {
  if (!log || typeof log !== 'object') return false

  const normalizedFormat = normalizeLogFormatValue(log.format)
  if (normalizedFormat === 'responses-websocket' || normalizedFormat === 'openai-responses-websocket') {
    return true
  }

  if (Number(log.upstreamStatusCode || 0) === 101) {
    return true
  }

  if (
    log.websocketStage ||
    log.websocketProxyType ||
    log.websocketProxyEndpoint ||
    log.websocketUpstreamTarget ||
    typeof log.websocketRetryable === 'boolean'
  ) {
    return true
  }

  return String(log.errorMessage || '').toLowerCase().includes('websocket')
}

const formatLogFormat = (value) => {
  const normalized = normalizeLogFormatValue(value)
  switch (normalized) {
    case 'openai-responses':
      return 'responses'
    case 'responses-websocket':
    case 'openai-responses-websocket':
      return 'responses'
    case 'openai-responses-compact':
      return 'compact'
    case 'openai-memories-trace-summarize':
      return 'trace_summarize'
    case 'openai-chat':
      return 'chat'
    default:
      return normalized || '-'
  }
}

const buildLogFormatLabel = (log) => {
  const base = formatLogFormat(log?.format)
  if (base === '-') return base
  return isWebsocketLog(log) ? `${base} · ws` : base
}

const getLogTransportValue = (log) => (isWebsocketLog(log) ? 'websocket' : 'http')

const buildLogTransportLabel = (log) => getLogTransportLabel(getLogTransportValue(log))

const hasWebsocketUpgrade = (log) => isWebsocketLog(log) && Number(log?.upstreamStatusCode || 0) === 101

const buildLogTransportHint = (log) => {
  if (isWebsocketLog(log)) {
    if (hasWebsocketUpgrade(log)) {
      return $t('platform.openai.codexDialog.transportWebSocketUpgrade')
    }
    return $t('platform.openai.codexDialog.transportWebSocketHint')
  }

  const statusCode = Number(log?.upstreamStatusCode || 0)
  if (statusCode > 0) {
    return $t('platform.openai.codexDialog.transportHttpStatusHint', { status: statusCode })
  }
  return $t('platform.openai.codexDialog.transportHttpHint')
}

const buildLogTransportMeaning = (log) => {
  if (isWebsocketLog(log)) {
    if (hasWebsocketUpgrade(log)) {
      return String(log?.status || '').trim() === 'success'
        ? $t('platform.openai.codexDialog.transportMeaningWebSocketReady')
        : $t('platform.openai.codexDialog.transportMeaningWebSocketUpgraded')
    }
    return $t('platform.openai.codexDialog.transportMeaningWebSocketAttempted')
  }

  return $t('platform.openai.codexDialog.transportMeaningHttp')
}

const getLogTransportMeaningCardClass = (log) => {
  if (isWebsocketLog(log)) {
    if (hasWebsocketUpgrade(log) && String(log?.status || '').trim() === 'success') {
      return 'border-success/30 bg-success/5 text-success'
    }
    return 'border-warning/30 bg-warning/5'
  }

  return 'border-border/60 bg-bg-base/70'
}

const buildLogPrimaryPath = (log) => {
  if (!log || typeof log !== 'object') return '-'
  return String(log.requestPath || log.upstreamPath || '').trim() || '-'
}

const buildLogRouteTooltip = (log) => {
  if (!log || typeof log !== 'object') return ''

  const lines = [
    `${$t('platform.openai.codexDialog.transport')}: ${buildLogTransportLabel(log)}`,
    `${$t('platform.openai.codexDialog.requestPath')}: ${String(log.requestPath || '').trim() || '-'}`,
    `${$t('platform.openai.codexDialog.upstreamPath')}: ${String(log.upstreamPath || '').trim() || '-'}`
  ]

  return lines.join('\n')
}

const buildLogStatusTooltip = (log) => {
  if (!log || typeof log !== 'object') return ''

  const lines = [
    `${$t('platform.openai.codexDialog.status')}: ${String(log.status || '').trim() || '-'}`
  ]

  if (log.upstreamStatusCode) {
    lines.push(`${$t('platform.openai.codexDialog.httpStatus')}: ${log.upstreamStatusCode}`)
  }
  if (log.upstreamRequestId) {
    lines.push(`x-request-id: ${String(log.upstreamRequestId).trim()}`)
  }
  if (log.upstreamCfRay) {
    lines.push(`cf-ray: ${String(log.upstreamCfRay).trim()}`)
  }
  if (log.websocketStage) {
    lines.push(`${$t('platform.openai.codexDialog.websocketStage')}: ${String(log.websocketStage).trim()}`)
  }
  if (log.websocketProxyType) {
    lines.push(`${$t('platform.openai.codexDialog.websocketProxyType')}: ${String(log.websocketProxyType).trim()}`)
  }
  if (log.websocketProxyEndpoint) {
    lines.push(`${$t('platform.openai.codexDialog.websocketProxyEndpoint')}: ${String(log.websocketProxyEndpoint).trim()}`)
  }
  if (log.websocketUpstreamTarget) {
    lines.push(`${$t('platform.openai.codexDialog.websocketUpstreamTarget')}: ${String(log.websocketUpstreamTarget).trim()}`)
  }
  if (typeof log.websocketRetryable === 'boolean') {
    lines.push(`${$t('platform.openai.codexDialog.websocketRetryable')}: ${String(log.websocketRetryable)}`)
  }

  return lines.join('\n')
}

const buildLogErrorTooltip = (log) => {
  if (!log || typeof log !== 'object') return ''

  const lines = []
  const errorMessage = String(log.errorMessage || '').trim()
  if (errorMessage) {
    lines.push(errorMessage)
  }

  lines.push(`${$t('platform.openai.codexDialog.requestPath')}: ${String(log.requestPath || '').trim() || '-'}`)
  lines.push(`${$t('platform.openai.codexDialog.upstreamPath')}: ${String(log.upstreamPath || '').trim() || '-'}`)

  if (log.upstreamStatusCode) {
    lines.push(`${$t('platform.openai.codexDialog.httpStatus')}: ${log.upstreamStatusCode}`)
  }
  if (log.upstreamRequestId) {
    lines.push(`x-request-id: ${String(log.upstreamRequestId).trim()}`)
  }
  if (log.upstreamCfRay) {
    lines.push(`cf-ray: ${String(log.upstreamCfRay).trim()}`)
  }

  return lines.join('\n')
}

const getRequestEventStatusBadgeClass = (status) => {
  switch (String(status || '').trim()) {
    case 'success':
      return 'badge--success-tech'
    case 'cancelled':
      return 'badge--warning-tech'
    case 'error':
      return 'badge--danger-tech'
    default:
      return 'badge--warning-tech'
  }
}

const copyText = async (text) => {
  const value = String(text || '').trim()
  if (!value) {
    window.$notify?.warning($t('platform.openai.codexDialog.copyEmpty'))
    return
  }
  try {
    await navigator.clipboard.writeText(value)
    window.$notify?.success($t('common.copySuccess'))
  } catch (error) {
    window.$notify?.error($t('common.copyFailed'))
  }
}

const randomBytesHex = (size = 20) => {
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
    const bytes = new Uint8Array(size)
    crypto.getRandomValues(bytes)
    return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('')
  }
  let out = ''
  for (let i = 0; i < size; i += 1) {
    out += Math.floor(Math.random() * 256).toString(16).padStart(2, '0')
  }
  return out
}

const generateApiKey = () => {
  apiKeyInput.value = `sk-${randomBytesHex(24)}`
  showApiKey.value = true
  window.$notify?.success($t('platform.openai.codexDialog.generateApiKeySuccess'))
}

const normalizeGatewayProfile = (raw) => {
  const profile = toCamel(raw || {})
  return {
    id: profile.id || '',
    name: profile.name || '',
    apiKey: profile.apiKey || '',
    enabled: profile.enabled !== false,
    isPrimary: !!profile.isPrimary,
    memberCode: profile.memberCode || '',
    roleTitle: profile.roleTitle || '',
    personaSummary: profile.personaSummary || '',
    color: profile.color || '',
    notes: profile.notes || ''
  }
}

const buildGatewayProfileDraft = (profile = null) => ({
  name: profile?.name || '',
  apiKey: profile?.apiKey || '',
  enabled: profile?.enabled !== false,
  memberCode: profile?.memberCode || '',
  roleTitle: profile?.roleTitle || '',
  personaSummary: profile?.personaSummary || '',
  color: profile?.color || '',
  notes: profile?.notes || ''
})

const normalizeMemberCode = (value) => String(value || '').toLowerCase().replace(/[^a-z0-9]/g, '')

const maskApiKey = (value) => {
  const trimmed = String(value || '').trim()
  if (!trimmed) return '-'
  if (trimmed.length <= 12) return trimmed
  return `${trimmed.slice(0, 8)}...${trimmed.slice(-4)}`
}

const buildGatewayProfileSummary = (profile) => {
  return [profile.memberCode, profile.roleTitle].filter(Boolean).join(' · ') || $t('platform.openai.codexDialog.gatewayProfileNoSummary')
}

const buildMemberScopeLabel = (profile) => {
  return [profile.name, profile.memberCode].filter(Boolean).join(' · ') || profile.name || profile.memberCode || $t('platform.openai.codexDialog.memberScopeAll')
}

const buildLogMemberLabel = (log) => {
  if (!log || typeof log !== 'object') return '-'

  const displayLabel = String(log.displayLabel || '').trim()
  if (displayLabel) {
    return displayLabel
  }

  const fallback = [log.memberCode, log.roleTitle]
    .map(value => String(value || '').trim())
    .filter(Boolean)
    .join(' · ')

  return fallback || '-'
}

const buildLogMemberTooltip = (log) => {
  if (!log || typeof log !== 'object') return ''

  const summary = [log.memberCode, log.roleTitle]
    .map(value => String(value || '').trim())
    .filter(Boolean)
    .join(' · ')

  return Array.from(new Set([
    String(log.displayLabel || '').trim(),
    summary,
    String(log.gatewayProfileName || '').trim(),
    log.apiKeySuffix ? `...${String(log.apiKeySuffix).trim()}` : ''
  ].filter(Boolean))).join('\n')
}

const currentMemberScopeParam = () => selectedMemberCode.value.trim() || null

const buildGatewayProfilePayload = (draft) => ({
  name: draft.name.trim() || null,
  apiKey: draft.apiKey.trim() || null,
  enabled: !!draft.enabled,
  memberCode: draft.memberCode.trim() || null,
  roleTitle: draft.roleTitle.trim() || null,
  personaSummary: draft.personaSummary.trim() || null,
  color: draft.color.trim() || null,
  notes: draft.notes.trim() || null
})

const buildGatewayProfilesExportFileName = () => {
  const now = new Date()
  const pad = (value) => String(value).padStart(2, '0')
  const date = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`
  return `codex-team-access-${date}.txt`
}

const buildGatewayProfilesExportText = () => {
  const exportProfiles = memberScopeProfiles.value.filter(profile =>
    profile.enabled && profile.apiKey.trim()
  )

  if (exportProfiles.length === 0) {
    return ''
  }

  const publicBaseUrl = (publicBaseUrlInput.value || accessConfig.value.publicBaseUrl || '').trim()
  const localBaseUrl = (accessConfig.value.localBaseUrl || `http://127.0.0.1:${SHARED_PORT}/v1`).trim()
  const primaryBaseUrl = publicBaseUrl || localBaseUrl

  return exportProfiles
    .map((profile) => {
      const memberName = (profile.name || profile.memberCode || 'Member').trim()
      const memberCode = profile.memberCode.trim()
      const lines = [
        `# ${memberName} · ${memberCode}`,
        `OPENAI_BASE_URL=${primaryBaseUrl}`,
        `OPENAI_API_KEY=${profile.apiKey.trim()}`
      ]

      if (localBaseUrl && localBaseUrl !== primaryBaseUrl) {
        lines.push('# Local fallback:')
        lines.push(`# OPENAI_BASE_URL=${localBaseUrl}`)
      }

      return lines.join('\n')
    })
    .join('\n\n')
}

const loadGatewayProfiles = async () => {
  try {
    const raw = await invoke('list_codex_gateway_profiles')
    gatewayProfiles.value = (Array.isArray(raw) ? raw : []).map(normalizeGatewayProfile)
  } catch (error) {
    console.error('Failed to load gateway profiles:', error)
  }
}

const openCreateGatewayProfile = () => {
  editingGatewayProfileId.value = ''
  gatewayProfileDraft.value = buildGatewayProfileDraft()
  showGatewayProfileApiKey.value = false
}

const openEditGatewayProfile = (profile) => {
  editingGatewayProfileId.value = profile.id
  gatewayProfileDraft.value = buildGatewayProfileDraft(profile)
  showGatewayProfileApiKey.value = false
}

const cancelGatewayProfileEdit = () => {
  gatewayProfileDraft.value = null
  editingGatewayProfileId.value = ''
  showGatewayProfileApiKey.value = false
}

const generateGatewayProfileApiKey = () => {
  if (!gatewayProfileDraft.value) return
  const memberCode = normalizeMemberCode(gatewayProfileDraft.value.memberCode)
  gatewayProfileDraft.value.apiKey = memberCode
    ? `sk-team-${memberCode}-${randomBytesHex(4)}`
    : `sk-${randomBytesHex(24)}`
  showGatewayProfileApiKey.value = true
}

const saveGatewayProfile = async () => {
  if (!gatewayProfileDraft.value || isSavingGatewayProfile.value) return
  const name = gatewayProfileDraft.value.name.trim()
  if (!name) {
    window.$notify?.warning($t('platform.openai.codexDialog.gatewayProfileNameRequired'))
    return
  }
  if (editingGatewayProfileId.value && !gatewayProfileDraft.value.apiKey.trim()) {
    window.$notify?.warning($t('platform.openai.codexDialog.gatewayProfileApiKeyRequired'))
    return
  }

  isSavingGatewayProfile.value = true
  try {
    const payload = buildGatewayProfilePayload(gatewayProfileDraft.value)
    if (editingGatewayProfileId.value) {
      await invoke('update_codex_gateway_profile', {
        profileId: editingGatewayProfileId.value,
        ...payload
      })
    } else {
      await invoke('create_codex_gateway_profile', payload)
    }
    await Promise.all([loadGatewayProfiles(), loadAccessConfig()])
    cancelGatewayProfileEdit()
    window.$notify?.success($t('platform.openai.codexDialog.gatewayProfileSaveSuccess'))
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileSaveFailed', { error: error?.message || error }))
  } finally {
    isSavingGatewayProfile.value = false
  }
}

const toggleGatewayProfileEnabled = async (profile) => {
  if (isSavingGatewayProfile.value) return
  isSavingGatewayProfile.value = true
  try {
    await invoke('update_codex_gateway_profile', {
      profileId: profile.id,
      enabled: !profile.enabled
    })
    await Promise.all([loadGatewayProfiles(), loadAccessConfig()])
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileSaveFailed', { error: error?.message || error }))
  } finally {
    isSavingGatewayProfile.value = false
  }
}

const regenerateGatewayProfileApiKey = async (profile) => {
  if (isSavingGatewayProfile.value) return
  isSavingGatewayProfile.value = true
  try {
    const raw = await invoke('regenerate_codex_gateway_profile_api_key', {
      profileId: profile.id
    })
    const updated = normalizeGatewayProfile(raw)
    gatewayProfiles.value = gatewayProfiles.value.map(item => (item.id === updated.id ? updated : item))
    if (editingGatewayProfileId.value === updated.id && gatewayProfileDraft.value) {
      gatewayProfileDraft.value = buildGatewayProfileDraft(updated)
    }
    await loadAccessConfig()
    window.$notify?.success($t('platform.openai.codexDialog.gatewayProfileRegenerated'))
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileSaveFailed', { error: error?.message || error }))
  } finally {
    isSavingGatewayProfile.value = false
  }
}

const deleteGatewayProfile = async (profile) => {
  if (isSavingGatewayProfile.value) return
  const confirmed = window.confirm($t('platform.openai.codexDialog.gatewayProfileDeleteConfirm', { name: profile.name || profile.id }))
  if (!confirmed) return

  isSavingGatewayProfile.value = true
  try {
    await invoke('delete_codex_gateway_profile', { profileId: profile.id })
    await Promise.all([loadGatewayProfiles(), loadAccessConfig()])
    if (editingGatewayProfileId.value === profile.id) {
      cancelGatewayProfileEdit()
    }
    window.$notify?.success($t('platform.openai.codexDialog.gatewayProfileDeleted'))
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileSaveFailed', { error: error?.message || error }))
  } finally {
    isSavingGatewayProfile.value = false
  }
}

const importGatewayProfilesFromTeamTemplate = async () => {
  if (isImportingGatewayProfiles.value) return
  isImportingGatewayProfiles.value = true
  try {
    const raw = await invoke('import_codex_team_template')
    gatewayProfiles.value = (Array.isArray(raw) ? raw : []).map(normalizeGatewayProfile)
    await loadAccessConfig()
    window.$notify?.success($t('platform.openai.codexDialog.gatewayProfileImportSuccess'))
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileSaveFailed', { error: error?.message || error }))
  } finally {
    isImportingGatewayProfiles.value = false
  }
}

const copyGatewayProfileAccess = async (profile) => {
  const baseUrl = accessConfig.value.publicBaseUrl || accessConfig.value.localBaseUrl || accessConfig.value.baseUrl
  await copyText(`BASE_URL=${baseUrl}\nAPI_KEY=${profile.apiKey}`)
}

const exportGatewayProfilesAsTxt = async () => {
  if (isExportingGatewayProfiles.value) return

  const txtContent = buildGatewayProfilesExportText()
  if (!txtContent) {
    window.$notify?.warning($t('platform.openai.codexDialog.gatewayProfileExportEmpty'))
    return
  }

  isExportingGatewayProfiles.value = true
  try {
    const { save } = await import('@tauri-apps/plugin-dialog')
    const { writeTextFile } = await import('@tauri-apps/plugin-fs')

    const filePath = await save({
      defaultPath: buildGatewayProfilesExportFileName(),
      filters: [
        {
          name: 'Text',
          extensions: ['txt']
        }
      ]
    })

    if (!filePath) {
      return
    }

    await writeTextFile(filePath, txtContent)
    window.$notify?.success($t('platform.openai.codexDialog.gatewayProfileExportSuccess'))
  } catch (error) {
    if (error?.message?.includes('Cancelled') || error?.code === 'Cancelled') {
      return
    }
    window.$notify?.error($t('platform.openai.codexDialog.gatewayProfileExportFailed', { error: error?.message || error }))
  } finally {
    isExportingGatewayProfiles.value = false
  }
}

const loadServerStatus = async () => {
  const raw = await invoke('get_codex_server_status')
  const data = toCamel(raw)
  serverStatus.value = {
    running: !!data.running,
    address: data.address || `http://127.0.0.1:${SHARED_PORT}`,
    port: data.port || SHARED_PORT,
    poolStatus: data.poolStatus || null
  }
}

const loadAccessConfig = async () => {
  const raw = await invoke('get_codex_access_config')
  const data = toCamel(raw)
  const persistedApiKey = data.apiKey || ''
  const persistedPublicBaseUrl = data.publicBaseUrl || ''
  const localBaseUrl = data.localBaseUrl || `http://127.0.0.1:${SHARED_PORT}/v1`
  accessConfig.value = {
    serverUrl: data.serverUrl || `http://127.0.0.1:${SHARED_PORT}`,
    localBaseUrl,
    publicBaseUrl: persistedPublicBaseUrl,
    baseUrl: data.baseUrl || persistedPublicBaseUrl || localBaseUrl,
    apiKey: persistedApiKey
  }
  if (!isApiKeyDirty.value || apiKeyInput.value === persistedApiKey) {
    apiKeyInput.value = persistedApiKey
    isApiKeyDirty.value = false
  }
  if (!isPublicBaseUrlDirty.value || publicBaseUrlInput.value === persistedPublicBaseUrl) {
    publicBaseUrlInput.value = persistedPublicBaseUrl
    isPublicBaseUrlDirty.value = false
  }
}

const loadRelayHealth = async () => {
  try {
    const raw = await invoke('get_codex_relay_health_status')
    relayHealth.value = normalizeRelayHealth(raw)
  } catch {
    relayHealth.value = normalizeRelayHealth(null)
  }
}

const getRelayStatusText = () => {
  switch (relayHealth.value?.overall?.state) {
    case 'healthy':
      return $t('platform.openai.codexDialog.relayStatusHealthy')
    case 'local_down':
      return $t('platform.openai.codexDialog.relayStatusLocalDown')
    case 'public_down':
      return $t('platform.openai.codexDialog.relayStatusPublicDown')
    case 'in_progress':
      return $t('platform.openai.codexDialog.relayStatusInProgress')
    default:
      return $t('platform.openai.codexDialog.relayStatusUnknown')
  }
}

const getRelayBadgeClass = () => {
  switch (relayHealth.value?.overall?.state) {
    case 'healthy':
      return 'badge--success-tech'
    case 'local_down':
      return 'badge--danger-tech'
    case 'public_down':
      return 'badge--warning-tech'
    case 'in_progress':
      return 'badge--warning-tech'
    default:
      return 'badge--warning-tech'
  }
}

const buildRelayMetaPart = (labelKey, ts) => {
  if (!ts) return ''
  return $t(labelKey, { value: formatTs(ts) })
}

const getRelayLayerSummary = (layer) => {
  if (layer?.lastError) return layer.lastError
  if (layer?.healthy) return $t('platform.openai.codexDialog.relayLayerHealthy')
  return $t('platform.openai.codexDialog.relayLayerUnknown')
}

const getRelayLayerMeta = (layer) => {
  const parts = [
    buildRelayMetaPart('platform.openai.codexDialog.relayLastChecked', layer?.lastCheckedAt),
    buildRelayMetaPart('platform.openai.codexDialog.relayLastSuccess', layer?.lastSuccessAt)
  ].filter(Boolean)

  if (layer?.lastRepairResult) {
    parts.push($t('platform.openai.codexDialog.relayLastRepair', { value: layer.lastRepairResult }))
  }
  if (layer?.cooldownUntil) {
    parts.push($t('platform.openai.codexDialog.relayCooldownUntil', { value: formatTs(layer.cooldownUntil) }))
  }

  return parts.join(' · ') || $t('platform.openai.codexDialog.relayLayerUnknown')
}

const refreshRelayHealth = async () => {
  if (isRefreshingRelay.value) return
  isRefreshingRelay.value = true
  try {
    const raw = await invoke('refresh_codex_relay_health_status')
    relayHealth.value = normalizeRelayHealth(raw)
    await loadAccessConfig()
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.relayRefreshFailed', { error: error?.message || error }))
  } finally {
    isRefreshingRelay.value = false
  }
}

const repairRelayHealth = async () => {
  if (isRepairingRelay.value) return
  isRepairingRelay.value = true
  try {
    const raw = await invoke('repair_codex_relay_health')
    relayHealth.value = normalizeRelayHealth(raw)
    await Promise.all([loadAccessConfig(), loadServerStatus()])
    window.$notify?.success($t('platform.openai.codexDialog.relayRepairSuccess'))
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.relayRepairFailed', { error: error?.message || error }))
  } finally {
    isRepairingRelay.value = false
  }
}

const loadPoolStatus = async () => {
  try {
    const raw = await invoke('get_codex_pool_status')
    applyPoolStatus(raw)

    // 加载账号列表
    await loadAccounts()
  } catch {
    applyPoolStatus(serverStatus.value.poolStatus || poolStatus.value)
  }
}

const isCodexAccountExpired = (account) => {
  const expiresAt = Number(account?.token?.expiresAt || 0)
  if (!Number.isFinite(expiresAt) || expiresAt <= 0) return true
  return expiresAt <= Math.floor(Date.now() / 1000)
}

const isCodexEligibleAccount = (account) => {
  return account?.accountType === 'oauth' &&
    account?.token &&
    !account?.rtInvalid &&
    !account?.quota?.isForbidden &&
    !isCodexAccountExpired(account)
}

const loadAccounts = async () => {
  try {
    const raw = await invoke('openai_list_accounts')
    const accounts = toCamel(raw)
    availableAccounts.value = accounts.filter(isCodexEligibleAccount)
  } catch {
    availableAccounts.value = []
  }
}

const onStrategyChange = async () => {
  isChangingStrategy.value = true
  try {
    await invoke('set_codex_pool_strategy', { strategy: poolStrategy.value })
    await loadPoolStatus()
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.toggleFailed', { error: error?.message || error }))
  } finally {
    isChangingStrategy.value = false
  }
}

const getStrategyLabel = (value) => {
  const option = strategyOptions.find(s => s.value === value)
  return option?.label || value
}

const selectStrategy = async (value, close) => {
  if (value === poolStrategy.value || isChangingStrategy.value) {
    close()
    return
  }
  isChangingStrategy.value = true
  try {
    await invoke('set_codex_pool_strategy', { strategy: value })
    poolStrategy.value = value
    await loadPoolStatus()
    close()
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.toggleFailed', { error: error?.message || error }))
  } finally {
    isChangingStrategy.value = false
  }
}

const selectAccount = async (accountId, close) => {
  selectedAccountId.value = accountId
  try {
    await invoke('set_codex_selected_account', { accountId })
    await loadPoolStatus()
    close()
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.toggleFailed', { error: error?.message || error }))
  }
}

// 日志筛选相关方法
const getLogRangeLabel = (value) => {
  const option = logRangeOptions.find(r => r.value === value)
  return option?.label || value
}

const getLogStatusLabel = (value) => {
  const option = logStatusOptions.find(s => s.value === value)
  return option?.label || value
}

const getLogTransportLabel = (value) => {
  const option = logTransportOptions.find(transport => transport.value === value)
  return option?.label || value
}

const getLogAccountLabel = () => {
  if (!logAccountFilter.value) {
    return $t('platform.openai.codexDialog.allAccounts')
  }
  const account = availableAccounts.value.find(a => a.id === logAccountFilter.value)
  return account?.email || logAccountFilter.value
}

const loadRequestEvents = async (requestId = selectedLogId.value) => {
  const normalizedRequestId = String(requestId || '').trim()
  const currentLoadToken = ++requestEventsLoadToken

  if (!normalizedRequestId) {
    requestEvents.value = []
    isLoadingRequestEvents.value = false
    return
  }

  isLoadingRequestEvents.value = true
  try {
    const raw = await invoke('get_codex_request_events', { requestId: normalizedRequestId })
    if (currentLoadToken !== requestEventsLoadToken) return
    requestEvents.value = Array.isArray(raw) ? toCamel(raw) : []
  } catch {
    if (currentLoadToken !== requestEventsLoadToken) return
    requestEvents.value = []
  } finally {
    if (currentLoadToken === requestEventsLoadToken) {
      isLoadingRequestEvents.value = false
    }
  }
}

const syncSelectedLog = async () => {
  const items = Array.isArray(logPage.value.items) ? logPage.value.items : []
  if (items.length === 0) {
    selectedLogId.value = ''
    requestEvents.value = []
    isLoadingRequestEvents.value = false
    requestEventsLoadToken += 1
    return
  }

  const hasCurrentSelection = items.some(log => log.id === selectedLogId.value)
  if (!hasCurrentSelection) {
    selectedLogId.value = items[0].id
    return
  }

  if (activeTab.value === 'logs' && selectedLogId.value) {
    await loadRequestEvents(selectedLogId.value)
  }
}

const selectLog = async (logId) => {
  const normalizedLogId = String(logId || '').trim()
  if (!normalizedLogId) return

  if (selectedLogId.value === normalizedLogId) {
    if (activeTab.value === 'logs') {
      await loadRequestEvents(normalizedLogId)
    }
    return
  }

  selectedLogId.value = normalizedLogId
}

const selectMemberScope = async (value, close) => {
  selectedMemberCode.value = value
  close()
}

const selectLogRange = async (value, close) => {
  logRange.value = value
  close()
  await reloadLogs()
}

const selectLogStatus = async (value, close) => {
  logStatusFilter.value = value
  close()
  await reloadLogs()
}

const selectLogTransport = async (value, close) => {
  logTransportFilter.value = value
  close()
  await reloadLogs()
}

const selectLogAccount = async (value, close) => {
  logAccountFilter.value = value
  close()
  await reloadLogs()
}

// 模型筛选防抖
let modelFilterTimer = null
watch(logModelFilter, () => {
  if (modelFilterTimer) {
    clearTimeout(modelFilterTimer)
  }
  modelFilterTimer = setTimeout(() => {
    reloadLogs()
  }, 500)
})

const loadPeriodStats = async () => {
  const raw = await invoke('get_codex_period_stats_from_storage', {
    memberCode: currentMemberScopeParam()
  })
  periodStats.value = toCamel(raw)
}

const loadAllTimeStats = async () => {
  try {
    const raw = await invoke('get_codex_all_time_stats', {
      memberCode: currentMemberScopeParam()
    })
    allTimeStats.value = toCamel(raw)
  } catch {
    allTimeStats.value = { requests: 0, tokens: 0 }
  }
}

const loadDailyStats = async () => {
  isLoadingChart.value = true
  try {
    const raw = await invoke('get_codex_daily_stats_from_storage', {
      days: 30,
      memberCode: currentMemberScopeParam()
    })
    const data = toCamel(raw)
    dailyStats.value = data.stats || []
    dailyStatsSeries.value = Array.isArray(data.series) ? data.series : []
  } catch {
    dailyStats.value = []
    dailyStatsSeries.value = []
  } finally {
    isLoadingChart.value = false
  }
}

const loadLogs = async () => {
  try {
    const range = getLogRange()
    const query = {
      limit: logLimit.value,
      offset: logOffset.value,
      startTs: range.startTs,
      endTs: range.endTs,
      model: logModelFilter.value.trim() || null,
      status: logStatusFilter.value || null,
      transport: logTransportFilter.value || null,
      accountId: logAccountFilter.value.trim() || null,
      memberCode: currentMemberScopeParam()
    }
    const raw = await invoke('query_codex_logs_from_storage', { query })
    logPage.value = toCamel(raw)
    await syncSelectedLog()
  } catch {
    // 静默失败
  }
}

const reloadLogs = async () => {
  logOffset.value = 0
  await loadLogs()
}

const prevLogPage = async () => {
  logOffset.value = Math.max(0, logOffset.value - logLimit.value)
  await loadLogs()
}

const nextLogPage = async () => {
  if (logOffset.value + logLimit.value >= logPage.value.total) return
  logOffset.value += logLimit.value
  await loadLogs()
}

const saveAccessConfig = async () => {
  if (isSavingConfig.value) return
  isSavingConfig.value = true
  try {
    const raw = await invoke('set_codex_access_config', {
      apiKey: apiKeyInput.value,
      publicBaseUrl: publicBaseUrlInput.value
    })
    const data = toCamel(raw)
    const persistedPublicBaseUrl = data.publicBaseUrl || ''
    const localBaseUrl = data.localBaseUrl || accessConfig.value.localBaseUrl
    accessConfig.value = {
      serverUrl: data.serverUrl || accessConfig.value.serverUrl,
      localBaseUrl,
      publicBaseUrl: persistedPublicBaseUrl,
      baseUrl: data.baseUrl || persistedPublicBaseUrl || localBaseUrl,
      apiKey: data.apiKey || ''
    }
    publicBaseUrlInput.value = accessConfig.value.publicBaseUrl
    apiKeyInput.value = accessConfig.value.apiKey
    isApiKeyDirty.value = false
    isPublicBaseUrlDirty.value = false
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.saveConfigFailed', { error: error?.message || error }))
  } finally {
    isSavingConfig.value = false
  }
}

// 监听 API Key 变化，自动保存
watch(apiKeyInput, (newVal, oldVal) => {
  isApiKeyDirty.value = newVal !== (accessConfig.value.apiKey || '')
  if (newVal !== oldVal && isApiKeyDirty.value) {
    saveAccessConfigDebounced()
  }
})

watch(publicBaseUrlInput, (newVal, oldVal) => {
  isPublicBaseUrlDirty.value = newVal !== (accessConfig.value.publicBaseUrl || '')
  if (newVal !== oldVal && isPublicBaseUrlDirty.value) {
    saveAccessConfigDebounced()
  }
})

watch(selectedLogId, async (newValue, oldValue) => {
  if (newValue === oldValue) return
  if (activeTab.value !== 'logs') return
  await loadRequestEvents(newValue)
})

watch(activeTab, async (newValue, oldValue) => {
  if (newValue === oldValue || newValue !== 'logs') return
  if (selectedLogId.value) {
    await loadRequestEvents(selectedLogId.value)
    return
  }
  await syncSelectedLog()
})

watch(selectedMemberCode, async (newValue, oldValue) => {
  if (newValue === oldValue) return
  await Promise.all([loadPeriodStats(), loadAllTimeStats(), loadDailyStats(), reloadLogs()])
})

watch(memberScopeProfiles, (profiles) => {
  if (selectedMemberCode.value && !profiles.some(profile => profile.memberCode === selectedMemberCode.value)) {
    selectedMemberCode.value = ''
  }
})

onMounted(async () => {
  unlistenRelayHealth = await listen('codex-relay-health-changed', (event) => {
    relayHealth.value = normalizeRelayHealth(event.payload)
  })
  // 打开面板时从账号存储重建号池，避免仅读内存快照导致与 OpenAI 列表不一致
  await refreshAllData({ refreshPool: true })
  await loadGatewayProfiles()
  pollTimer = window.setInterval(() => {
    // 轮询时同步重建号池，否则主界面增删账号后此处仍显示旧池状态
    refreshAllData({ refreshPool: true, silent: true })
  }, 1000)
})

onBeforeUnmount(() => {
  if (pollTimer) {
    window.clearInterval(pollTimer)
    pollTimer = null
  }
  if (accessConfigSaveTimer) {
    clearTimeout(accessConfigSaveTimer)
    accessConfigSaveTimer = null
  }
  if (modelFilterTimer) {
    clearTimeout(modelFilterTimer)
    modelFilterTimer = null
  }
  if (typeof unlistenRelayHealth === 'function') {
    unlistenRelayHealth()
    unlistenRelayHealth = null
  }
})

const toggleServer = async () => {
  isToggling.value = true
  try {
    if (serverStatus.value.running) {
      await invoke('stop_codex_server')
      window.$notify?.success($t('platform.openai.codexDialog.stopSuccess'))
    } else {
      await invoke('start_codex_server', {
        config: {
          port: SHARED_PORT,
          poolStrategy: 'round-robin',
          logRequests: true,
          maxLogEntries: 3000,
          apiKey: apiKeyInput.value || null,
          relay: {
            publicBaseUrl: publicBaseUrlInput.value || ''
          }
        }
      })
      window.$notify?.success($t('platform.openai.codexDialog.startSuccess'))
    }
    await refreshAllData()
  } catch (error) {
    window.$notify?.error($t('platform.openai.codexDialog.toggleFailed', { error: error?.message || error }))
  } finally {
    isToggling.value = false
  }
}

const refreshAllData = async ({ refreshPool = false, silent = false } = {}) => {
  if (!silent) {
    isLoading.value = true
  }
  try {
    await Promise.all([loadServerStatus(), loadRelayHealth()])
    await loadAccessConfig()
    if (refreshPool) {
      try {
        const refreshed = await invoke('refresh_codex_pool')
        applyPoolStatus(refreshed)
      } catch (e) {
        console.warn('refresh_codex_pool failed:', e)
      }
    }
    await Promise.all([loadPoolStatus(), loadPeriodStats(), loadAllTimeStats(), loadLogs(), loadDailyStats()])
  } catch (error) {
    console.error('Failed to load codex dialog data:', error)
  } finally {
    if (!silent) {
      isLoading.value = false
    }
  }
}

const manualRefresh = async () => {
  // 先 flush 内存日志到 SQLite 存储
  try {
    await invoke('flush_codex_logs')
  } catch {
    // 忽略 flush 错误
  }
  await refreshAllData({ refreshPool: true })
}
</script>
