import {generateKeyPairSync, randomBytes} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync, unlinkSync, statSync, rmdirSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import assert from 'node:assert/strict';
import {Feed, readMirror, seedMirror} from './distribution.mjs';
import {Room} from './room.mjs';
import {hash, identifier, reconcile} from './register.mjs';
import {memory, network} from './network.mjs';

assert(process.cwd() === '/tmp' && process.pid <= 3 && process.getuid() === 0);
process.umask(0o077);
const pair = () => generateKeyPairSync('ml-dsa-65');
const secret = () => randomBytes(32);
const cli = (who, ...args) => execFileSync('/core', ['module', ...args], {
  env:{...process.env, ORQELLA_HOME:`/tmp/${who}`}, timeout:15000, stdio:['ignore','pipe','pipe'],
}).toString().trim();

function archive(version, size = 19000) {
  writeFileSync('demo/module.toml', `schema = 1
id = "lab.tasks"
name = "Task fixture"
version = "${version}"
api_version = "1"
entry = "ui/index.html"
permissions = ["storage"]
[backend]
kind = "none"
`);
  writeFileSync('demo/ui/index.html', '<!doctype html><title>Inert fixture</title>');
  writeFileSync('demo/ui/sample.bin', randomBytes(size));
  cli('publisher', 'check', 'demo');
  const publisher = cli('publisher', 'sign', 'demo').match(/\((ml-dsa-65:[a-f0-9]{64})\)$/)?.[1];
  assert(publisher);
  return {publisher, zip:pack()};
}

function pack() {
  execFileSync('zip', ['-0qr', '../package.zip', 'module.toml', 'ORQELLA_SIGNATURE.json', 'ui'], {cwd:'demo'});
  const zip = readFileSync('package.zip');
  unlinkSync('package.zip');
  return zip;
}

async function distribution(a, b, c) {
  mkdirSync('demo/ui', {recursive:true});
  const first = archive('1.0.0');
  const author = pair();
  const pin = {id:'lab.tasks', distributor:author.publicKey, publisher:first.publisher, secret:secret()};
  const sender = new Feed('send.db', pin, true);
  let reader = new Feed('read.db', pin, true);
  const wrong = new Feed('wrong.db', {...pin, publisher:'ml-dsa-65:'+'0'.repeat(64)}, true);
  assert.throws(() => wrong.prepare(first.zip), /Core refused/);
  wrong.journal.close();
  mkdirSync('demo/ui/.cache');
  writeFileSync('demo/ui/.cache/extra', 'excluded from signature');
  assert.throws(() => sender.prepare(pack()), /Core refused/);
  unlinkSync('demo/ui/.cache/extra');
  rmdirSync('demo/ui/.cache');
  writeFileSync('demo/ui/index.html', 'changed after signing');
  assert.throws(() => sender.prepare(pack()), /Core refused/);
  let old, oldRecord;
  for (const [i, input] of [first, archive('1.1.0')].entries()) {
    const candidate = sender.prepare(input.zip);
    const left = pair(), right = pair();
    seedMirror(a, left, candidate.blob);
    seedMirror(b, right, candidate.blob);
    sender.announce(candidate, author.privateKey, a);
    const fromA = readMirror(c, left.publicKey);
    const fromB = readMirror(c, right.publicKey);
    await assert.rejects(reader.receive(c, [() => Buffer.alloc(0)]), /no verified mirror/);
    assert.equal(reader.journal.read().revision, i);
    let fallbacks = 0;
    const result = await reader.receive(c, [
      async (...args) => {
        const blob = await fromA(...args);
        assert(blob.equals(candidate.blob));
        blob[0] ^= 1;
        return blob;
      },
      (...args) => { fallbacks++; return fromB(...args); },
    ]);
    assert.equal(fallbacks, 1);
    assert.deepEqual(result.zip, input.zip);
    assert.equal(result.review.revision, i + 1);
    assert.deepEqual(result.review.permissions, ['storage']);
    assert.equal(result.review.backend, 'none');
    assert.throws(() => reader.exportReviewed(result.zip, '0'.repeat(64), 'never.zip'), /stale/);
    reader.journal.close();
    reader = new Feed('read.db', pin);
    assert.deepEqual(await reader.resume(c, [fromB]), result);
    if (!i) {
      old = result;
      oldRecord = await c.get(sender.slot(1).params);
    } else {
      assert.throws(() => reader.exportReviewed(old.zip, old.review.receipt, 'never.zip'), /stale/);
      assert.throws(() => sender.prepare(first.zip), /rollback/);
      await assert.rejects(reader.resume({get:() => oldRecord}, [fromB]), /different release/);
    }
    await assert.rejects(reader.receive({get:() => oldRecord}, []), /record address/);
    const file = `review-${i}.zip`;
    reader.exportReviewed(result.zip, result.review.receipt, file);
    assert.throws(() => reader.exportReviewed(result.zip, result.review.receipt, file), /EEXIST/);
    assert.throws(() => cli('reader', 'verify', file), e => e.status === 1 &&
      e.stderr.toString().startsWith('Error: package is signed by untrusted publisher '+first.publisher+';'));
  }
  console.log('PASS two signed releases, encrypted mirror fallback, resumed exact review, unsigned files, stale approval and unknown publisher refused');
  sender.journal.close();
  reader.journal.close();
}

