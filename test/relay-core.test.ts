import { expect, it } from 'vitest';
import { createIdentity } from '../src/shared/secure-channel.js';
import { RelayCore, type RelaySession } from '../src/server/relay-core.js';

it('joins valid client sockets after concurrent grants and never resurrects closed joins', async () => {
  const hostId = (await createIdentity()).peerId,
    peerId = (await createIdentity()).peerId,
    ticket = 'pending_resource_grants'.padEnd(32, 'x');
  type Socket = { state: RelaySession; messages: string[]; code?: number; reason?: string };
  const sockets: Socket[] = [],
    grants: (() => void)[] = [];
  const core = new RelayCore<Socket>(
    {
      sockets: () => sockets,
      data: (s) => s.state,
      save: (s, v) => {
        s.state = v;
      },
      isOpen: (s) => !s.code,
      send: (s, value) => {
        s.messages.push(String(value));
        return true;
      },
      close: (s, code, reason) => {
        s.code = code;
        s.reason = reason;
      },
    },
    {
      hasHost: () => true,
      enrollHost: () => {},
      route: () => ({ ticket, expires: Date.now() + 60000, peerId }),
      replaceRoutes: () => {},
      clearRoutes: () => {},
    },
    'unused-fixture-enrollment-secret',
    {
      redeemRelay: () =>
        new Promise((resolve) => grants.push(() => resolve({ ownerId: 'owner', sessionHash: 'session' }))),
      consumeRelay: async () => ({ ok: true }),
    },
  );
  const socket = () => {
    const s = { state: core.createSession('test-ip'), messages: [] };
    sockets.push(s);
    return s as Socket;
  };
  const control = socket(),
    bulk = socket();
  Object.assign(control.state, { kind: 'host', hostId, lane: 'control' });
  Object.assign(bulk.state, { kind: 'host', hostId, lane: 'bulk' });
  const clients = Array.from({ length: 10 }, socket);
  const work = clients.map((s, i) =>
    core.message(
      s,
      JSON.stringify({
        type: 'join',
        hostId,
        lane: i % 2 ? 'bulk' : 'control',
        ticket,
        resourceToken: 'grant',
      }),
    ),
  );
  await expect.poll(() => grants.length).toBe(10);
  core.close(clients[9], 1000, 'Disconnected during policy lookup');
  for (const resolve of grants) resolve();
  await Promise.all(work);
  expect(clients.filter((s) => s.state.kind === 'client' && !s.state.closed)).toHaveLength(9);
  expect(clients[9].state.kind).toBe('pending');
  expect(control.messages.length + bulk.messages.length).toBe(9);
  const active = clients.find((s) => s.state.kind === 'client' && !s.state.closed)!;
  core.detach(active);
  const replacement = socket();
  const rejoin = core.message(replacement, JSON.stringify({ type: 'join', hostId, lane: 'control', ticket }));
  await expect.poll(() => grants.length).toBe(11);
  grants[10]();
  await rejoin;
  expect(replacement.state.kind).toBe('client');
  expect(replacement.code).toBeUndefined();
});

it('charges only queued frames for the same client and forwards the permitted prefix before closing', async () => {
  const { relayFrame } = await import('../src/shared/relay-protocol.js');
  type Socket = { state: RelaySession; received: number[]; code?: number };
  const sockets: Socket[] = [];
  const batches: number[][] = [];
  const core = new RelayCore<Socket>(
    {
      sockets: () => sockets,
      data: (s) => s.state,
      save: (s, state) => {
        s.state = state;
      },
      isOpen: (s) => !s.code,
      close: (s, code) => {
        s.code = code;
      },
      send: (s, v) => {
        if (typeof v !== 'string') s.received.push(v[0]);
        return true;
      },
    },
    {
      hasHost: () => true,
      enrollHost: () => {},
      route: () => undefined,
      replaceRoutes: () => {},
      clearRoutes: () => {},
    },
    'fixture',
    {
      redeemRelay: async () => {
        throw Error();
      },
      consumeRelay: async (account, sizes) => {
        batches.push(sizes);
        return account.ownerId === 'a' ? { ok: false, accepted: 2, reason: 'quota' } : { ok: true };
      },
    },
  );
  const socket = (kind: 'host' | 'client', ownerId: string) => {
    const s: Socket = {
      state: {
        ...core.createSession('test'),
        kind,
        lane: 'control',
        hostId: 'h',
        account: { ownerId, sessionHash: 's' },
      },
      received: [],
    };
    sockets.push(s);
    return s;
  };
  const host = socket('host', 'host'),
    a = socket('client', 'a'),
    b = socket('client', 'b');
  const send = (target: Socket, n: number) =>
    core.message(host, relayFrame(target.state.id, new Uint8Array(n).fill(n)));
  await Promise.all([send(a, 1), send(a, 2), send(a, 3), send(b, 4)]);
  expect(batches).toEqual([[1, 2, 3], [4]]);
  expect(a.received).toEqual([1, 2]);
  expect(a.code).toBe(1008);
  expect(b.received).toEqual([4]);
  expect(host.code).toBeUndefined();
});
