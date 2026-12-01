<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { backend } from './api';
  import type { CodexResetForecast } from './api';
  import { local, relativeTime } from './display';
  import { locale } from './language.svelte';

  interface Props
  {
    forecast: CodexResetForecast | null;
    busy: boolean;
    now: number;
  }

  type TooltipEntry =
    | { kind: 'full'; text: string; heading?: boolean; separated?: boolean; caption?: boolean }
    | { kind: 'pair'; label: string; value: string };

  let { forecast, busy, now }: Props = $props();
  const tipId = $props.id();
  let infoButton: HTMLButtonElement | undefined = $state();
  let tip: HTMLDivElement | undefined = $state();
  let tipOpen = $state(false);
  let closeTimer: ReturnType<typeof setTimeout> | undefined;

  function isExpired(item: CodexResetForecast | null, currentMs: number): boolean
  {
    if (item?.status !== 'active') return false;
    const expiresAtMs = Date.parse(item.expiresAt || '');
    return Number.isFinite(expiresAtMs) && expiresAtMs <= currentMs;
  }

  function formatForecastDate(value: string | undefined, currentMs: number): string
  {
    if (!value) return '';
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return '';
    const lang = locale();
    const dayNumber = (input: Date) =>
    {
      const parts = new Intl.DateTimeFormat('en-US-u-ca-gregory-nu-latn', {
        year: 'numeric', month: 'numeric', day: 'numeric'
      }).formatToParts(input);
      const values = Object.fromEntries(parts.map(part => [part.type, part.value]));
      return Date.UTC(Number(values.year), Number(values.month) - 1, Number(values.day));
    };
    const nowDate = new Date(currentMs);
    const dayDelta = Math.round((dayNumber(date) - dayNumber(nowDate)) / 86_400_000);
    if (dayDelta >= -1 && dayDelta <= 1)
    {
      const clock = new Intl.DateTimeFormat(lang, {
        hour: 'numeric', minute: '2-digit', ...(lang.startsWith('zh') ? { hourCycle: 'h23' } : {})
      }).format(date);
      const relativeDay = new Intl.RelativeTimeFormat(lang, { numeric: 'auto' }).format(dayDelta, 'day');
      return `${relativeDay} ${clock}`;
    }
    const crossYear = date.getFullYear() !== nowDate.getFullYear();
    return new Intl.DateTimeFormat(lang, {
      ...(crossYear ? { year: 'numeric' } : {}),
      month: 'short',
      day: 'numeric'
    }).format(date);
  }

  function formatTimeUntil(value: string | undefined, currentMs: number): string
  {
    if (!value) return '';
    const targetMs = Date.parse(value);
    if (!Number.isFinite(targetMs)) return '';
    const remainingMs = targetMs - currentMs;
    if (remainingMs <= 0) return '';
    const hours = remainingMs / 3_600_000;
    const unit = hours >= 48 ? 'day' : (hours >= 1 ? 'hour' : 'minute');
    const divisor = unit === 'day' ? 86_400_000 : (unit === 'hour' ? 3_600_000 : 60_000);
    const amount = Math.max(1, Math.round(remainingMs / divisor));
    const duration = new Intl.NumberFormat(locale(), {
      style: 'unit', unit, unitDisplay: 'long'
    }).format(amount);
    return local(`About ${duration}`, `约 ${duration}`);
  }

  function formatAge(value: string | undefined, currentMs: number): string
  {
    if (!value) return '';
    const at = Date.parse(value);
    return Number.isFinite(at) ? relativeTime(at, currentMs) : '';
  }

  function formatAuthor(value: string | undefined): string
  {
    const author = String(value || '').trim().replace(/^@+/, '');
    return author ? `@${author}` : '';
  }

  function formatPercent(value: number): string
  {
    return new Intl.NumberFormat(locale(), { maximumFractionDigits: 2 }).format(value);
  }

  function formatResetType(value: string | undefined): string
  {
    const kind = String(value || '').trim().toLowerCase();
    if (kind === 'regular') return local('Regular reset', '常规重置');
    if (kind === 'banked') return local('Banked reset', '备用重置额度');
    return '';
  }

  let expired = $derived(isExpired(forecast, now));
  let isLoading = $derived(busy && !forecast);
  let isScheduled = $derived(forecast?.status === 'scheduled');
  let isActive = $derived(forecast?.status === 'active' && !expired);
  let isInactive = $derived(forecast?.status === 'inactive' || expired);
  let isUnavailable = $derived(!isLoading && !isScheduled && !isActive && !isInactive);

  let titleText = $derived(local('Reset forecast', '重置预测'));
  let staleText = $derived(local('Last known result', '上次结果'));
  let disclaimer = $derived(local(
    'Data from codex-resets.com; not official OpenAI information.',
    '数据来自 codex-resets.com，并非 OpenAI 官方信息。'
  ));

  let valueText = $derived.by(() =>
  {
    if (isLoading) return local('Loading…', '加载中…');
    if (isScheduled) return local('Scheduled', '已排期');
    if (isActive && forecast)
    {
      if (forecast.chancePercent != null && Number.isFinite(forecast.chancePercent))
      {
        const pct = formatPercent(forecast.chancePercent);
        return local(`${pct}% chance`, `${pct}% 概率`);
      }
      return local('Signal detected', '检测到信号');
    }
    if (isInactive) return local('No reset signal', '当前没有重置信号');
    if (forecast?.error && forecast.errorKind !== 'invalid-response')
    {
      return local('Connection failed', '连接失败');
    }
    return local('Temporarily unavailable', '暂时无法获取');
  });

  let detailText = $derived.by(() =>
  {
    if (isLoading || !forecast) return '';
    if (isScheduled)
    {
      const scheduledFor = formatForecastDate(forecast.scheduledFor, now);
      const scheduledIn = formatTimeUntil(forecast.scheduledFor, now);
      const expected = scheduledFor
        ? local(`Expected ${[scheduledFor, scheduledIn].filter(Boolean).join(' · ')}`,
          `预计 ${[scheduledFor, scheduledIn].filter(Boolean).join(' · ')}`)
        : local('Time not announced', '时间尚未公布');
      return [expected, forecast.stale ? staleText : ''].filter(Boolean).join(' · ');
    }
    if (isActive)
    {
      const predictedAt = formatForecastDate(forecast.predictedAt, now);
      const expiresAt = formatForecastDate(forecast.expiresAt, now);
      const primary = predictedAt ? local(`Expected ${predictedAt}`, `预计 ${predictedAt}`) : expiresAt;
      return [primary, forecast.stale ? staleText : ''].filter(Boolean).join(' · ');
    }
    if (isInactive) return forecast.stale ? staleText : '';
    return '';
  });

  let tooltipEntries = $derived.by<TooltipEntry[]>(() =>
  {
    const entries: TooltipEntry[] = [];
    if (isScheduled && forecast)
    {
      const resetType = formatResetType(forecast.scheduledResetType);
      entries.push({
        kind: 'full',
        text: [local('Scheduled', '已排期'), resetType].filter(Boolean).join(' · '),
        heading: true
      });
      const scheduledFor = formatForecastDate(forecast.scheduledFor, now);
      const scheduledIn = formatTimeUntil(forecast.scheduledFor, now);
      if (scheduledFor)
      {
        entries.push({ kind: 'full', text: [scheduledFor, scheduledIn].filter(Boolean).join(' · ') });
      }
    }
    else if (isActive && forecast)
    {
      entries.push({ kind: 'full', text: local('Signal detected', '检测到信号'), heading: true });
      const expiresAt = formatForecastDate(forecast.expiresAt, now);
      const expiresIn = formatTimeUntil(forecast.expiresAt, now);
      if (expiresAt)
      {
        entries.push({
          kind: 'full',
          text: `${local('Valid until', '有效至')} ${[expiresAt, expiresIn].filter(Boolean).join(' · ')}`
        });
      }
    }
    if ((isScheduled || isActive) && forecast)
    {
      const observed = isScheduled ? forecast.scheduledAnnouncedAt : forecast.observedAt;
      const source = [formatAuthor(forecast.sourceAuthor), formatAge(observed, now)].filter(Boolean).join(' · ');
      if (source) entries.push({ kind: 'full', text: source, caption: true });
    }
    const latestReset = formatForecastDate(forecast?.latestResetAt, now);
    const latestResetType = formatResetType(forecast?.latestResetType);
    if (latestReset || latestResetType)
    {
      const age = latestReset ? formatAge(forecast?.latestResetAt, now) : '';
      entries.push({
        kind: 'full',
        text: [local('Last reset', '上次重置'), age].filter(Boolean).join(' · '),
        heading: true,
        separated: entries.length > 0
      });
      entries.push({ kind: 'full', text: [latestResetType, latestReset].filter(Boolean).join(' · ') });
    }
    if (forecast?.error && forecast.errorKind !== 'invalid-response')
    {
      entries.push({
        kind: 'pair',
        label: local('Connection failed', '连接失败'),
        value: local('Check network or DNS settings', '请检查网络或 DNS 设置')
      });
    }
    if (forecast?.error)
    {
      const lastAttempt = formatAge(forecast.checkedAt, now);
      if (lastAttempt) entries.push({ kind: 'pair', label: local('Last attempt', '最后尝试'), value: lastAttempt });
    }
    return entries;
  });

  let openAriaLabel = $derived([
    titleText, valueText, detailText,
    local('Open codex-resets.com · third-party reference', '打开 codex-resets.com · 第三方参考')
  ].filter(Boolean).join(', '));

  let infoAriaLabel = $derived([
    ...tooltipEntries.map(entry => entry.kind === 'pair' ? `${entry.label}: ${entry.value}` : entry.text),
    disclaimer
  ].join(', '));

  onMount(() =>
  {
    const viewport = infoButton?.closest('.viewport');
    const onScroll = () => hideTip();
    viewport?.addEventListener('scroll', onScroll, { passive: true });
    return () =>
    {
      clearTimeout(closeTimer);
      viewport?.removeEventListener('scroll', onScroll);
      if (tip?.matches(':popover-open')) tip.hidePopover();
    };
  });

  function positionTip()
  {
    if (!tip || !infoButton || !tip.matches(':popover-open')) return;
    const anchor = infoButton.getBoundingClientRect();
    const panel = tip.getBoundingClientRect();
    const space = 8;
    const right = window.innerWidth - panel.width - space;
    const bottom = window.innerHeight - panel.height - space;
    const above = anchor.top - panel.height - space;
    tip.style.left = Math.max(space, Math.min(right, anchor.left - 4)) + 'px';
    tip.style.top = Math.max(space, Math.min(bottom, above >= space ? above : anchor.bottom + space)) + 'px';
  }

  async function showTip()
  {
    clearTimeout(closeTimer);
    if (!tooltipEntries.length) return;
    tipOpen = true;
    await tick();
    if (!tip || !tipOpen) return;
    if (!tip.matches(':popover-open')) tip.showPopover();
    positionTip();
  }

  function scheduleHideTip()
  {
    clearTimeout(closeTimer);
    if (infoButton?.matches(':focus-visible')) return;
    closeTimer = setTimeout(hideTip, 150);
  }

  function hideTip()
  {
    clearTimeout(closeTimer);
    tipOpen = false;
    if (tip?.matches(':popover-open')) tip.hidePopover();
  }

  function outside(event: PointerEvent)
  {
    if (!tipOpen) return;
    const target = event.target;
    if (!(target instanceof Node) || infoButton?.contains(target) || tip?.contains(target)) return;
    hideTip();
  }

  function openSource()
  {
    void backend.openCodexResetForecastPage().catch(() => {});
  }
