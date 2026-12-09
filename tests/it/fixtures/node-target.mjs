import { readFile } from 'node:fs/promises';
import net from 'node:net';
import { pathToFileURL } from 'node:url';

const listen = net.Server.prototype.listen;
net.Server.prototype.listen = function (port, host, ...rest) {
  if (host === undefined) return listen.call(this, port, '127.0.0.1', ...rest);
  if (typeof host === 'function') return listen.call(this, port, '127.0.0.1', host, ...rest);
  return listen.call(this, port, host, ...rest);
};

const root = process.env.STREMIO_LOCAL_DEBRID_SRC;
if (!root) throw new Error('STREMIO_LOCAL_DEBRID_SRC is not set');
const configPath = process.env.STREMIO_LOCAL_DEBRID_CONFIG;
if (!configPath) throw new Error('STREMIO_LOCAL_DEBRID_CONFIG is not set');

const { createService } = await import(pathToFileURL(`${root}/server.mjs`).href);
const { default: WebTorrent } = await import(pathToFileURL(`${root}/node_modules/webtorrent/index.js`).href);
const config = JSON.parse(await readFile(configPath, 'utf8'));

const client = new WebTorrent({
  dht: false,
  lsd: false,
  tracker: false,
  natUpnp: false,
  natPmp: false,
  utp: false,
  utPex: false,
});
if (client.dht !== false || client.tracker !== false || client.lsd !== false) {
  throw new Error('the WebTorrent client is not network-isolated');
}

const service = await createService(config, { client });

for (const signal of ['SIGINT', 'SIGTERM']) {
  process.once(signal, () => {
    void service.close().then(() => process.exit(0), () => process.exit(1));
  });
}
process.on('uncaughtException', error => {
  console.error(error);
  process.exit(1);
});
process.on('unhandledRejection', error => {
  console.error(error);
  process.exit(1);
});
