import {generateKeyPairSync} from 'node:crypto';
import {execFileSync, spawn} from 'node:child_process';
import {mkdirSync, writeFileSync} from 'node:fs';
import {setTimeout as delay} from 'node:timers/promises';
import {localNode, requireThat} from './register.mjs';

export function memory() {
  const records = new Map();
  return {
    get(params) {
      const bytes = records.get(params.toString('hex'));
      requireThat(bytes, 'missing');
      return Buffer.from(bytes);
    },
    put(params, bytes) {
      const address = params.toString('hex');
      requireThat(!records.has(address), 'duplicate dispatch');
      records.set(address, Buffer.from(bytes));
    },
  };
}

// Transport key format required by the isolated Freenet 1.0.0 node.
export async function network(run) {
  const {x, d} = generateKeyPairSync('x25519').privateKey.export({format:'jwk'});
  const hex = v => Buffer.from(v, 'base64url').toString('hex');
  writeFileSync('gateway.key', hex(d), {mode:0o600, flag:'wx'});
  const nodes = [];
  try {
    for (let i = 0; i < 4; ++i) {
      const home = `/tmp/n${i}`;
      for (const dir of ['data','logs','config']) mkdirSync(`${home}/${dir}`, {recursive:true});
      const ip = `10.20.0.${i+1}`, port = String(31000+i);
      nodes.push(spawn('/freenet', [
        'network', '--skip-load-from-network', '--disable-auto-update', '--telemetry-enabled=false',
        '--network-address', ip, '--network-port', port, '--public-network-address', ip,
        '--public-network-port', port, '--ws-api-address', '127.0.0.1', '--ws-api-port', String(7510+i),
        '--config-dir', home+'/config', '--data-dir', home+'/data', '--log-dir', home+'/logs',
        '--min-number-of-connections', i ? '1' : '3',
        ...(i ? ['--gateway',`10.20.0.1:31000,${hex(x)}`] : ['--is-gateway','--transport-keypair','/tmp/gateway.key']),
      ], {env:{HOME:home, TOKIO_WORKER_THREADS:'3', RUST_LOG:'error'}, stdio:'ignore'}));
      await delay(i ? 150 : 700);
    }
    await delay(2300);
    for (const port of [7511,7512,7513]) {
      execFileSync('/orqella-freenet', ['wait-peer', String(port)], {timeout:27000});
    }
    await run(...[7511,7512,7513].map(localNode));
    requireThat(nodes.every(n => n.exitCode === null && !n.signalCode), 'node exited');
  } finally {
    for (const node of nodes) node.kill();
  }
}
