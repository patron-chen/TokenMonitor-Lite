<script lang="ts">
  import type { SyncDeviceUsage } from './api';
  import { compact, cost, icons, local, relativeTime, time, toolInfo } from './display';

  let { devices, now, open }: { devices: SyncDeviceUsage[]; now: number; open: (device: SyncDeviceUsage) => void } = $props();
</script>

{#each devices as device (device.id)}
  <details class="usage-row device-usage">
    <summary class="usage-trigger">
      <span class="row-name">
        <span class="icon" style:--icon={'url(' + icons.devices + ')'} aria-hidden="true"></span>
        <span class="ellipsis" title={device.name}>{device.name}</span>
      </span>
      <span class="row-meta" title={time(device.lastUpload)}>
        <span class="sync-dot" class:online={device.online} aria-hidden="true"></span>
        {device.local ? local('This device', '本机') : device.online ? local('Online', '在线') : local('Offline', '离线')}
        {#if device.lastUpload}{' · ' + relativeTime(device.lastUpload, now)}{/if}
      </span>
      <span class="device-usage-total">{device.summary ? compact(device.summary.usage.tokens) : '—'}</span>
      <span class="row-cost">{device.summary ? cost(device.summary.usage) : ''}</span>
    </summary>
    {#each device.summary?.tools ?? [] as tool (tool.key)}
      <div class="device-tools">
        <span class="ellipsis">{toolInfo(tool.key).name}</span>
        <span class="mono">{compact(tool.usage.tokens)}</span>
        <span class="row-cost">{cost(tool.usage)}</span>
      </div>
    {/each}
    <button class="settings-action device-select" type="button" onclick={() => open(device)}>
      {local('Show device usage', '查看该设备用量')}
    </button>
  </details>
{:else}
  <p class="notice">{local('Waiting for devices to sync.', '等待设备同步。')}</p>
{/each}
