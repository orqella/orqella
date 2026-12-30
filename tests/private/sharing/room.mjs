import {
  encode, hash, identifier, Journal, publish, register, requireThat as check, validHash,
} from './register.mjs';

const same = (a, b) => encode(a).equals(encode(b));
const sorted = values => values.every((v, i) => !i || values[i - 1] < v);
const active = (state, task) => state.heads.filter(h => h[1] === task);
function describe(state, task) {
  const heads = active(state, task);
  return {parents:heads.map(h => h[0]), conflict:heads.length > 1,
    versions:heads.map(([, , value, writer]) => ({value, writer}))};
}
const byID = ([a], [b]) => a < b ? -1 : a > b ? 1 : 0;
const checkpoint = state => hash(encode([state.heads, Object.entries(state.tips).sort(byID)]));
const empty = () => ({epoch:0, roster:null, keys:[], writers:[], readers:[], tips:{}, heads:[], seen:{}});

function validateTask(id, value) {
  check(typeof id === 'string' && /^[a-z0-9][a-z0-9.-]{0,47}$/.test(id), 'task id');
  if (value === null) return; // tombstone
  check(Array.isArray(value) && value.length === 2 && typeof value[0] === 'string' &&
    value[0].trim() && Buffer.byteLength(value[0]) <= 256 && typeof value[1] === 'boolean', 'task value');
}

// Membership changes are owner-signed barriers. The new secret is provisioned
// out of band only to the new roster. Old readers retain old plaintext.
export class Room {
  constructor(file, {room, owner, self}, create = false) {
    check(validHash(room), 'room id');
    this.owner = owner;
    this.self = identifier(self);
    this.topic = ['room', room, identifier(owner)];
    this.journal = new Journal(file, hash(encode([...this.topic, this.self])), create ? empty() : undefined);
  }

  membership(epoch) { return register(this.owner, [...this.topic, 'membership'], epoch); }

  rotate(node, ownerKey, secret, writers, readers) {
    check(this.self === identifier(this.owner), 'only owner');
    const state = this.journal.read();
    const epoch = state.epoch + 1;
    const slot = this.membership(epoch);
    const roster = [state.roster, checkpoint(state), writers.map(identifier).sort(),
      readers.map(identifier).sort(), hash(secret), state.heads];
    const record = slot.seal(ownerKey, secret, encode(roster));
    publish(this.journal, node, slot, record, current =>
      this.install(current, epoch, secret, record, null));
    return hash(record);
  }

  async join(node, secret, invitation = null) {
    const epoch = invitation ? invitation.epoch : this.journal.read().epoch + 1;
    const record = await node.get(this.membership(epoch).params);
    this.journal.change(state => {
      check(!state.pending, 'unconfirmed publication');
      this.install(state, epoch, secret, record, invitation);
    });
  }

  install(state, epoch, secret, record, invitation) {
    const roster = this.membership(epoch).json(secret, record);
    const [previous, base, writers, readers, key, heads] = roster;
    check(roster.length === 6 && key === hash(secret) && !state.keys.includes(key), 'epoch key reuse');
    check(Array.isArray(writers) && Array.isArray(readers) && sorted(writers) && sorted(readers), 'roster');
    const members = [...writers, ...readers];
    check(members.length <= 16 && members.every(validHash) && new Set(members).size === members.length &&
      members.includes(this.self) && writers.includes(identifier(this.owner)), 'membership denied');
    check(Array.isArray(heads) && heads.length <= 32 && encode(heads).length <= 9000, 'checkpoint size');
    for (const head of heads) {
      check(Array.isArray(head) && head.length === 4 && validHash(head[0]) && validHash(head[3]), 'head');
      validateTask(head[1], head[2]);
    }
    check(sorted(heads.map(h => h[0])), 'head order');
    if (invitation) {
      // Joining an existing epoch requires a separately verified exact pin.
      check(state.epoch === 0 && invitation.receipt === hash(record), 'invitation');
    } else {
      check(epoch === state.epoch + 1 && previous === state.roster &&
        base === checkpoint(state) && same(heads, state.heads), 'room not synchronized');
    }
    Object.assign(state, {epoch, roster:hash(record), writers, readers, heads, tips:{},
      seen:Object.fromEntries(heads.map(([id, task]) => [id, task]))});
    state.keys.push(key);
  }

  // No clock-based winner. Keep all concurrent heads, including deletions.
  // A new edit must name exactly the heads shown to the person editing.
  view(task) {
    return describe(this.journal.read(), task);
  }

  list() {
    const state = this.journal.read();
    const ids = [...new Set(state.heads.map(h => h[1]))].sort();
    return {pending:!!state.pending, epoch:state.epoch,
      tasks:ids.map(task => ({task, ...describe(state, task)}))
        .filter(item => item.conflict || item.versions[0].value !== null)};
  }

  next(state, author, secret) {
    const id = identifier(author);
    check(state.writers.includes(id) && state.keys.at(-1) === hash(secret), 'writer or epoch denied');
    const [floor, previous] = state.tips[id] ?? [0, null];
    const slot = register(author, [...this.topic, 'edit', state.epoch, state.roster], floor + 1);
    return {id, revision:floor + 1, previous, slot};
  }

  edit(node, keys, secret, task, value, parents) {
    const state = this.journal.read();
    const {id, previous, slot} = this.next(state, keys.publicKey, secret);
    check(id === this.self, 'different local writer');
    const record = slot.seal(keys.privateKey, secret, encode([previous, task, value, parents]));
    publish(this.journal, node, slot, record, current => {
      check(same(parents, active(current, task).map(h => h[0])), 'stale edit');
      this.apply(current, keys.publicKey, secret, record);
    });
  }

  async receive(node, author, secret) {
    const {slot} = this.next(this.journal.read(), author, secret);
    const record = await node.get(slot.params);
    this.journal.change(state => {
      check(!state.pending, 'unconfirmed publication');
      this.apply(state, author, secret, record);
    });
  }

  apply(state, author, secret, record) {
    const {id, revision, previous, slot} = this.next(state, author, secret);
    const edit = slot.json(secret, record);
    const [parent, task, value, parents] = edit;
    check(edit.length === 4 && parent === previous, 'writer history');
    validateTask(task, value);
    check(Array.isArray(parents) && parents.length <= 32 && sorted(parents) &&
      parents.every(p => validHash(p) && state.seen[p] === task), 'missing task history');
    check(active(state, task).every(h => h[3] !== id || parents.includes(h[0])), 'writer fork');
    const digest = hash(record);
    state.heads = state.heads.filter(h => !parents.includes(h[0]));
    state.heads.push([digest, task, value, id]);
    state.heads.sort(byID);
    state.seen[digest] = task;
    state.tips[id] = [revision, digest];
    check(state.heads.length <= 32 && Object.keys(state.seen).length <= 256 &&
      encode(state.heads).length <= 9000, 'room limit');
  }
}