async function rooms(a, b, c) {
  const alice = pair(), bob = pair(), carol = pair(), dan = pair();
  const A = alice.publicKey, B = bob.publicKey, C = carol.publicKey, D = dan.publicKey;
  const room = hash(secret()), key = secret(), next = secret();
  const open = (name, self, create = true) => new Room(name+'.db', {room, owner:A, self}, create);
  const owner = open('alice', A), writer = open('bob', B);
  let reader = open('carol', C);
  owner.rotate(a, alice.privateKey, key, [A, B], [C]);
  await writer.join(b, key);
  await reader.join(c, key);
  assert.throws(() => reader.edit(c, carol, key, 'job', ['no', true], []), /denied/);
  writer.edit(b, bob, key, 'separate', ['independent', false], []);
  owner.edit(a, alice, key, 'job', ['original', false], []);
  await writer.receive(b, A, key);
  await owner.receive(a, B, key);
  await reader.receive(c, A, key);
  await reader.receive(c, B, key);
  assert.equal(reader.list().tasks.length, 2);
  assert.deepEqual(owner.list(), reader.list());
  const base = writer.view('job').parents;
  writer.edit(b, bob, key, 'job', null, base);
  owner.edit(a, alice, key, 'job', ['edited', true], base);
  await writer.receive(b, A, key);
  await owner.receive(a, B, key);
  await reader.receive(c, B, key);
  await reader.receive(c, A, key);
  assert.deepEqual(owner.view('job'), writer.view('job'));
  assert.deepEqual(owner.view('job'), reader.view('job'));
  assert(reader.view('job').conflict && reader.view('job').versions.some(v => v.value === null));
  assert.throws(() => owner.edit(a, alice, key, 'job', null, base), /stale/);
  owner.edit(a, alice, key, 'job', ['resolved', true], owner.view('job').parents);
  await reader.receive(c, A, key);
  assert(!reader.view('job').conflict);
  reader.journal.close();
  reader = open('carol', C, false);
  assert.deepEqual(owner.view('job'), reader.view('job'));
  assert.throws(() => owner.rotate(a, alice.privateKey, key, [A], [C, D]), /reuse/);
  const receipt = owner.rotate(a, alice.privateKey, next, [A], [C, D]);
  await assert.rejects(reader.join(c, key));
  await reader.join(c, next);
  await assert.rejects(writer.join(b, next), /denied/);
  await assert.rejects(reader.receive(c, B, next), /denied/);
  await assert.rejects(reader.receive(c, A, key), /denied/);
  const late = open('dan', D);
  await assert.rejects(late.join(b, next, {epoch:2, receipt:hash(secret())}), /invitation/);
  await late.join(b, next, {epoch:2, receipt});
  assert.deepEqual(late.view('job'), reader.view('job'));
  owner.edit(a, alice, next, 'job', null, owner.view('job').parents);
  await late.receive(b, A, next);
  await reader.receive(c, A, next);
  assert.deepEqual(late.view('job'), reader.view('job'));
  assert.deepEqual(reader.view('job').versions, [{value:null, writer:identifier(A)}]);
  assert.deepEqual(reader.list().tasks.map(t => t.task), ['separate']);
  for (const r of [owner, writer, reader, late]) r.journal.close();
  console.log('PASS concurrent edit/delete, reverse-order convergence, explicit resolution, reopen, owner rotation, revoked writer, pinned late join and tombstone');
}

