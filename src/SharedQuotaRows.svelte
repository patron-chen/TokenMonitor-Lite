<script lang="ts">
  import type { RemoteQuota } from './api';
  import { relativeTime, time, toolInfo } from './display';
  import QuotaRows from './QuotaRows.svelte';

  let { readings, now }: { readings: RemoteQuota[]; now: number } = $props();
</script>

{#each readings as provider (provider.deviceId + ':' + provider.tool)}
  {@const tool = toolInfo(provider.tool)}
  <article class="quota-tool shared-quota">
    <div class="quota-provider">
      <span class="row-name">
        <span class="icon" style:--icon={'url(' + tool.icon + ')'} aria-hidden="true"></span>
        <span class="ellipsis">{tool.name}</span>
      </span>
      <span class="row-meta ellipsis" title={time(provider.observedAt)}>
        {[provider.plan, provider.deviceName, relativeTime(provider.observedAt, now)].filter(Boolean).join(' · ')}
      </span>
    </div>
    <QuotaRows {provider} {now} />
  </article>
{/each}
