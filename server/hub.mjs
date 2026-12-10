import { createServer } from 'node:http';
import { createHash, randomUUID, timingSafeEqual } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { mkdirSync } from 'node:fs';
import { dirname } from 'node:path';
import { deviceId, stripTitles, validSnapshot } from './wire.mjs';

const MAX_BODY = 2 * 1024 * 1024;
const PREFIX = '/api/v1';

function fault(status, code)
{
    return Object.assign(new Error(code), { status });
}

async function readJson(req)
{
    if (Number(req.headers['content-length']) > MAX_BODY)
    {
        req.resume();
        throw fault(413, 'snapshot_too_large');
    }
    const chunks = [];
    let size = 0;
    for await (const chunk of req.iterator({ destroyOnReturn: false }))
    {
        size += chunk.length;
        if (size > MAX_BODY)
        {
            req.resume();
            throw fault(413, 'snapshot_too_large');
        }
        chunks.push(chunk);
    }
    try { return JSON.parse(Buffer.concat(chunks).toString('utf8')); }
    catch { throw fault(400, 'invalid_json'); }
}

function json(res, status, value)
{
    res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store' });
    res.end(JSON.stringify(value));
}

const hash = (value) => createHash('sha256').update(value).digest();

export function createHub({ secret, file, titlesAllowed = false, now = Date.now })
{
    if (typeof secret !== 'string' || !/^[\x21-\x7e]{16,256}$/.test(secret))
    {
        throw new Error('Set TOKEN_MONITOR_LITE_HUB_SECRET to a shared key of at least 16 printable ASCII characters.');
    }
    const secretHash = hash('Bearer ' + secret);
    if (file !== ':memory:') mkdirSync(dirname(file), { recursive: true, mode: 0o700 });
    const db = new DatabaseSync(file);
    db.exec([
        'PRAGMA journal_mode = WAL;',
        'PRAGMA synchronous = FULL;',
        'CREATE TABLE IF NOT EXISTS hub (slot INTEGER PRIMARY KEY CHECK (slot = 1), id TEXT NOT NULL, revision INTEGER NOT NULL);',
        'CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, body TEXT NOT NULL, lastSeen INTEGER NOT NULL, lastUpload INTEGER NOT NULL);',
        'CREATE TABLE IF NOT EXISTS titleGrants (id TEXT PRIMARY KEY, grant TEXT NOT NULL);'
    ].join('\n'));
    db.prepare('INSERT OR IGNORE INTO hub VALUES (1, ?, 0)').run(randomUUID());
    const hub = db.prepare('SELECT id, revision FROM hub WHERE slot = 1');
    const hubId = hub.get().id;
    const bump = db.prepare('UPDATE hub SET revision = revision + 1 WHERE slot = 1');
    const find = db.prepare('SELECT body, lastSeen, lastUpload FROM devices WHERE id = ?');
    const all = db.prepare('SELECT body, lastSeen, lastUpload FROM devices ORDER BY id');
    const presence = db.prepare('SELECT id AS deviceId, lastSeen FROM devices ORDER BY id');
    const put = db.prepare('INSERT OR REPLACE INTO devices VALUES (?, ?, ?, ?)');
    const touch = db.prepare('UPDATE devices SET lastSeen = ? WHERE id = ?');
    const deleteDevice = db.prepare('DELETE FROM devices WHERE id = ?');
    const grant = db.prepare('SELECT grant FROM titleGrants WHERE id = ?');
    const putGrant = db.prepare('INSERT OR REPLACE INTO titleGrants VALUES (?, ?)');
    const deleteGrant = db.prepare('DELETE FROM titleGrants WHERE id = ?');
    const streams = new Set();

    function transaction(action)
    {
        db.exec('BEGIN IMMEDIATE');
        try
        {
            action();
            bump.run();
            db.exec('COMMIT');
        }
        catch (error)
        {
            db.exec('ROLLBACK');
            throw error;
        }
    }

    function scrub(row)
    {
        const snapshot = JSON.parse(row.body);
        stripTitles(snapshot);
        snapshot.titleGrant = null;
        put.run(snapshot.deviceId, JSON.stringify(snapshot), row.lastSeen, row.lastUpload);
    }

    // Persist the revocation before any reader can see data from a previous run.
    if (!titlesAllowed && db.prepare('SELECT 1 FROM titleGrants LIMIT 1').get())
    {
        transaction(() => {
            for (const row of all.all()) scrub(row);
            db.exec('DELETE FROM titleGrants');
        });
    }

    function revisionEvent(res)
    {
        if (!res.writableNeedDrain && !res.destroyed)
        {
            res.write('event: revision\ndata: ' + hub.get().revision + '\n\n');
        }
    }

    function broadcast()
    {
        for (const res of streams) revisionEvent(res);
    }

    function openStream(res)
    {
        res.writeHead(200, {
            'Content-Type': 'text/event-stream',
            'Cache-Control': 'no-store',
            'X-Accel-Buffering': 'no'
        });
        streams.add(res);
        res.on('drain', () => revisionEvent(res));
        res.once('close', () => streams.delete(res));
        revisionEvent(res);
    }

    const heartbeat = setInterval(() => {
        for (const res of streams)
        {
            if (!res.writableNeedDrain) res.write(': heartbeat\n\n');
        }
    }, 30_000).unref();

    function ingest(res, snapshot)
    {
        if (!validSnapshot(snapshot)) throw fault(400, 'invalid_snapshot');
        const prior = find.get(snapshot.deviceId);
        const acceptedTitleGrant = titlesAllowed ? grant.get(snapshot.deviceId)?.grant : undefined;
        if (!acceptedTitleGrant || snapshot.titleGrant !== acceptedTitleGrant) stripTitles(snapshot);
        // Consent tokens acknowledge a specific upload. They never leave the write API.
        snapshot.titleGrant = null;
        const body = JSON.stringify(snapshot);
        const seen = now();
        if (prior)
        {
            if (prior.body === body)
            {
                json(res, 200, { lastUpload: prior.lastUpload, revision: hub.get().revision });
                return;
            }
            if (JSON.parse(prior.body).sequence >= snapshot.sequence)
            {
                throw fault(409, 'stale_snapshot');
            }
        }
        transaction(() => put.run(snapshot.deviceId, body, seen, seen));
        broadcast();
        json(res, 200, { lastUpload: seen, revision: hub.get().revision });
    }

    function setConsent(res, id, body)
    {
        if (typeof body?.enabled !== 'boolean') throw fault(400, 'invalid_consent');
        if (body.enabled && !titlesAllowed) throw fault(403, 'titles_disabled');
        const next = body.enabled ? randomUUID() : null;
        transaction(() => {
            if (next) putGrant.run(id, next);
            else deleteGrant.run(id);
            const row = find.get(id);
            if (row) scrub(row);
        });
        broadcast();
        json(res, 200, { grant: next });
    }

    async function route(req, res)
    {
        const path = req.url?.split('?')[0];
        if (req.method === 'GET' && path === PREFIX + '/health')
        {
            json(res, 200, { ok: true, version: 1 });
            return;
        }
        if (!timingSafeEqual(secretHash, hash(req.headers.authorization ?? '')))
        {
            req.resume();
            json(res, 401, { error: 'unauthorized' });
            return;
        }
        if (req.method === 'GET' && path === PREFIX + '/status')
        {
            json(res, 200, { version: 1, hubId, titlesAllowed });
        }
        else if (req.method === 'GET' && path === PREFIX + '/stats')
        {
            json(res, 200, {
                hubId, revision: hub.get().revision, now: now(),
                devices: all.all().map(({ body, lastSeen, lastUpload }) => ({
                    snapshot: JSON.parse(body), lastSeen, lastUpload
                }))
            });
        }
        else if (req.method === 'GET' && path === PREFIX + '/stats/stream')
        {
            openStream(res);
        }
        else if (req.method === 'POST' && path === PREFIX + '/ingest')
        {
            ingest(res, await readJson(req));
        }
        else if (req.method === 'POST' && path === PREFIX + '/heartbeat')
        {
            const { deviceId: id } = await readJson(req) ?? {};
            if (!deviceId(id)) throw fault(400, 'invalid_device');
            const seen = now();
            const row = find.get(id);
            if (row)
            {
                const wasOffline = offline(row, seen);
                if (wasOffline)
                {
                    transaction(() => touch.run(seen, id));
                    broadcast();
                }
                else touch.run(seen, id);
            }
            json(res, 200, { now: seen, revision: hub.get().revision, presence: presence.all() });
        }
        else
        {
            const match = /^\/api\/v1\/devices\/([a-f0-9]{32})(\/title-consent)?$/.exec(path ?? '');
            if (match?.[2] && req.method === 'PUT')
            {
                setConsent(res, match[1], await readJson(req));
            }
            else if (match && !match[2] && req.method === 'DELETE')
            {
                const id = match[1];
                const row = find.get(id);
                if (row && !offline(row, now())) throw fault(409, 'device_online');
                transaction(() => {
                    deleteDevice.run(id);
                    deleteGrant.run(id);
                });
                broadcast();
                json(res, 200, { ok: true });
            }
            else json(res, 404, { error: 'not_found' });
        }
    }

    const server = createServer((req, res) => {
        route(req, res).catch((error) => {
            if (!error.status) console.error('Lite Hub request failed:', error.code ?? error.name);
            if (!res.headersSent && !res.destroyed)
            {
                json(res, error.status ?? 500, { error: error.status ? error.message : 'internal_error' });
            }
        });
    });

    return {
        server,
        async close()
        {
            clearInterval(heartbeat);
            for (const res of streams) res.end();
            await new Promise((resolve) => {
                server.close(resolve);
                server.closeAllConnections();
            });
            db.close();
        }
    };
}

function offline(row, now)
{
    return now - row.lastSeen > Math.max(600_000, JSON.parse(row.body).intervalMs * 2);
}
