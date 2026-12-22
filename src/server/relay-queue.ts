import { readRelayFrame } from '../shared/relay-protocol.js';
import { relayBatchLimit } from '../shared/resources.js';

const bufferLimit = 2 * 1024 * 1024;
interface Batch {
  target: string | undefined;
  messages: Uint8Array[];
  size: number;
}
interface Queue {
  work: Promise<void>;
  bytes: number;
  tail?: Batch;
}

// Only combine consecutive, valid frames for the same destination that have not
// started processing yet. Never wait for a timer or reorder signalling messages.
export class RelayQueue {
  private queues = new Map<string, Queue>();

  enqueue(
    id: string,
    kind: 'pending' | 'host' | 'client' | undefined,
    message: string | Uint8Array,
    handle: (messages: string | Uint8Array[]) => Promise<void>,
  ): Promise<void> | undefined {
    const queue: Queue = this.queues.get(id) ?? { work: Promise.resolve(), bytes: 0 };
    const size = Math.max(
      1,
      typeof message === 'string' ? new TextEncoder().encode(message).length : message.byteLength,
    );
    if (queue.bytes + size > bufferLimit) return;
    queue.bytes += size;
    this.queues.set(id, queue);

    let target: string | undefined;
    if (typeof message !== 'string') {
      if (kind === 'client' && size <= 65536) target = id;
      if (kind === 'host') {
        try {
          target = readRelayFrame(message).id;
        } catch {
          // The protocol handler rejects malformed frames in their original order.
        }
      }
      if (target && queue.tail?.target === target && queue.tail.messages.length < relayBatchLimit) {
        queue.tail.messages.push(message);
        queue.tail.size += size;
        return queue.work;
      }
    }
    const batch = { target, messages: typeof message === 'string' ? [] : [message], size };
    queue.tail = batch;
    queue.work = queue.work.then(async () => {
      if (queue.tail === batch) queue.tail = undefined;
      try {
        await handle(typeof message === 'string' ? message : batch.messages);
      } finally {
        queue.bytes -= batch.size;
        if (!queue.bytes) this.queues.delete(id);
      }
    });
    return queue.work;
  }
}
