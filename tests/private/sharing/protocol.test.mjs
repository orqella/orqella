import test from 'node:test';
import assert from 'node:assert/strict';
import {generateKeyPairSync, randomBytes} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {capacity, encode, hash, identifier, Journal, publish, reconcile, register} from './register.mjs';
import {Feed, limit, readMirror, seedMirror} from './distribution.mjs';
import {memory} from './network.mjs';
import {Room} from './room.mjs';

const pair = () => generateKeyPairSync('ml-dsa-65');
const secret = () => randomBytes(32);
function directory(t) {
  const root = mkdtempSync(join(tmpdir(), 'oq-share-'));
  t.after(() => rmSync(root, {recursive:true}));
  return name => join(root, name);
}

test('wire limits, identity, selector, signature, secret and revision', () => {
  const {publicKey, privateKey} = pair(), other = pair(), key = secret();
  const slot = register(publicKey, ['room'], 1);
  const bytes = randomBytes(capacity);
  const record = slot.seal(privateKey, key, bytes);
  assert.equal(record.length, 16384);
  assert(slot.open(key, record).equals(bytes));
  assert.throws(() => slot.seal(privateKey, key, randomBytes(capacity + 1)), /limit/);
  assert.throws(() => slot.seal(other.privateKey, key, bytes), /signing key/);
  assert.throws(() => slot.open(secret(), record));
  for (const wrong of [register(other.publicKey, ['room'], 1),
    register(publicKey, ['module'], 1), register(publicKey, ['room'], 2)]) {
    assert.throws(() => wrong.open(key, record), /address/);
  }
  for (const offset of [0, 22, 39, 72, 16000, 16383]) {
    const altered = Buffer.from(record);
    altered[offset] ^= 1;
    assert.throws(() => slot.open(key, altered), /address|signature/);
  }
  assert.throws(() => slot.json(key, slot.seal(privateKey, key, Buffer.from('[ 1 ]'))), /canonical/);
});

test('abrupt exit inside PUT leaves a durable write barrier across processes', async t => {
  const file = directory(t)('state');
  const lib = new URL('./register.mjs', import.meta.url);
  execFileSync(process.execPath, ['--input-type=module', '-e', `
    import {Journal, publish} from '${lib}';
    const db = new Journal(process.argv[1], 'fixture', {floor:0});
    publish(db, {put(){process.exit(0)}}, {params:Buffer.from('address')},
      Buffer.from('record'), state => state.floor++);
    process.exit(1);
  `, file]);
  assert.throws(() => new Journal(file, 'other'), /enrollment/);
  assert.throws(() => new Journal(file, 'fixture', {}), /EEXIST/);
  assert.throws(() => new Journal(file+'-missing', 'fixture'), /ENOENT/);
  const db = new Journal(file, 'fixture');
  assert.equal(db.read().floor, 1);
  assert.throws(() => publish(db, {}, {}, null, () => {}), /unconfirmed/);
  await assert.rejects(reconcile(db, {get:() => Buffer.from('other')}), /different/);
  await reconcile(db, {get:params => {
    assert.equal(params.toString(), 'address');
    return Buffer.from('record');
  }});
  assert.deepEqual(db.read(), {floor:1});
  db.close();
});

test('mirror keys cannot cross copies or select arbitrary sizes', async () => {
  const node = memory(), keys = pair(), blob = randomBytes(capacity + 3);
  seedMirror(node, keys, blob);
  const read = readMirror(node, keys.publicKey);
  assert((await read(hash(blob), blob.length)).equals(blob));
  await assert.rejects(read(hash(blob), blob.length + 1), /length/);
  await assert.rejects(read(hash(blob), limit), /limit/);
  await assert.rejects(readMirror(node, pair().publicKey)(hash(blob), blob.length), /missing/);
  // Even a correctly signed part must reconstruct the requested object.
  const address = hash(blob);
  const slot = register(keys.publicKey, ['mirror', address], 1);
  const other = slot.seal(keys.privateKey, Buffer.from(address, 'hex'), randomBytes(3));
  const changed = readMirror({get:() => other}, keys.publicKey);
  await assert.rejects(changed(address, 3), /mirror digest/);
});

test('signed malformed manifests cannot trigger mirror access or advance a floor', async t => {
  const file = directory(t)('feed');
  const author = pair(), key = secret(), digest = hash(key);
  const feed = new Feed(file, {id:'sample', publisher:'ml-dsa-65:'+digest,
    distributor:author.publicKey, secret:key}, true);
  const slot = feed.slot(1);
  let reads = 0;
  for (const [i, value] of [[0, digest], [1, '01.2.0'], [2, '../other'], [3, -1],
    [3, limit + 1], [3, 1.5], [4, 'file:///tmp'], [5, null], [6, 'extra']]) {
    const data = [null, '1.0.0', digest, 100, digest, digest];
    data[i] = value;
    const bytes = slot.seal(author.privateKey, key, encode(data));
    await assert.rejects(feed.receive({get:() => bytes}, [() => reads++]), /manifest|history|version/);
  }
  assert.equal(reads, 0);
  assert.equal(feed.journal.read().revision, 0);
  feed.journal.close();
});

