<script lang="ts">
  import { defaultHomeOrder, maxHomeItemCount, minHomeItemCount, toolIds } from './api';
  import type { HomeActivitySettings, HomeModuleCounts, HomeModuleId, HomeSettings, Preferences, ToolId } from './api';
  import { icons, local, toolInfo, viewLabel } from './display';
  import { availableHomeModules, hasCustomOrder, moveInOrder, normalizeOrder } from './home-preferences';

  interface Props
  {
    preferences: Preferences;
    syncActive: boolean;
    saving: boolean;
    setPreferences: (next: Preferences) => void;
  }

  let { preferences, syncActive, saving, setPreferences }: Props = $props();

  let expandedModule = $state<HomeModuleId | null>(null);
  let draftCounts = $state<Partial<Record<keyof HomeModuleCounts, number>>>({});

  const moduleMeta: Record<HomeModuleId, { label: string; icon: string }> = $derived({
    limits: { label: viewLabel('limits'), icon: icons.limits },
    tools: { label: viewLabel('tools'), icon: icons.tools },
    models: { label: viewLabel('models'), icon: icons.models },
    activity: { label: local('Activity', '活动'), icon: icons.trends },
    sessions: { label: viewLabel('sessions'), icon: icons.sessions },
    devices: { label: viewLabel('devices'), icon: icons.devices }
  });

  const countNotes: Record<keyof HomeModuleCounts, string> = $derived({
    tools: local('Number of top tools shown on Home.', '主页展示的排名前列工具数量。'),
    models: local('Number of top models shown on Home.', '主页展示的排名前列模型数量。'),
    sessions: local('Number of recent sessions shown on Home.', '主页展示的最近会话条数。'),
    devices: local('Number of synced devices shown on Home.', '主页展示的同步设备数量。')
  });

  let availableModules = $derived(availableHomeModules(preferences.home.order, syncActive));
  let visibleCount = $derived(availableModules.filter(id => !preferences.home.hidden.includes(id)).length);
  let hiddenAvailableCount = $derived(availableModules.length - visibleCount);
  let moduleOrderCustomized = $derived(hasCustomOrder(preferences.home.order, defaultHomeOrder, availableModules));

  let limitOrder = $derived(normalizeOrder(preferences.home.limits.order, toolIds));
  let limitOrderCustomized = $derived(hasCustomOrder(limitOrder, toolIds));
  let limitHiddenCount = $derived(preferences.home.limits.hidden.length);

  function saveHome(patch: Partial<HomeSettings>)
  {
    setPreferences({ ...preferences, home: { ...preferences.home, ...patch } });
  }

  function toggleModuleVisibility(id: HomeModuleId)
  {
    const hidden = new Set(preferences.home.hidden);
    if (hidden.has(id)) hidden.delete(id);
    else
    {
      if (visibleCount <= 1) return;
      hidden.add(id);
    }
    saveHome({ hidden: Array.from(hidden) });
  }

  function moveModule(id: HomeModuleId, direction: -1 | 1)
  {
    const order = moveInOrder(preferences.home.order, availableModules, id, direction);
    saveHome({ order });
  }

  function resetModuleOrder()
  {
    saveHome({ order: [...defaultHomeOrder] });
  }

  function showAllModules()
  {
    const shownSet = new Set(availableModules);
    saveHome({ hidden: preferences.home.hidden.filter(id => !shownSet.has(id)) });
  }

  function updateCount(key: keyof HomeModuleCounts, next: number)
  {
    const clamped = Math.max(minHomeItemCount, Math.min(maxHomeItemCount, Math.round(next)));
    saveHome({ counts: { ...preferences.home.counts, [key]: clamped } });
  }

  function toggleLimitProvider(tool: ToolId)
  {
    const hidden = new Set(preferences.home.limits.hidden);
    if (hidden.has(tool)) hidden.delete(tool);
    else hidden.add(tool);
    saveHome({ limits: { ...preferences.home.limits, hidden: Array.from(hidden) } });
  }

  function moveLimitProvider(tool: ToolId, direction: -1 | 1)
  {
    const order = moveInOrder(limitOrder, limitOrder, tool, direction);
    saveHome({ limits: { ...preferences.home.limits, order } });
  }

  function resetLimitOrder()
  {
    saveHome({ limits: { ...preferences.home.limits, order: [...toolIds] } });
  }

  function showAllLimitProviders()
  {
    saveHome({ limits: { ...preferences.home.limits, hidden: [] } });
  }

  function toggleActivityChart(key: keyof HomeActivitySettings, checked: boolean)
  {
    const next = { ...preferences.home.activity, [key]: checked };
    if (!next.heatmap && !next.trend) return;
    saveHome({ activity: next });
  }
