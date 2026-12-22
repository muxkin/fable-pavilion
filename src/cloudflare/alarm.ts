interface AlarmStorage {
  getAlarm(): Promise<number | null>;
  setAlarm(time: number): Promise<void>;
  deleteAlarm(): Promise<void>;
}

// Read the persisted alarm even on cold starts. Compute the target after the await
// so an older request cannot overwrite a newer deadline with stale state.
export async function scheduleAlarm(storage: AlarmStorage, deadline: () => number | null) {
  const current = await storage.getAlarm();
  const next = deadline();
  if (current === next) return;
  if (next === null) await storage.deleteAlarm();
  // A slightly early wake is safe: both handlers recheck deadlines and reschedule.
  else if (current === null || next < current) {
    await storage.setAlarm(next);
    return true;
  }
}