test('causal gaps, crossed task references, invalid snapshots and rotation before sync', async t => {
  const file = directory(t), room = hash(secret()), key = secret(), next = secret();
  const a = pair(), b = pair(), A = a.publicKey, B = b.publicKey;
  const owner = new Room(file('owner'), {room, owner:A, self:A}, true);
  const peer = new Room(file('peer'), {room, owner:A, self:B}, true);
  const node = memory();
  assert.throws(() => owner.rotate(node, a.privateKey, key, [A, B], [B]), /denied/);
  owner.rotate(node, a.privateKey, key, [A, B], []);
  await peer.join(node, key);
  assert.throws(() => peer.rotate(node, b.privateKey, next, [B], []), /owner/);
  owner.edit(node, a, key, 'job', ['one', false], []);
  await peer.receive(node, A, key);
  const parents = peer.view('job').parents;
  const {slot} = owner.next(owner.journal.read(), B, key);
  for (const payload of [
    [null, 'else', null, parents], [null, 'job', null, [hash(secret())]],
    [null, 'job', ['x'.repeat(257), true], parents], [null, 'job', ['a', 1], []],
    [hash(secret()), 'job', null, parents],
  ]) {
    const bytes = slot.seal(b.privateKey, key, encode(payload));
    await assert.rejects(owner.receive({get:() => bytes}, B, key), /history|value/);
  }
  peer.edit(node, b, key, 'job', ['two', true], parents);
  await owner.receive(node, B, key);
  owner.edit(node, a, key, 'another', ['three', true], []);
  owner.rotate(node, a.privateKey, next, [A], [B]);
  await assert.rejects(peer.join(node, next), /synchronized/);
  await peer.receive(node, A, key);
  await peer.join(node, next);
  assert.deepEqual(peer.view('another'), owner.view('another'));
  assert.throws(() => peer.edit(node, b, next, 'job', null, peer.view('job').parents), /denied/);
  peer.journal.close();
  owner.journal.close();
});

test('a late join rejects an oversized signed checkpoint without replacing the local view', async t => {
  const file = directory(t), room = hash(secret()), key = secret();
  const owner = pair(), reader = pair(), A = owner.publicKey, B = reader.publicKey;
  const peer = new Room(file('late'), {room, owner:A, self:B}, true);
  const heads = Array.from({length:24}, (_, i) =>
    [hash(secret()), `task-${i}`, ['x'.repeat(256), false], identifier(A)]).sort();
  const roster = [hash(secret()), hash(secret()), [identifier(A)], [identifier(B)], hash(key), heads];
  const record = peer.membership(2).seal(owner.privateKey, key, encode(roster));
  await assert.rejects(peer.join({get:() => record}, key, {epoch:2, receipt:hash(record)}), /checkpoint size/);
  assert.deepEqual(peer.list(), {pending:false, epoch:0, tasks:[]});
  peer.journal.close();
});

test('simultaneous edits converge, including a late dependency and a stale local draft', async t => {
  const file = directory(t), room = hash(secret()), key = secret(), node = memory();
  const a = pair(), b = pair(), c = pair(), A = a.publicKey, B = b.publicKey, C = c.publicKey;
  const [alice, bob, late] = [A, B, C].map((self, n) =>
    new Room(file(String(n)), {room, owner:A, self}, true));
  alice.rotate(node, a.privateKey, key, [A, B], [C]);
  await bob.join(node, key);
  await late.join(node, key);
  alice.edit(node, a, key, 'work', ['left', false], []);
  bob.edit(node, b, key, 'work', ['right', true], []);
  const draft = bob.view('work').parents;
  await alice.receive(node, B, key);
  await bob.receive(node, A, key);
  assert.deepEqual(alice.list(), bob.list());
  assert.equal(alice.view('work').versions.length, 2);
  assert.throws(() => bob.edit(node, b, key, 'work', ['draft', true], draft), /stale/);
  alice.edit(node, a, key, 'work', ['combined', true], alice.view('work').parents);
  await late.receive(node, A, key);
  await assert.rejects(late.receive(node, A, key), /missing task history/);
  await late.receive(node, B, key);
  await late.receive(node, A, key);
  await bob.receive(node, A, key);
  assert.deepEqual(alice.list(), late.list());
  assert.deepEqual(bob.list(), late.list());
  assert.equal(late.view('work').conflict, false);
  for (const peer of [alice, bob, late]) peer.journal.close();
});
