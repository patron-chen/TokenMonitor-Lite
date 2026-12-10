<script lang="ts">
  import { backend } from './api';
  import type { HubProfile, HubProfileDraft, SyncDevice, SyncState } from './api';
  import { icons, local, relativeTime, time } from './display';

  let { syncState, apply, now }: { syncState: SyncState | null; apply: (syncState: SyncState) => void; now: number } = $props();
  const statusText = {
    local: ['Only this device', '仅限本机'],
    connecting: ['Connecting…', '连接中…'],
    connected: ['Connected', '已连接'],
    offline: ['Hub offline', 'Hub 离线']
  } satisfies Record<SyncState['phase'], [string, string]>;
  const messages: Record<string, [string, string]> = {
    invalidUrl: ['Enter the Hub HTTPS address, such as https://tokens.example.com.', '请输入 Hub 的 HTTPS 地址，例如 https://tokens.example.com。'],
    invalidSecret: ['Enter the Hub shared key.', '请输入 Hub 共享密钥。'],
    invalidName: ['Enter a name.', '请输入名称。'],
    unauthorized: ['The Hub rejected the shared key.', 'Hub 拒绝了共享密钥。'],
    unreachable: ['Could not reach the Hub. Check the address, TLS certificate, and proxy.', '无法连接 Hub。请检查地址、TLS 证书和代理。'],
    streamDisconnected: ['The live connection was interrupted. Reconnecting…', '实时连接已中断，正在重连…'],
    incompatible: ['This address did not respond as a Lite Hub.', '此地址未返回有效的 Lite Hub 响应。'],
    hubChanged: ['The Hub identity changed. Verify and save the connection again.', 'Hub 身份已变更，请验证并重新保存连接。'],
    connectionChanged: ['The active Hub changed. Try again.', '当前 Hub 已切换，请重试。'],
    conflict: ['The Hub changed since the last update. Try again.', 'Hub 状态已变化，请重试。'],
    collectionFailed: ['Could not collect the next usage snapshot. Retrying…', '无法生成下一份用量快照，正在重试…'],
    tooLarge: ['The usage snapshot is too large for the Hub.', '用量快照超过 Hub 的大小限制。'],
    titlesUnavailable: ['The Hub has disabled session title sharing.', '服务器尚未开放会话标题同步。'],
    settingsUnreadable: ['Could not read the saved Hub settings.', '无法读取已保存的 Hub 设置。'],
    saveFailed: ['Could not save the Hub settings.', '无法保存 Hub 设置。'],
    credentialsUnavailable: ['Windows could not read the saved key. Enter it again.', 'Windows 无法读取已保存的密钥，请重新输入。'],
    serverError: ['The Hub could not complete the request.', 'Hub 无法完成请求。']
  };

  let draft = $state<HubProfileDraft | null>(null);
  let busy = $state(false);
  let feedback = $state<[string, string] | null>(null);
  let failed = $state(false);
  let titlePrompt = $state(false);
  let removePrompt = $state<{ hub: string; device: string } | null>(null);
  let nameDraft = $state<string | null>(null);
  let intervalDraft = $state<number | null>(null);
  let active = $derived(syncState?.profiles.find(profile => profile.id === syncState?.active));
  let online = $derived(syncState?.devices.filter(row => row.online).length ?? 0);

  function describe(error: unknown)
  {
    return typeof error === 'string' && Object.hasOwn(messages, error) ? messages[error] : messages.serverError;
  }

  async function perform<T>(action: () => Promise<T>, done: (value: T) => void)
  {
    if (busy) return;
    busy = true;
    feedback = null;
    failed = false;
    try { done(await action()); }
    catch (error)
    {
      failed = true;
      feedback = describe(error);
    }
    finally { busy = false; }
  }

  function edit(profile?: HubProfile)
  {
    draft = { id: profile?.id ?? null, name: profile?.name ?? '', url: profile?.url ?? '', secret: '' };
    feedback = null;
  }

  function mode(value: string)
  {
    if (value === 'local')
    {
      draft = null;
      titlePrompt = false;
      removePrompt = null;
      if (active) void perform(() => backend.activateSyncProfile(null), apply);
    }
    else if (!active)
    {
      const first = syncState?.profiles[0];
      if (first) switchHub(first.id);
      else edit();
    }
  }

  function switchHub(id: string)
  {
    titlePrompt = false;
    removePrompt = null;
    void perform(() => backend.activateSyncProfile(id), next => {
      apply(next);
      draft = null;
    });
  }

  function save(event: SubmitEvent)
  {
    event.preventDefault();
    if (!draft) return;
    const next = { ...draft };
    void perform(() => backend.saveSyncProfile(next), syncState => {
      apply(syncState);
      draft = null;
    });
  }

  function test()
  {
    if (!draft) return;
    const current = { ...draft };
    void perform(() => backend.testSyncProfile(current), () => {
      feedback = ['Hub connection verified.', 'Hub 连接验证成功。'];
    });
  }

  function removeDevice(row: SyncDevice)
  {
    if (!active || row.online || row.local) return;
    if (removePrompt?.hub !== active.id || removePrompt.device !== row.id)
    {
      removePrompt = { hub: active.id, device: row.id };
      return;
    }
    const hub = active.id;
    void perform(() => backend.removeSyncDevice(hub, row.id), () => { removePrompt = null; });
  }

  function toggleTitles()
  {
    if (syncState?.shareTitles)
    {
      titlePrompt = false;
      void perform(() => backend.setSyncTitles(false), apply);
    }
    else titlePrompt = true;
  }