</script>

<svelte:window onresize={positionTip} onpointerdown={outside} />

<div class="codex-reset-forecast" class:is-loading={isLoading} class:is-unavailable={isUnavailable}>
  <button class="codex-reset-forecast-open" type="button" aria-label={openAriaLabel} onclick={openSource}></button>
  <span class="codex-reset-forecast-head">
    <span class="codex-reset-forecast-title">
      <span class="codex-reset-forecast-label">{titleText}</span>
      {#if tooltipEntries.length}
        <span class="codex-reset-forecast-info-wrap">
          <button class="quota-banked-info codex-reset-forecast-info" type="button" bind:this={infoButton}
            aria-label={infoAriaLabel} aria-describedby={tipOpen ? tipId : undefined}
            onpointerenter={() => void showTip()} onpointerleave={scheduleHideTip}
            onfocus={() => void showTip()} onblur={scheduleHideTip}
            onclick={() => tipOpen ? hideTip() : void showTip()}
            onkeydown={event =>
            {
              if (event.key === 'Escape' && tipOpen)
              {
                event.preventDefault();
                event.stopPropagation();
                hideTip();
              }
            }}>i</button>
        </span>
      {/if}
    </span>
    <span class="codex-reset-forecast-value">{valueText}</span>
  </span>
  {#if detailText}
    <span class="codex-reset-forecast-detail">{detailText}</span>
  {/if}
</div>

<div id={tipId} class="forecast-tip codex-reset-forecast-tip" popover="manual" role="tooltip" bind:this={tip}
  onpointerenter={() => clearTimeout(closeTimer)} onpointerleave={scheduleHideTip}>
  {#if tipOpen && tooltipEntries.length}
    {#each tooltipEntries as entry}
      {#if entry.kind === 'full'}
        <span class="codex-reset-forecast-tip-full" class:is-heading={entry.heading}
          class:is-separated={entry.separated} class:is-caption={entry.caption}>{entry.text}</span>
      {:else}
        <span class="codex-reset-forecast-tip-row">
          <span>{entry.label}</span>
          <span>{entry.value}</span>
        </span>
      {/if}
    {/each}
    <span class="codex-reset-forecast-disclaimer">{disclaimer}</span>
  {/if}
</div>