</script>

{#snippet eyeIcon(hidden: boolean)}
  <svg viewBox="0 0 24 24" aria-hidden="true">
    <path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z" />
    <path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z" />
    {#if hidden}
      <path d="M4 4l16 16" />
    {/if}
  </svg>
{/snippet}

<div class="home-settings-header">
  <p class="settings-note">{local('Choose which Home modules appear and their order.', '选择主页显示哪些模块与排序。')}</p>
  <div class="home-header-actions">
    <button class="home-icon-btn" type="button" disabled={saving || !moduleOrderCustomized}
      aria-label={local('Reset order', '重置排序')} title={local('Reset order', '重置排序')}
      onclick={resetModuleOrder}>↺</button>
    <button class="home-icon-btn" type="button" disabled={saving || hiddenAvailableCount === 0}
      aria-label={local('Show all', '全部显示')} title={local('Show all', '全部显示')}
      onclick={showAllModules}>
      {@render eyeIcon(false)}
    </button>
  </div>
</div>

<div class="home-pref-list">
  {#each availableModules as mod, index (mod)}
    {@const info = moduleMeta[mod]}
    {@const isHidden = preferences.home.hidden.includes(mod)}
    {@const expanded = expandedModule === mod}
    {@const subId = 'home-sub-' + mod}
    {@const hideDisabled = saving || (!isHidden && visibleCount <= 1)}
    <div class="home-pref-item">
      <div class="home-pref-row" class:is-hidden={isHidden}>
        <span class="home-pref-name">
          <span class="icon" style:--icon={'url(' + info.icon + ')'} aria-hidden="true"></span>
          <span class="ellipsis">{info.label}</span>
        </span>
        <div class="home-pref-actions">
          <button class="home-icon-btn home-sub-toggle" type="button"
            aria-expanded={expanded} aria-controls={subId}
            aria-label={local('Configure ' + info.label, '设置 ' + info.label)}
            title={local('Configure ' + info.label, '设置 ' + info.label)}
            onclick={() => { expandedModule = expanded ? null : mod; }}>
            <span class="chevron" aria-hidden="true"></span>
          </button>
          <button class="home-icon-btn home-visibility-btn" class:is-hidden={isHidden} type="button"
            disabled={hideDisabled} aria-pressed={!isHidden}
            aria-label={isHidden ? local('Show ' + info.label, '在主页显示 ' + info.label) : local('Hide ' + info.label, '从主页隐藏 ' + info.label)}
            title={!isHidden && visibleCount <= 1 ? local('Keep at least one Home module visible', '至少保留一个主页模块可见')
              : isHidden ? local('Show on Home', '在主页显示') : local('Hide from Home', '从主页隐藏')}
            onclick={() => toggleModuleVisibility(mod)}>
            {@render eyeIcon(isHidden)}
          </button>
          <button class="home-icon-btn" type="button" disabled={saving || index === 0}
            aria-label={local('Move ' + info.label + ' up', '上移 ' + info.label)}
            title={local('Move up', '上移')}
            onclick={() => moveModule(mod, -1)}>↑</button>
          <button class="home-icon-btn" type="button" disabled={saving || index === availableModules.length - 1}
            aria-label={local('Move ' + info.label + ' down', '下移 ' + info.label)}
            title={local('Move down', '下移')}
            onclick={() => moveModule(mod, 1)}>↓</button>
        </div>
      </div>

      {#if expanded}
        <div class="home-pref-sub" id={subId}>
          {#if mod === 'tools' || mod === 'models' || mod === 'sessions' || mod === 'devices'}
            {@const countKey = mod}
            {@const count = draftCounts[countKey] ?? preferences.home.counts[countKey]}
            <div class="home-count-field">
              <div class="home-count-head">
                <label for={'home-count-' + countKey}>{local('Items shown', '显示条数')}</label>
                <b>{local(`${count}`, `${count} 条`)}</b>
              </div>
              <input class="settings-range" id={'home-count-' + countKey} type="range"
                min={minHomeItemCount} max={maxHomeItemCount} step="1"
                value={count} disabled={saving} aria-describedby={'home-count-note-' + countKey}
                aria-valuetext={local(`${count} items`, `${count} 条`)}
                oninput={event => { draftCounts[countKey] = Number(event.currentTarget.value); }}
                onchange={event => {
                  const next = Number(event.currentTarget.value);
                  draftCounts[countKey] = undefined;
                  updateCount(countKey, next);
                }} />
              <p id={'home-count-note-' + countKey} class="settings-note">{countNotes[countKey]}</p>
            </div>
          {:else if mod === 'limits'}
            <div class="home-settings-header home-sub-header">
              <p class="settings-note">{local(
                'Choose which local quota providers appear on Home and their order. Remote device quotas are unaffected.',
                '选择主页显示的本机额度提供者与排序。远端设备额度不受此设置影响。'
              )}</p>
              <div class="home-header-actions">
                <button class="home-icon-btn" type="button" disabled={saving || !limitOrderCustomized}
                  aria-label={local('Reset provider order', '重置提供者排序')} title={local('Reset order', '重置排序')}
                  onclick={resetLimitOrder}>↺</button>
                <button class="home-icon-btn" type="button" disabled={saving || limitHiddenCount === 0}
                  aria-label={local('Show all providers', '显示全部提供者')} title={local('Show all', '全部显示')}
                  onclick={showAllLimitProviders}>
                  {@render eyeIcon(false)}
                </button>
              </div>
            </div>
            <div class="home-limit-list">
              {#each limitOrder as tool, providerIndex (tool)}
                {@const provider = toolInfo(tool)}
                {@const providerHidden = preferences.home.limits.hidden.includes(tool)}
                {@const providerEnabled = preferences.quotas.tools[tool]}
                <div class="home-pref-row home-limit-row" class:is-hidden={providerHidden} class:is-disabled={!providerEnabled}>
                  <span class="home-pref-name">
                    <span class="icon" style:--icon={'url(' + provider.icon + ')'} aria-hidden="true"></span>
                    <span class="ellipsis">{provider.name}</span>
                    {#if !providerEnabled}
                      <span class="settings-tool-tag disabled">{local('Disabled', '未启用')}</span>
                    {/if}
                  </span>
                  <div class="home-pref-actions">
                    <button class="home-icon-btn home-visibility-btn" class:is-hidden={providerHidden} type="button"
                      disabled={saving} aria-pressed={!providerHidden}
                      aria-label={providerHidden ? local('Show ' + provider.name, '显示 ' + provider.name) : local('Hide ' + provider.name, '隐藏 ' + provider.name)}
                      title={providerHidden ? local('Show on Home', '在主页显示') : local('Hide from Home', '从主页隐藏')}
                      onclick={() => toggleLimitProvider(tool)}>
                      {@render eyeIcon(providerHidden)}
                    </button>
                    <button class="home-icon-btn" type="button" disabled={saving || providerIndex === 0}
                      aria-label={local('Move ' + provider.name + ' up', '上移 ' + provider.name)}
                      title={local('Move up', '上移')}
                      onclick={() => moveLimitProvider(tool, -1)}>↑</button>
                    <button class="home-icon-btn" type="button" disabled={saving || providerIndex === limitOrder.length - 1}
                      aria-label={local('Move ' + provider.name + ' down', '下移 ' + provider.name)}
                      title={local('Move down', '下移')}
                      onclick={() => moveLimitProvider(tool, 1)}>↓</button>
                  </div>
                </div>
              {/each}
            </div>
          {:else if mod === 'activity'}
            {@const heatmap = preferences.home.activity.heatmap}
            {@const trend = preferences.home.activity.trend}
            <div class="home-activity-options">
              <label class="settings-sub-toggle">
                <span class="settings-sub-title">{local('Heatmap', '热力图')}</span>
                <input class="settings-check" type="checkbox" checked={heatmap}
                  disabled={saving || (heatmap && !trend)}
                  onchange={event => toggleActivityChart('heatmap', event.currentTarget.checked)} />
              </label>
              <label class="settings-sub-toggle">
                <span class="settings-sub-title">{local('Trend', '趋势图')}</span>
                <input class="settings-check" type="checkbox" checked={trend}
                  disabled={saving || (trend && !heatmap)}
                  onchange={event => toggleActivityChart('trend', event.currentTarget.checked)} />
              </label>
              <p class="settings-note">{local(
                'Keep at least one chart visible, or hide Activity above.',
                '至少保留一个图表；如需隐藏整个模块，请使用上方眼睛按钮。'
              )}</p>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
</div>
