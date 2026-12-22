import { expect, it, vi } from 'vitest';
import { scheduleAlarm } from '../src/cloudflare/alarm.js';
import { apiRequestsPerMinute, memoryRateLimit } from '../src/server/messaging/rate-limits.js';
import { RelayQueue } from '../src/server/relay-queue.js';
import { relayFrame, readRelayFrame } from '../src/shared/relay-protocol.js';
import { serviceRetryDelay } from '../src/web/service-retry.js';

it('allows large shared-IP bursts, bounds distinct sources and recovers at the fixed window boundary', () => {
  let now = 0;
  const take = memoryRateLimit(2, () => now);
  expect(apiRequestsPerMinute).toBe(6000);
  for (let i = 0; i < 6000; i++) take('a', apiRequestsPerMinute);
  expect(() => take('a', apiRequestsPerMinute)).toThrow('频繁');
  now = 1;
  take('b', 2);
  expect(() => take('c', 2)).toThrow('频繁');
  now = 60000;
  take('a', apiRequestsPerMinute);
  take('b', 2);
  expect(() => take('b', 2)).toThrow('频繁');
  now++;
  take('c', 2);
});

it('keeps earlier alarms and avoids rewriting the same deadline across repeated requests', async () => {
  let current: number | null = null;
  const store = {
    getAlarm: async () => current,
    setAlarm: vi.fn(async (t: number) => {
      current = t;
    }),
    deleteAlarm: vi.fn(async () => {
      current = null;
    }),
  };
  for (let n = 0; n < 1000; n++) await scheduleAlarm(store, () => 100);
  await scheduleAlarm(store, () => 200);
  expect(store.setAlarm).toHaveBeenCalledTimes(1);
  await scheduleAlarm(store, () => 50);
  expect(current).toBe(50);
  await scheduleAlarm(store, () => null);
  await scheduleAlarm(store, () => null);
  expect(store.deleteAlarm).toHaveBeenCalledTimes(1);
  await scheduleAlarm(store, () => 200);
  expect(current).toBe(200);
});

it('bounds prepaid batches and preserves order, stream boundaries, malformed frames and signalling', async () => {
  const queue = new RelayQueue();
  const a = crypto.randomUUID(),
    b = crypto.randomUUID();
  const calls: (string | number[])[] = [];
  const consume = async (data: string | Uint8Array[]) => {
    calls.push(
      typeof data === 'string' ? data : data.map((x) => (x.length > 36 ? readRelayFrame(x).bytes[0] : -1)),
    );
  };
  const send = (data: string | Uint8Array) => queue.enqueue('host', 'host', data, consume);
  const frame = (id: string, i: number) => relayFrame(id, Uint8Array.of(i));
  await Promise.all([
    ...Array.from({ length: 65 }, (_, i) => send(frame(a, i))),
    send(frame(b, 65)),
    send('routes'),
    send(frame(b, 66)),
    send(new Uint8Array(2)),
    send(frame(b, 67)),
  ]);
  expect(calls).toEqual([Array.from({ length: 64 }, (_, i) => i), [64], [65], 'routes', [66], [-1], [67]]);
});

it('never appends to a charge in flight and enforces the two MiB backlog across batches', async () => {
  const queue = new RelayQueue();
  let release!: () => void, signal!: () => void;
  const gate = new Promise<void>((r) => {
    release = r;
  });
  const started = new Promise<void>((r) => {
    signal = r;
  });
  const sizes: number[] = [];
  const send = () =>
    queue.enqueue('s', 'client', new Uint8Array(65536), async (batch) => {
      sizes.push(batch.length);
      signal();
      await gate;
      expect(batch.length).toEqual(sizes.at(-1));
    });
  const first = send();
  await started;
  const rest = Array.from({ length: 31 }, send);
  expect(send()).toBeUndefined();
  release();
  await Promise.all([first, ...rest]);
  await send();
  expect(sizes).toEqual([1, 31, 1]);
});

it('backs off on sustained service failures but keeps a fast initial retry', () => {
  expect(serviceRetryDelay(0, 500, 15000, true)).toBeLessThanOrEqual(550);
  expect(serviceRetryDelay(9, 500, 15000, true)).toBeGreaterThanOrEqual(54000);
  expect(serviceRetryDelay(9, 500, 15000, false)).toBeLessThanOrEqual(16500);
});
