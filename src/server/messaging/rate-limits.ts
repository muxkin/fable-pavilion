import { ChatError } from './store-core.js';

// High fan-in behind a NAT is normal. Auth, upload and action limits are separate.
export const apiRequestsPerMinute = 6_000;

export function memoryRateLimit(capacity = 20_000, clock = Date.now) {
  const windows = new Map<string, { count: number; expires: number }>();
  return (key: string, max: number) => {
    const now = clock();
    // Fixed windows expire in insertion order. Never evict a live counter to admit a new IP.
    for (const [id, entry] of windows) {
      if (entry.expires > now) break;
      windows.delete(id);
    }
    let item = windows.get(key);
    if (!item) {
      if (windows.size >= capacity) throw new ChatError(429, '操作过于频繁，请稍后再试');
      item = { count: 0, expires: now + 60_000 };
      windows.set(key, item);
    }
    if (item.count >= max) throw new ChatError(429, '操作过于频繁，请稍后再试');
    item.count++;
  };
}
