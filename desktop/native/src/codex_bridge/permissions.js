// Evaluated only in the Desktop process started by this launcher. No page globals
// or long-lived listeners. The caller supplies a UUID and a validated profile.
async ({ threadId, update }) => {
  if (location.protocol !== 'app:' || location.host !== '-' || location.pathname !== '/index.html')
    throw Error('Unexpected desktop page');
  const services = new Set();
  for (const script of document.scripts) {
    if (script.type !== 'module' || !script.src.startsWith('app://-/assets/')) continue;
    const entry = await import(script.src);
    const cache = entry.__webpack_require__?.c;
    if (!cache) continue;
    for (const module of Object.values(cache)) {
      const value = module?.exports;
      if (value && Object.hasOwn(value, 'appServices') && Object.hasOwn(value, 'appHost')) {
        const server = value.appServices?.appServer;
        if (server) services.add(server);
      }
    }
  }
  if (services.size !== 1) throw Error('No unique desktop service');
  const [server] = services;
  const request = (method, params) => new Promise((resolve, reject) => {
    const id = crypto.randomUUID();
    const writing = method === 'thread/settings/update';
    let reply, settings;
    const done = (failure) => {
      clearTimeout(timer);
      window.removeEventListener('message', receive);
      if (failure) reject(Error('Unconfirmed desktop request'));
      else resolve(writing ? settings : reply);
    };
    function receive(event) {
      const v = event.data;
      if (v?.hostId !== 'local') return;
      if (v.type === 'mcp-response' && v.message?.id === id) {
        if (v.message.error) return done(true);
        reply = v.message.result;
      } else if (writing && v.type === 'mcp-notification' &&
          v.method === 'thread/settings/updated' && v.params?.threadId === threadId) {
        const state = v.params.threadSettings;
        if (state?.activePermissionProfile?.id === update.permissions &&
            state.approvalPolicy === update.approvalPolicy &&
            state.approvalsReviewer === update.approvalsReviewer) settings = state;
      }
      if (reply && (!writing || settings)) done(false);
    }
    const timer = setTimeout(() => done(true), 2200);
    window.addEventListener('message', receive);
    server.request({ hostId: 'local', request: { id, method, params } }).then(value => {
      if (value) {
        try { receive({ data: value }); } finally { value[Symbol.dispose]?.(); }
      }
    }).catch(() => done(true));
  });
  let cursor;
  for (let page = 0; page < 16; page++) {
    const list = await request('thread/loaded/list', { limit: 100, cursor });
    if (list.data.includes(threadId)) {
      const state = update
        ? await request('thread/settings/update', { threadId, ...update })
        : await request('thread/resume', { threadId, excludeTurns: true });
      if (!update && state.thread?.id !== threadId) throw Error('Wrong thread');
      return {
        activePermissionProfile: state.activePermissionProfile,
        sandboxPolicy: state.sandboxPolicy ?? state.sandbox,
        approvalPolicy: state.approvalPolicy,
        approvalsReviewer: state.approvalsReviewer,
      };
    }
    if (!list.nextCursor) break;
    cursor = list.nextCursor;
  }
  throw Error('Not loaded');
}
