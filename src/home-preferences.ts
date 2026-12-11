import {
  defaultHomeCounts, defaultHomeHidden, defaultHomeOrder, maxHomeItemCount, minHomeItemCount, toolIds
} from './api';
import type {
  HomeLimitsSettings, HomeModuleCounts, HomeModuleId, HomeSettings, Quotas, SyncDeviceUsage, ToolId
} from './api';

export function normalizeOrder<T extends string>(order: readonly T[] | undefined, defaults: readonly T[]): T[]
{
  const allowed = new Set(defaults);
  const seen = new Set<T>();
  const normalized: T[] = [];
  for (const item of order ?? [])
  {
    if (allowed.has(item) && !seen.has(item))
    {
      seen.add(item);
      normalized.push(item);
    }
  }
  for (const item of defaults)
  {
    if (!seen.has(item))
    {
      seen.add(item);
      normalized.push(item);
    }
  }
  return normalized;
}

export function normalizeHidden<T extends string>(hidden: readonly T[] | undefined, allowed: readonly T[]): T[]
{
  const allowedSet = new Set(allowed);
  const seen = new Set<T>();
  const normalized: T[] = [];
  for (const item of hidden ?? [])
  {
    if (allowedSet.has(item) && !seen.has(item))
    {
      seen.add(item);
      normalized.push(item);
    }
  }
  return normalized;
}

function clampCount(value: unknown, fallback: number): number
{
  const numeric = typeof value === 'number' ? Math.trunc(value) : NaN;
  return Number.isFinite(numeric) && numeric >= minHomeItemCount && numeric <= maxHomeItemCount ? numeric : fallback;
}

export function mergeHomeSettings(raw?: Partial<HomeSettings>): HomeSettings
{
  const order = normalizeOrder(raw?.order, defaultHomeOrder);
  const rawHidden = raw?.hidden ? normalizeHidden(raw.hidden, defaultHomeOrder) : [...defaultHomeHidden];
  const hidden = rawHidden.length >= defaultHomeOrder.length ? [...defaultHomeHidden] : rawHidden;
  const counts: HomeModuleCounts = {
    tools: clampCount(raw?.counts?.tools, defaultHomeCounts.tools),
    models: clampCount(raw?.counts?.models, defaultHomeCounts.models),
    sessions: clampCount(raw?.counts?.sessions, defaultHomeCounts.sessions),
    devices: clampCount(raw?.counts?.devices, defaultHomeCounts.devices)
  };
  const limits: HomeLimitsSettings = {
    order: normalizeOrder(raw?.limits?.order, toolIds),
    hidden: normalizeHidden(raw?.limits?.hidden, toolIds)
  };
  const heatmap = raw?.activity?.heatmap ?? true;
  const trend = raw?.activity?.trend ?? true;
  return {
    order,
    hidden,
    counts,
    limits,
    activity: heatmap || trend ? { heatmap, trend } : { heatmap: true, trend: true }
  };
}

export function availableHomeModules(order: readonly HomeModuleId[], syncActive: boolean): HomeModuleId[]
{
  const normalized = normalizeOrder(order, defaultHomeOrder);
  return syncActive ? normalized : normalized.filter(id => id !== 'devices');
}

export function visibleHomeModules(home: HomeSettings, syncActive: boolean): HomeModuleId[]
{
  const hidden = new Set(home.hidden);
  return availableHomeModules(home.order, syncActive).filter(id => !hidden.has(id));
}

// Swap within `visibleSubset` so inactive items (e.g. `devices` while sync is off) keep their slot in `fullOrder`.
export function moveInOrder<T extends string>(
  fullOrder: readonly T[],
  visibleSubset: readonly T[],
  id: T,
  direction: -1 | 1
): T[]
{
  const fromVisible = visibleSubset.indexOf(id);
  const toVisible = fromVisible + direction;
  if (fromVisible < 0 || toVisible < 0 || toVisible >= visibleSubset.length) return [...fullOrder];
  const target = visibleSubset[toVisible];
  const next = [...fullOrder];
  const fromFull = next.indexOf(id);
  const toFull = next.indexOf(target);
  if (fromFull < 0 || toFull < 0) return next;
  next[fromFull] = target;
  next[toFull] = id;
  return next;
}

export function hasCustomOrder<T extends string>(
  order: readonly T[],
  defaults: readonly T[],
  activeSubset?: readonly T[]
): boolean
{
  const active = activeSubset ? new Set(activeSubset) : null;
  const current = (active ? order.filter(id => active.has(id)) : order);
  const baseline = (active ? defaults.filter(id => active.has(id)) : defaults);
  return current.length !== baseline.length || current.some((id, index) => id !== baseline[index]);
}

export function filterAndOrderHomeQuotas(quotas: Quotas | null, limits: HomeLimitsSettings): Quotas | null
{
  if (!quotas) return null;
  const hidden = new Set<ToolId>(limits.hidden);
  const rank = new Map<ToolId, number>(normalizeOrder(limits.order, toolIds).map((tool, index) => [tool, index]));
  const tools = quotas.tools
    .filter(provider => !hidden.has(provider.tool))
    .slice()
    .sort((a, b) => (rank.get(a.tool) ?? 99) - (rank.get(b.tool) ?? 99));
  return { ...quotas, tools };
}

export function orderedHomeDevices(devices: readonly SyncDeviceUsage[], limit: number): SyncDeviceUsage[]
{
  return devices
    .map((device, index) => ({ device, index }))
    .sort((a, b) => (b.device.summary?.usage.tokens ?? -1) - (a.device.summary?.usage.tokens ?? -1)
      || Number(b.device.local) - Number(a.device.local)
      || Number(b.device.online) - Number(a.device.online)
      || a.index - b.index)
    .slice(0, Math.max(0, limit))
    .map(entry => entry.device);
}