async function interruption() {
  const keys = pair(), key = secret(), self = keys.publicKey;
  const pin = {room:hash(secret()), owner:self, self};
  let member = new Room('lost.db', pin, true);
  const node = memory();
  member.rotate(node, keys.privateKey, key, [self], []);
  let writes = 0;
  const silent = {put(...args) { writes++; node.put(...args); throw Error('lost ack'); }};
  assert.throws(() => member.edit(silent, keys, key, 'a', ['once', true], []), /lost ack/);
  member.journal.close();
  member = new Room('lost.db', pin);
  assert(member.list().pending);
  await assert.rejects(reconcile(member.journal, {get:() => secret()}), /different/);
  assert.throws(() => member.edit(silent, keys, key, 'b', ['twice', true], []), /unconfirmed/);
  await reconcile(member.journal, node);
  assert(!member.list().pending);
  assert.equal(writes, 1);
  assert.equal(member.view('a').versions.length, 1);
  member.journal.close();
  console.log('PASS lost acknowledgement, durable pending reservation, exact read-back only, one PUT');
}

// Measure a near-limit Core-signed ZIP without publishing thousands of
// contracts. These two directories simulate independent opaque object stores.
async function large() {
  const input = archive('2.0.0', 63 * 1024 * 1024);
  const signer = pair(), node = memory();
  const pin = {id:'lab.tasks', distributor:signer.publicKey, publisher:input.publisher, secret:secret()};
  const author = new Feed('big-send.db', pin, true);
  const reader = new Feed('big-read.db', pin, true);
  const start = performance.now();
  const candidate = author.prepare(input.zip);
  for (const path of ['left', 'right']) {
    mkdirSync(path);
    writeFileSync(`${path}/${hash(candidate.blob)}`, candidate.blob, {flag:'wx'});
  }
  author.announce(candidate, signer.privateKey, node);
  const ready = performance.now();
  unlinkSync(`left/${hash(candidate.blob)}`);
  const result = await reader.receive(node, ['left', 'right'].map(path => (address, size) => {
    const file = `${path}/${address}`;
    assert.equal(statSync(file).size, size);
    return readFileSync(file);
  }));
  assert(result.zip.equals(input.zip));
  const elapsed = Math.round(performance.now() - ready);
  const bytes = node.get(reader.slot(1).params).length;
  console.log('PASS simulated stores, ZIP bytes', input.zip.length, 'register bytes', bytes,
    'prepare ms', Math.round(ready - start), 'read and verify ms', elapsed);
  author.journal.close();
  reader.journal.close();
}

async function run(a, b, c) {
  await distribution(a, b, c);
  await rooms(a, b, c);
  await interruption();
}
if (process.argv[2] === 'network') await network(run);
else {
  const store = memory();
  await run(store, store, store);
  await large();
}
console.log('PASS', process.argv[2], 'isolated; no installation, grants, trust changes or module execution');
