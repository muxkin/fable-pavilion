// Keep the first few reconnects quick. During a sustained outage, avoid
// synchronizing tabs against the same failing origin. User wake events skip this timer.
export function serviceRetryDelay(attempt: number, initial: number, ceiling: number, busy: boolean) {
  const cap = busy && attempt >= 5 ? 60_000 : ceiling;
  const delay = Math.min(cap, initial * 2 ** Math.min(10, attempt));
  return Math.round(delay * (0.9 + Math.random() * 0.2));
}