</script>

<div class="settings-item settings-fact">
  <label for="sync-mode">{local('Sync method', '同步方式')}</label>
  <select id="sync-mode" value={active || draft ? 'hub' : 'local'} onchange={event => mode(event.currentTarget.value)}
    disabled={!syncState || busy}>
    <option value="local">{local('Only this device', '仅限本机')}</option>
    <option value="hub">{local('Connect to a Hub', '连接到 Hub')}</option>
  </select>
</div>

{#if active && syncState}
  <div class="settings-item sync-connection">
    <span class="icon sync-connection-icon" style:--icon={'url(' + icons.sync + ')'} aria-hidden="true"></span>
    <div class="sync-connection-text">
      {#if syncState.profiles.length > 1}
        <select aria-label="Hub" value={active.id} disabled={busy} onchange={event => switchHub(event.currentTarget.value)}>
          {#each syncState.profiles as profile (profile.id)}<option value={profile.id}>{profile.name}</option>{/each}
        </select>
      {:else}
        <strong class="ellipsis">{active.name}</strong>
      {/if}
      <span class="row-meta ellipsis" title={active.url}>{active.url}</span>
      <span class="sync-state" data-phase={syncState.phase} role="status">
        <span class="sync-dot" class:online={syncState.phase === 'connected'} aria-hidden="true"></span>
        {local(...statusText[syncState.phase])}
      </span>
      <span class="row-meta" title={time(syncState.lastUpload)}>{syncState.lastUpload
        ? local('Last upload · ', '上次上传 · ') + relativeTime(syncState.lastUpload, now)
        : local('Waiting for first upload', '等待首次上传')}</span>
      {#if syncState.error}<span class="settings-note error">{local(...describe(syncState.error))}</span>{/if}
    </div>
    <button class="settings-action" type="button" disabled={busy} onclick={() => edit(active)}>{local('Edit', '更改连接')}</button>
  </div>
{/if}

{#if draft}
  <form class="sync-editor" onsubmit={save}>
    <div class="settings-item settings-proxy-field">
      <label for="sync-hub-name">{local('Hub name', 'Hub 名称')}</label>
      <input id="sync-hub-name" type="text" maxlength="120" bind:value={draft.name} disabled={busy} required />
    </div>
    <div class="settings-item settings-proxy-field">
      <label for="sync-hub-url">{local('Hub URL', 'Hub URL')}</label>
      <input id="sync-hub-url" type="url" placeholder="https://tokens.example.com" autocomplete="off" spellcheck="false"
        bind:value={draft.url} disabled={busy} required />
    </div>
    <div class="settings-item settings-proxy-field">
      <label for="sync-hub-secret">{local('Shared key', '共享密钥')}</label>
      <input id="sync-hub-secret" type="password" maxlength="256" autocomplete="new-password" spellcheck="false"
        bind:value={draft.secret} disabled={busy} placeholder={draft.id ? local('Saved key', '已保存密钥') : undefined} />
    </div>
    <div class="settings-item sync-actions">
      <button class="settings-action" type="submit" disabled={busy}>{local('Save connection', '保存连接')}</button>
      <button class="settings-action" type="button" disabled={busy} onclick={test}>{local('Test connection', '测试连接')}</button>
      <button class="settings-action" type="button" disabled={busy} onclick={() => { draft = null; feedback = null; }}>{local('Cancel', '取消')}</button>
      {#if draft.id}
        {@const id = draft.id}
        <button class="settings-action" type="button" disabled={busy} onclick={() => perform(() => backend.removeSyncProfile(id), next => {
          apply(next);
          draft = null;
        })}>{local('Remove Hub', '移除 Hub')}</button>
      {/if}
    </div>
  </form>
{:else if active}
  <div class="settings-item sync-actions">
    <button class="settings-action" type="button" disabled={busy} onclick={() => edit()}>{local('Add Hub', '添加 Hub')}</button>
    <button class="settings-action" type="button" disabled={busy} onclick={() => perform(backend.syncNow, () => {
      feedback = ['Sync requested.', '已请求同步。'];
    })}>{local('Sync now', '立即同步')}</button>
  </div>
{:else}
  <p class="settings-item settings-note">{local('Connect to your Linux Hub to combine usage across devices.', '连接自建 Linux Hub，即可汇总各设备的用量。')}</p>
{/if}

{#if active && syncState}
  <form onsubmit={event => {
    event.preventDefault();
    const current = syncState;
    if (!current) return;
    void perform(() => backend.setSyncDevice(nameDraft ?? current.deviceName, intervalDraft ?? current.intervalMs), next => {
      apply(next);
      nameDraft = null;
      intervalDraft = null;
    });
  }}>
    <div class="settings-item settings-fact sync-device-name-field">
      <label for="sync-device-name">{local('Device name', '设备名称')}</label>
      <input id="sync-device-name" type="text" maxlength="120" value={nameDraft ?? syncState.deviceName}
        oninput={event => { nameDraft = event.currentTarget.value; }} required disabled={busy} />
    </div>
    <div class="settings-item settings-fact">
      <span>{local('Device ID', '设备 ID')}</span>
      <span class="row-meta ellipsis" title={syncState.deviceId}>{syncState.deviceId}</span>
    </div>
    <div class="settings-item settings-fact">
      <label for="sync-frequency">{local('Upload frequency', '同步上传频率')}</label>
      <select id="sync-frequency" value={intervalDraft ?? syncState.intervalMs}
        onchange={event => { intervalDraft = Number(event.currentTarget.value); }} disabled={busy}>
        <option value={0}>{local('Live', '实时')}</option>
        <option value={600_000}>{local('Every 10 min', '每 10 分钟')}</option>
        <option value={1_200_000}>{local('Every 20 min', '每 20 分钟')}</option>
        <option value={1_800_000}>{local('Every 30 min', '每 30 分钟')}</option>
      </select>
    </div>
    {#if nameDraft !== null || intervalDraft !== null}
      <div class="settings-item sync-actions">
        <button class="settings-action" type="submit" disabled={busy}>{local('Save device settings', '保存设备设置')}</button>
      </div>
    {/if}
  </form>

  <div class="settings-item sync-devices">
    <div class="sync-header">
      <strong>{local('Devices', '设备')}</strong>
      <span class="row-meta">{local(online + '/' + syncState.devices.length + ' online', online + '/' + syncState.devices.length + ' 在线')}</span>
    </div>
    {#each syncState.devices as device (device.id)}
      <div class="sync-device-row">
        <span class="sync-dot" class:online={device.online} aria-hidden="true"></span>
        <span class="ellipsis" title={device.name}>{device.name}</span>
        <span class="row-meta ellipsis" title={time(device.lastUpload)}>
          {device.local ? local('This device', '本机') : device.online ? local('Online', '在线') : local('Offline', '离线')}
          {#if device.lastUpload}{' · ' + relativeTime(device.lastUpload, now)}{/if}
        </span>
        {#if !device.local && !device.online}
          <button class="settings-action" type="button" disabled={busy} onclick={() => removeDevice(device)}>
            {removePrompt?.hub === active.id && removePrompt.device === device.id
              ? local('Confirm removal', '确认移除') : local('Remove', '移除')}
          </button>
        {/if}
      </div>
    {/each}
  </div>

  <div class="settings-item">
    <strong>{local('Automatic sync', '自动同步')}</strong>
    <p class="settings-note">{local('Usage, estimated cost, activity, recent sessions and tool quotas.', '用量、估算费用、活动趋势、近期会话和工具额度。')}</p>
  </div>
  <div class="settings-item settings-fact">
    <label for="sync-titles">{local('Share session titles', '同步会话标题')}</label>
    <input id="sync-titles" type="checkbox" class="settings-switch" role="switch" checked={syncState.shareTitles}
      disabled={busy || (!syncState.titlesAllowed && !syncState.shareTitles)}
      onclick={event => { event.preventDefault(); toggleTitles(); }} />
    {#if !syncState.titlesAllowed}
      <p class="settings-note">{local('Enable title sharing on the Hub first.', '需先在 VPS 上开放会话标题同步。')}</p>
    {/if}
  </div>
  {#if titlePrompt && syncState.titlesAllowed && !syncState.shareTitles}
    <div class="settings-item">
      <p class="settings-note">{local('Anyone with access to this Hub can read shared titles.', '有该 Hub 访问权限的设备可以读取已共享的标题。')}</p>
      <div class="sync-actions">
        <button class="settings-action" type="button" disabled={busy} onclick={() => perform(() => backend.setSyncTitles(true), next => {
          apply(next);
          titlePrompt = false;
        })}>{local('Share titles', '共享标题')}</button>
        <button class="settings-action" type="button" disabled={busy} onclick={() => { titlePrompt = false; }}>{local('Cancel', '取消')}</button>
      </div>
    </div>
  {/if}
{/if}

{#if syncState?.cleanupPending}
  <div class="settings-item">
    <p class="settings-note" role="status">{local('Previously shared titles are pending removal.', '之前共享的标题待清理。')}</p>
    <button class="settings-action" type="button" disabled={busy} onclick={() => perform(backend.syncNow, () => {})}>
      {local('Retry removal', '重试清理')}
    </button>
  </div>
{/if}
{#if feedback || (!active && syncState?.error)}
  <p class="settings-item settings-note" class:error={failed || Boolean(syncState?.error)} role="status">
    {local(...(feedback ?? describe(syncState?.error)))}
  </p>
{/if}
