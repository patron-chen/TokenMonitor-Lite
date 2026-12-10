import { resolve } from 'node:path';
import { createHub } from './hub.mjs';

const port = Number(process.env.TOKEN_MONITOR_LITE_HUB_PORT ?? 17321);
if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('Invalid Lite Hub port.');

const hub = createHub({
    secret: process.env.TOKEN_MONITOR_LITE_HUB_SECRET,
    file: resolve(process.env.TOKEN_MONITOR_LITE_HUB_DB ?? 'data/lite-hub.sqlite'),
    titlesAllowed: process.env.TOKEN_MONITOR_LITE_HUB_ALLOW_TITLES === '1'
});

hub.server.once('error', async (error) => {
    console.error('Lite Hub could not listen:', error.code);
    await hub.close();
    process.exitCode = 1;
});

hub.server.listen(port, '127.0.0.1', () => console.log('Lite Hub listening on 127.0.0.1:' + port));

let closing = false;
for (const signal of ['SIGINT', 'SIGTERM'])
{
    process.on(signal, async () => {
        if (closing) return;
        closing = true;
        await hub.close();
    });
}
