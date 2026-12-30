import {execFileSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {writeFileSync} from 'node:fs';
import {
  capacity, decrypt, encode, encrypt, hash, identifier, Journal, publish,
  register, requireThat as check, validHash,
} from './register.mjs';

export const limit = 64 * 1024 * 1024;
const version = text => {
  check(typeof text === 'string' && /^(0|[1-9]\d{0,8})(\.(0|[1-9]\d{0,8})){2}$/.test(text), 'version');
  return text.split('.').map(Number);
};
function newer(current, next) {
  const b = version(next);
  if (!current) return true;
  const a = version(current);
  const i = a.findIndex((v, i) => v !== b[i]);
  return i >= 0 && b[i] > a[i];
}

function inspect(zip, pin) {
  check(Buffer.isBuffer(zip) && zip.length > 0 && zip.length <= limit, 'archive size');
  let report;
  try {
    report = JSON.parse(execFileSync('/review-mirror', [pin.publisher], {
      env:{}, input:zip, timeout:15000, maxBuffer:65536, stdio:['pipe','pipe','ignore'],
    }));
  } catch {
    throw Error('Core refused package');
  }
  check(report.id === pin.id && report.publisher === pin.publisher &&
    report.sha256 === hash(zip), 'wrong package');
  version(report.version);
  return report;
}

// Mirrors store opaque bytes. References in untrusted data never choose a
// network destination. Each reader supplies its own ordered list of sources.
export class Feed {
  constructor(file, {id, publisher, distributor, secret}, create = false) {
    check(typeof id === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/.test(id) &&
      typeof publisher === 'string' && /^ml-dsa-65:[a-f0-9]{64}$/.test(publisher) &&
      Buffer.isBuffer(secret) && secret.length === 32, 'feed pin');
    this.pin = Object.freeze({id, publisher});
    this.topic = ['module', id, publisher, identifier(distributor)];
    this.distributor = distributor;
    this.secret = Buffer.from(secret);
    this.journal = new Journal(file, hash(encode([...this.topic, hash(secret)])),
      create ? {revision:0, previous:null, version:null} : undefined);
  }
  slot(revision) { return register(this.distributor, this.topic, revision); }

  prepare(zip) {
    const report = inspect(zip, this.pin);
    const state = this.journal.read();
    check(newer(state.version, report.version), 'version rollback');
    const key = randomBytes(32);
    const blob = encrypt(key, encode(this.topic), zip);
    const manifest = [state.previous, report.version, report.sha256, zip.length, hash(blob), key.toString('hex')];
    return {revision:state.revision + 1, manifest, blob};
  }

  announce(candidate, privateKey, transport) {
    const {revision, manifest, blob} = candidate;
    this.validate(this.journal.read(), revision, manifest);
    const report = inspect(this.unpack(manifest, blob), this.pin);
    const slot = this.slot(revision);
    const bytes = slot.seal(privateKey, this.secret, encode(manifest));
    publish(this.journal, transport, slot, bytes, state =>
      this.advance(state, revision, manifest, report, hash(bytes)));
  }

  unpack(manifest, blob) {
    const [, , digest, size, address, key] = manifest;
    check(Buffer.isBuffer(blob) && blob.length === size + 28 && hash(blob) === address, 'mirror bytes');
    const zip = decrypt(Buffer.from(key, 'hex'), encode(this.topic), blob);
    check(hash(zip) === digest, 'archive digest');
    return zip;
  }

  validate(state, revision, manifest) {
    const [previous, next, digest, size, address, key] = manifest;
    check(!state.pending && revision === state.revision + 1 && previous === state.previous, 'release history');
    check(manifest.length === 6 && newer(state.version, next) && validHash(digest) &&
      validHash(address) && validHash(key) && Number.isSafeInteger(size) && size > 0 && size <= limit, 'manifest');
  }

  advance(state, revision, manifest, report, previous) {
    this.validate(state, revision, manifest);
    check(report.version === manifest[1] && report.sha256 === manifest[2], 'manifest/package mismatch');
    Object.assign(state, {revision, previous, version:report.version, report});
  }

  async receive(transport, mirrors) {
    const state = this.journal.read();
    const revision = state.revision + 1;
    const slot = this.slot(revision);
    const bytes = await transport.get(slot.params);
    const manifest = slot.json(this.secret, bytes);
    this.validate(state, revision, manifest);
    const {zip, report} = await this.retrieve(manifest, mirrors);
    this.journal.change(current => this.advance(current, revision, manifest, report, hash(bytes)));
    return {zip, review:{...report, revision, receipt:hash(bytes)}};
  }

  // Recover the exact previously verified release after losing the transient
  // ZIP. Never lower the floor or substitute a different signed revision.
  async resume(transport, mirrors) {
    const {revision, previous, pending} = this.journal.read();
    check(revision && !pending, 'nothing to resume');
    const slot = this.slot(revision);
    const bytes = await transport.get(slot.params);
    check(hash(bytes) === previous, 'different release');
    const {zip, report} = await this.retrieve(slot.json(this.secret, bytes), mirrors);
    check(this.journal.read().previous === previous, 'stale review');
    return {zip, review:{...report, revision, receipt:previous}};
  }

  async retrieve(manifest, mirrors) {
    check(mirrors.length > 0 && mirrors.length <= 4, 'mirror count');
    let zip;
    for (const mirror of mirrors) {
      try {
        zip = this.unpack(manifest, await mirror(manifest[4], manifest[3] + 28));
        break;
      } catch { /* Only read another independently configured copy. */ }
    }
    check(zip, 'no verified mirror');
    return {zip, report:inspect(zip, this.pin)};
  }

  // Approve only an exclusive write to a fresh quarantine path. Installation
  // and permanent publisher trust are separate decisions outside this lab.
  exportReviewed(zip, receipt, file) {
    this.journal.change(state => {
      check(!state.pending && validHash(receipt) && receipt === state.previous &&
        state.report.sha256 === hash(zip), 'stale review');
      const report = inspect(zip, this.pin);
      check(report.version === state.version, 'wrong release');
      writeFileSync(file, zip, {flag:'wx', mode:0o600});
    });
  }
}

// A small-object mirror on another Freenet node. The operator needs no feed
// secret. Use a fresh mirror key per copy; larger archives use external stores.
const maxParts = 16;
const partKey = address => Buffer.from(address, 'hex');
export function seedMirror(node, keys, blob) {
  check(blob.length > 0 && blob.length <= maxParts * capacity, 'mirror limit');
  const address = hash(blob);
  for (let i = 0; i * capacity < blob.length; ++i) {
    const slot = register(keys.publicKey, ['mirror', address], i + 1);
    const data = blob.subarray(i * capacity, (i + 1) * capacity);
    node.put(slot.params, slot.seal(keys.privateKey, partKey(address), data));
  }
}

export function readMirror(node, publicKey) {
  return async (address, size) => {
    check(validHash(address) && Number.isSafeInteger(size) && size > 0 && size <= maxParts * capacity, 'mirror limit');
    const parts = [];
    for (let i = 0; i * capacity < size; ++i) {
      const slot = register(publicKey, ['mirror', address], i + 1);
      const data = slot.open(partKey(address), await node.get(slot.params));
      check(data.length === Math.min(capacity, size - i * capacity), 'part length');
      parts.push(data);
    }
    const blob = Buffer.concat(parts);
    check(hash(blob) === address, 'mirror digest');
    return blob;
  };
}
