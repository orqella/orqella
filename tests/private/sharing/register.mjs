// Lab only: the existing OQR2 contract, with independent addresses for each
// revision. No private-route keys, profiles, fallback transport or retries.
import {createCipheriv, createDecipheriv, createHash, randomBytes, sign, verify} from 'node:crypto';
import {execFileSync, spawn} from 'node:child_process';
import {closeSync, lstatSync, openSync} from 'node:fs';
import {DatabaseSync} from 'node:sqlite';

const domain = Buffer.from('orqella/register/2\0');
const prefix = domain.length + 8 + 32;
const signature = 3309;
export const capacity = 16384 - prefix - 28 - signature;
export const hash = data => createHash('sha256').update(data).digest('hex');
export const encode = data => Buffer.from(JSON.stringify(data));
export const identifier = key => hash(key.export({format:'raw-public'}));
export const validHash = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);

export function requireThat(ok, reason) {
  if (!ok) throw Error(reason);
}

export function encrypt(secret, aad, bytes) {
  const nonce = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', secret, nonce);
  cipher.setAAD(aad);
  return Buffer.concat([nonce, cipher.update(bytes), cipher.final(), cipher.getAuthTag()]);
}

export function decrypt(secret, aad, bytes) {
  requireThat(bytes.length >= 28, 'short ciphertext');
  const cipher = createDecipheriv('aes-256-gcm', secret, bytes.subarray(0, 12));
  cipher.setAAD(aad);
  cipher.setAuthTag(bytes.subarray(-16));
  return Buffer.concat([cipher.update(bytes.subarray(12, -16)), cipher.final()]);
}

export function register(publicKey, topic, revision) {
  requireThat(publicKey.type === 'public' && publicKey.asymmetricKeyType === 'ml-dsa-65', 'author');
  requireThat(Number.isSafeInteger(revision) && revision > 0, 'revision');
  const raw = publicKey.export({format:'raw-public'});
  const selector = Buffer.from(hash(encode(['orqella/sharing/1', identifier(publicKey), topic, revision])), 'hex');
  const params = Buffer.concat([raw, selector]);
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(revision));
  const aad = Buffer.concat([domain, counter, selector]);
  return {
    params,
    seal(privateKey, secret, bytes) {
      requireThat(bytes.length <= capacity, 'record limit');
      const body = Buffer.concat([aad, encrypt(secret, aad, bytes)]);
      const proof = sign(null, body, privateKey);
      requireThat(verify(null, body, publicKey, proof), 'wrong signing key');
      return Buffer.concat([body, proof]);
    },
    open(secret, record) {
      requireThat(Buffer.isBuffer(record) && record.length >= prefix + 28 + signature &&
        record.length <= 16384 && record.subarray(0, prefix).equals(aad), 'record address');
      const body = record.subarray(0, -signature);
      requireThat(verify(null, body, publicKey, record.subarray(-signature)), 'record signature');
      return decrypt(secret, aad, body.subarray(prefix));
    },
    json(secret, record) {
      const bytes = this.open(secret, record);
      const value = JSON.parse(bytes);
      requireThat(Array.isArray(value) && encode(value).equals(bytes), 'noncanonical payload');
      return value;
    },
  };
}

// One state file per local participant and feed/room. Creating a file is a
// separate enrollment action. A missing file on reopen must never reset a floor.
export class Journal {
  #db;
  constructor(file, scope, initial) {
    if (initial !== undefined) closeSync(openSync(file, 'wx', 0o600));
    const stat = lstatSync(file);
    requireThat(stat.isFile() && stat.uid === process.getuid() && !(stat.mode & 0o077), 'private file');
    const db = this.#db = new DatabaseSync(file);
    try {
      db.exec('PRAGMA synchronous=FULL');
      if (initial !== undefined) {
        db.exec('CREATE TABLE journal(scope TEXT PRIMARY KEY, body TEXT NOT NULL) STRICT');
        db.prepare('INSERT INTO journal VALUES (?,?)').run(scope, JSON.stringify(initial));
      }
      this.scope = scope;
      this.read();
    } catch (e) {
      db.close();
      throw e;
    }
  }
  read() {
    const row = this.#db.prepare('SELECT body FROM journal WHERE scope=?').get(this.scope);
    requireThat(row, 'wrong enrollment');
    return JSON.parse(row.body);
  }
  change(fn) {
    this.#db.exec('BEGIN IMMEDIATE');
    try {
      const state = this.read();
      const result = fn(state);
      requireThat(!result?.then, 'asynchronous transaction');
      this.#db.prepare('UPDATE journal SET body=? WHERE scope=?').run(JSON.stringify(state), this.scope);
      this.#db.exec('COMMIT');
      return result;
    } catch (e) {
      this.#db.exec('ROLLBACK');
      throw e;
    }
  }
  close() { this.#db.close(); }
}

// Store the exact write reservation before crossing the helper boundary.
// An interrupted PUT can only be settled by reading back that same record.
export function publish(journal, transport, slot, bytes, apply) {
  journal.change(state => {
    requireThat(!state.pending, 'unconfirmed publication');
    apply(state);
    state.pending = [slot.params.toString('hex'), hash(bytes)];
  });
  // The helper's PUT is synchronous. Refuse to settle an async adapter
  // before it has actually produced a positive acknowledgement.
  requireThat(transport.put(slot.params, bytes) === undefined, 'unconfirmed PUT');
  settle(journal, bytes);
}

function settle(journal, bytes) {
  journal.change(state => {
    requireThat(state.pending?.[1] === hash(bytes), 'different publication');
    delete state.pending;
  });
}

export async function reconcile(journal, transport) {
  const {pending} = journal.read();
  requireThat(pending, 'no pending publication');
  settle(journal, await transport.get(Buffer.from(pending[0], 'hex')));
}

export function localNode(port) {
  requireThat([7510, 7511, 7512, 7513].includes(port), 'lab port');
  const command = '/orqella-freenet';
  const header = Buffer.alloc(6);
  header.write('OQR2');
  header.writeUInt16BE(port, 4);
  return {
    put(params, record) {
      const ack = execFileSync(command, [], {
        input: Buffer.concat([header, params, record]), env:{}, timeout:16000,
        maxBuffer:1024, stdio:['pipe', 'pipe', 'ignore'],
      });
      requireThat(ack.equals(Buffer.alloc(2)), 'unconfirmed PUT');
    },
    async get(params) {
      const child = spawn(command, [], {env:{}, timeout:12000, stdio:['pipe','pipe','ignore']});
      child.on('error', () => child.stdout.destroy(Error('helper unavailable')));
      child.stdin.on('error', () => child.kill());
      child.stdin.end(Buffer.concat([header, params]));
      let buf = Buffer.alloc(0);
      try {
        for await (const part of child.stdout) {
          buf = Buffer.concat([buf, part]);
          if (buf.length < 2) continue;
          const size = buf.readUInt16BE();
          requireThat(size > 0 && size <= 16384, 'missing record');
          if (buf.length >= size + 2) return buf.subarray(2, size + 2);
        }
        throw Error('no record');
      } finally { child.kill(); }
    },
  };
}
