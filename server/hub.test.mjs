import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmdirSync, unlinkSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { createHub } from './hub.mjs';

const KEY = 'integration-test-only-key';
const A = 'a'.repeat(32);
const B = 'b'.repeat(32);
const DATE = '2026-12-09';

function record(deviceId, sequence = 1, titleGrant = null, number = 10)
{
    const usage = {
        counts: { input: number, output: null, cacheRead: null, cacheWrite: null, reasoning: null },
        tokens: number, costUsd: null, missingPrice: true
    };
    const rows = [{ tool: 'codex', model: 'sample-model', usage }];
    return {
        deviceId, sequence, name: 'Device ' + deviceId[0], intervalMs: 0, titleGrant, quotas: [],
        usage: {
            observedAt: Date.parse(DATE), zone: 'UTC', day: DATE, days: [{ date: DATE, rows }], total: rows,
            activity: [], monthSessions: { rows: [], omitted: 0 },
            todaySessions: {
                rows: [{
                    id: 'a'.repeat(64), tool: 'codex', title: 'Private test title', models: ['sample-model'],
                    lastUsedAt: null, usage, calls: 1, tokensPerSecond: null
                }],
                omitted: 0
            }
        }
    };
}

async function serve(options)
{
    const hub = createHub({ secret: KEY, file: ':memory:', ...options });
    await new Promise((resolve, reject) => {
        hub.server.once('error', reject);
        hub.server.listen(0, '127.0.0.1', resolve);
    });
    const root = 'http://127.0.0.1:' + hub.server.address().port + '/api/v1';
    function request(path, { method = 'GET', body, key = KEY, signal } = {})
    {
        return fetch(root + path, {
            method, signal,
            headers: {
                ...(key && { Authorization: 'Bearer ' + key }),
                ...(body !== undefined && { 'Content-Type': 'application/json' })
            },
            ...(body !== undefined && { body: JSON.stringify(body) })
        });
    }
    return {
        request, close: hub.close,
        ingest: (snapshot) => request('/ingest', { method: 'POST', body: snapshot }),
        stats: async () => (await request('/stats')).json()
    };
}

async function revisionReader(response)
{
    assert.equal(response.status, 200);
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let queued = '';
    return {
        async read()
        {
            for (;;)
            {
                const end = queued.indexOf('\n\n');
                if (end >= 0)
                {
                    const frame = queued.slice(0, end);
                    queued = queued.slice(end + 2);
                    const revision = /^data: (\d+)$/m.exec(frame)?.[1];
                    if (revision !== undefined) return Number(revision);
                }
                else
                {
                    const data = await reader.read();
                    assert.equal(data.done, false);
                    queued += decoder.decode(data.value, { stream: true });
                }
            }
        },
        cancel: () => reader.cancel()
    };
}

test('private two-device uploads replace snapshots and notify subscribers', { timeout: 8_000 }, async (t) => {
    let now = Date.parse(DATE);
    const hub = await serve({ now: () => now });
    t.after(hub.close);
    assert.equal((await hub.request('/health', { key: null })).status, 200);
    for (const path of ['/status', '/stats', '/stats/stream', '/ingest', '/devices/' + A])
    {
        const response = await hub.request(path, { key: 'wrong-key', method: path === '/ingest' ? 'POST' : 'GET' });
        assert.equal(response.status, 401);
    }
    const stream = await revisionReader(await hub.request('/stats/stream', { signal: AbortSignal.timeout(5_000) }));
    assert.equal(await stream.read(), 0);
    const a = await (await hub.ingest(record(A))).json();
    assert.equal(a.revision, 1);
    assert.equal(await stream.read(), 1);
    assert.equal((await hub.ingest(record(B))).status, 200);
    assert.equal(await stream.read(), 2);
    assert.equal((await hub.ingest(record(A))).status, 200);
    assert.equal((await hub.stats()).revision, 2);
    assert.equal((await hub.ingest(record(A, 2, null, 20))).status, 200);
    assert.equal(await stream.read(), 3);
    assert.equal((await hub.ingest(record(A, 1, null, 40))).status, 409);
    assert.deepEqual((await hub.stats()).devices.map(({ snapshot }) => snapshot.usage.total[0].usage.tokens), [20, 10]);
    assert.equal((await hub.request('/devices/' + A, { method: 'DELETE' })).status, 409);
    now += 601_000;
    assert.equal((await hub.request('/devices/' + A, { method: 'DELETE' })).status, 200);
    assert.equal(await stream.read(), 4);
    assert.deepEqual((await hub.stats()).devices.map(({ snapshot }) => snapshot.deviceId), [B]);
    await stream.cancel();
});

test('a title requires current consent and can be revoked without replacing statistics', async (t) => {
    const hub = await serve({ titlesAllowed: true });
    t.after(hub.close);
    const path = '/devices/' + A + '/title-consent';
    const title = async () => (await hub.stats()).devices[0].snapshot.usage.todaySessions.rows[0].title;
    assert.equal((await hub.ingest(record(A))).status, 200);
    assert.equal(await title(), null);
    const permit = await (await hub.request(path, { method: 'PUT', body: { enabled: true } })).json();
    assert.equal((await hub.ingest(record(A, 2, permit.grant))).status, 200);
    assert.equal(await title(), 'Private test title');
    assert.equal((await hub.stats()).devices[0].snapshot.titleGrant, null);
    assert.equal((await hub.request(path, { method: 'PUT', body: { enabled: false } })).status, 200);
    assert.equal(await title(), null);
    assert.equal((await hub.ingest(record(A, 3, permit.grant))).status, 200);
    assert.equal(await title(), null);
    assert.equal((await hub.stats()).devices[0].snapshot.usage.total[0].usage.tokens, 10);
});

test('restart preserves usage, revokes Hub-wide titles, and rejects invalid writes', async () => {
    mkdirSync('tmp', { recursive: true });
    const dir = mkdtempSync(join('tmp', 'hub-test-'));
    const file = join(dir, 'test.sqlite');
    let hub;
    try
    {
        hub = await serve({ file, titlesAllowed: true });
        const { grant } = await (await hub.request('/devices/' + A + '/title-consent', { method: 'PUT', body: { enabled: true } })).json();
        assert.equal((await hub.ingest(record(A, 1, grant))).status, 200);
        const before = await hub.stats();
        await hub.close();
        hub = await serve({ file, titlesAllowed: false });
        const after = await hub.stats();
        assert.equal(before.hubId, after.hubId);
        assert.equal(after.devices[0].snapshot.usage.todaySessions.rows[0].title, null);
        assert.equal((await hub.request('/devices/' + A + '/title-consent', { method: 'PUT', body: { enabled: true } })).status, 403);
        assert.equal((await hub.ingest({ ...record(A, 2), prompt: 'unexpected data' })).status, 400);
        assert.equal((await hub.ingest({ tooLarge: 'x'.repeat(2 * 1024 * 1024) })).status, 413);
        assert.deepEqual(await hub.stats().then(({ devices }) => devices), after.devices);
    }
    finally
    {
        if (hub) await hub.close();
        unlinkSync(file);
        rmdirSync(dir);
    }
});
