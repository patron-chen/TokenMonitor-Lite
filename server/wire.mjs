const tools = new Set(['codex', 'antigravity', 'dsh']);
const intervals = new Set([0, 600_000, 1_200_000, 1_800_000]);
const counts = ['input', 'output', 'cacheRead', 'cacheWrite', 'reasoning'];

const integer = (value) => Number.isSafeInteger(value) && value >= 0;
const stamp = (value) => integer(value) && value <= 8.64e15;
const positive = (value) => Number.isFinite(value) && value >= 0;
const nullable = (check, value) => value === null || check(value);
const label = (value, max) => typeof value === 'string' && value.length > 0 && [...value].length <= max;
const array = (value, max, check) => Array.isArray(value) && value.length <= max && value.every(check);

function fields(value, names)
{
    return value && typeof value === 'object' && !Array.isArray(value)
        && Object.keys(value).length === names.length && names.every((key) => Object.hasOwn(value, key));
}

export function deviceId(value)
{
    return typeof value === 'string' && /^[a-f0-9]{32}$/.test(value);
}

function day(value)
{
    return typeof value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(value)
        && Number.isFinite(Date.parse(value)) && new Date(value).toISOString().slice(0, 10) === value;
}

function zone(value)
{
    if (!label(value, 64)) return false;
    try
    {
        new Intl.DateTimeFormat('en', { timeZone: value });
        return true;
    }
    catch { return false; }
}

function usage(value)
{
    return fields(value, ['counts', 'tokens', 'costUsd', 'missingPrice'])
        && fields(value.counts, counts)
        && Object.values(value.counts).every((item) => nullable(integer, item))
        && integer(value.tokens) && value.tokens === Object.values(value.counts).reduce((sum, item) => sum + (item ?? 0), 0)
        && nullable(positive, value.costUsd) && typeof value.missingPrice === 'boolean';
}

function models(value)
{
    return array(value, 4_096, (row) => fields(row, ['tool', 'model', 'usage'])
        && tools.has(row.tool) && label(row.model, 160) && usage(row.usage));
}

function sessions(value)
{
    return fields(value, ['rows', 'omitted']) && integer(value.omitted)
        && array(value.rows, 200, (row) => fields(row, ['id', 'tool', 'title', 'models', 'lastUsedAt', 'usage', 'calls', 'tokensPerSecond'])
            && typeof row.id === 'string' && /^[a-f0-9]{64}$/.test(row.id) && tools.has(row.tool)
            && nullable((title) => label(title, 160), row.title)
            && array(row.models, 16, (name) => label(name, 160)) && nullable(stamp, row.lastUsedAt) && usage(row.usage)
            && nullable(integer, row.calls) && nullable(positive, row.tokensPerSecond));
}

function scan(value)
{
    return fields(value, ['observedAt', 'zone', 'day', 'days', 'total', 'activity', 'todaySessions', 'monthSessions'])
        && stamp(value.observedAt) && zone(value.zone) && day(value.day)
        && array(value.days, 31, (row) => fields(row, ['date', 'rows']) && day(row.date)
            && row.date <= value.day && models(row.rows))
        && new Set(value.days.map((row) => row.date)).size === value.days.length
        && models(value.total) && nullable((rows) => array(rows, 230, (row) => fields(row, ['date', 'tokens'])
            && day(row.date) && row.date < value.day && integer(row.tokens)), value.activity)
        && sessions(value.todaySessions) && sessions(value.monthSessions);
}

function quota(value)
{
    return fields(value, ['tool', 'account', 'plan', 'observedAt', 'windows', 'balances', 'bankedReset'])
        && tools.has(value.tool) && nullable((key) => typeof key === 'string' && /^[a-f0-9]{64}$/.test(key), value.account)
        && nullable((name) => label(name, 160), value.plan) && stamp(value.observedAt)
        && array(value.windows, 128, (row) => fields(row, ['group', 'minutes', 'remaining', 'resetsAt'])
            && (row.group === '' || label(row.group, 160)) && nullable(integer, row.minutes) && positive(row.remaining) && row.remaining <= 100
            && nullable(stamp, row.resetsAt))
        && array(value.balances, 32, (row) => fields(row, ['currency', 'amount'])
            && label(row.currency, 12) && Number.isFinite(row.amount))
        && nullable((bank) => fields(bank, ['availableCount', 'expirations']) && integer(bank.availableCount)
            && array(bank.expirations, 512, stamp), value.bankedReset);
}

export function validSnapshot(value)
{
    return fields(value, ['deviceId', 'name', 'intervalMs', 'sequence', 'usage', 'quotas', 'titleGrant'])
        && deviceId(value.deviceId) && label(value.name, 120) && intervals.has(value.intervalMs) && integer(value.sequence)
        && nullable(scan, value.usage) && array(value.quotas, 3, quota)
        && nullable((grant) => typeof grant === 'string' && /^[a-f0-9-]{36}$/.test(grant), value.titleGrant);
}

export function stripTitles(snapshot)
{
    if (!snapshot.usage) return;
    for (const key of ['todaySessions', 'monthSessions'])
    {
        for (const row of snapshot.usage[key].rows) row.title = null;
    }
}
