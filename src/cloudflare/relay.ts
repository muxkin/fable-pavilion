import { scheduleAlarm } from './alarm.js';
import { DurableObject } from 'cloudflare:workers';
import { RelayCore, relayLimits, type RelaySession } from '../server/relay-core.js';
import type { Env } from './env.js';
import { originsFor } from './security.js';
import type { DesktopAuthorization } from '../shared/desktop-authorization.js';
import { DesktopEnrollmentStore } from '../server/desktop-authorization.js';
import { DurableDatabase } from './database.js';
import type { MessagingHub } from './messaging.js';

/** One hub per deployment preserves the v2 /connect handshake and global admission limits. */
export class RelayHub extends DurableObject<Env> {
  private core: RelayCore<WebSocket>;
  private desktops: DesktopEnrollmentStore;
  private origins: ReadonlySet<string>;
  private billing() {
    return this.env.MESSAGING.get(
      this.env.MESSAGING.idFromName('accounts-v1'),
    ) as DurableObjectStub<MessagingHub>;
  }
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS hosts(id TEXT PRIMARY KEY, created INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS routes(host TEXT NOT NULL, ticket TEXT NOT NULL, expires INTEGER NOT NULL, peer TEXT, PRIMARY KEY(host,ticket));
      CREATE TABLE IF NOT EXISTS sources(ip TEXT PRIMARY KEY, attempts INTEGER NOT NULL, failures INTEGER NOT NULL, reset INTEGER NOT NULL);
    `);
    if (!ctx.getWebSockets().length) ctx.storage.sql.exec('DELETE FROM routes');
    this.origins = originsFor(env);
    this.desktops = new DesktopEnrollmentStore(new DurableDatabase(ctx.storage), this.origins);
    this.core = new RelayCore<WebSocket>(
      {
        sockets: () => this.ctx.getWebSockets(),
        data: (ws) => this.data(ws),
        save: (ws, value) => ws.serializeAttachment(value),
        isOpen: (ws) => ws.readyState === 1,
        send: (ws, value) => {
          try {
            ws.send(typeof value === 'string' ? value : value.slice().buffer);
            return true;
          } catch {
            return false;
          }
        },
        close: (ws, code, reason) => {
          try {
            ws.close(code, reason);
          } catch {}
        },
        rejected: (ws) => {
          const a = this.data(ws);
          if (a.kind !== 'pending') return;
          const now = Date.now();
          this.ctx.storage.sql.exec(
            `UPDATE sources SET failures=CASE WHEN reset<=? THEN 1 ELSE failures+1 END,
          attempts=CASE WHEN reset<=? THEN 0 ELSE attempts END, reset=CASE WHEN reset<=? THEN ? ELSE reset END WHERE ip=?`,
            now,
            now,
            now,
            now + 60_000,
            a.ip,
          );
        },
      },
      {
        desktopStatus: (id) => this.desktops.status(id),
        hasHost: (id) => !!ctx.storage.sql.exec('SELECT id FROM hosts WHERE id=?', id).toArray().length,
        enrollHost: (id) => {
          ctx.storage.sql.exec('INSERT OR IGNORE INTO hosts VALUES (?,?)', id, Date.now());
        },
        route: (host, ticket) => {
          const r = ctx.storage.sql
            .exec('SELECT * FROM routes WHERE host=? AND ticket=?', host, ticket)
            .toArray()[0];
          return r
            ? {
                ticket: String(r.ticket),
                expires: Number(r.expires),
                peerId: r.peer ? String(r.peer) : undefined,
              }
            : undefined;
        },
        replaceRoutes: (host, routes) =>
          ctx.storage.transactionSync(() => {
            const next = new Map(routes.map((route) => [route.ticket, route]));
            const sql = ctx.storage.sql;
            for (const row of sql
              .exec('SELECT ticket,expires,peer FROM routes WHERE host=?', host)
              .toArray()) {
              const ticket = String(row.ticket);
              const route = next.get(ticket);
              if (!route) sql.exec('DELETE FROM routes WHERE host=? AND ticket=?', host, ticket);
              else if (row.expires === route.expires && row.peer === (route.peerId ?? null))
                next.delete(ticket);
            }
            for (const r of next.values())
              sql.exec(
                'INSERT INTO routes VALUES (?,?,?,?) ON CONFLICT(host,ticket) DO UPDATE SET expires=excluded.expires,peer=excluded.peer',
                host,
                r.ticket,
                r.expires,
                r.peerId ?? null,
              );
          }),
        clearRoutes: (host) => {
          ctx.storage.sql.exec('DELETE FROM routes WHERE host=?', host);
        },
      },
      env.POCKET_RELAY_ENROLLMENT,
      env.POCKET_LAGO_URL
        ? {
            redeemRelay: (...args) => this.billing().redeemRelay(...args),
            consumeRelay: (account, sizes) =>
              this.billing().consumeRelay(account, sizes.length === 1 ? sizes[0] : sizes),
          }
        : undefined,
    );
  }
  approveDesktop(account: string, request: DesktopAuthorization, origin: string) {
    return this.desktops.approve(account, request, origin);
  }
  listDesktops(account: string) {
    return this.desktops.list(account);
  }
  desktopReady(account: string, hostId: string, ticket: string) {
    return this.desktops.ownsRequest(account, hostId, ticket) && this.core.desktopReady(hostId, ticket);
  }
  revokeDesktop(account: string, hostId: string) {
    if (!this.desktops.revoke(account, hostId)) return false;
    this.core.revokeDesktop(hostId);
    return true;
  }
  renameDesktop(account: string, hostId: string, name: string) {
    return this.desktops.rename(account, hostId, name);
  }
  listAllDesktops() {
    return this.desktops.listAll();
  }
  revokeAnyDesktop(hostId: string) {
    if (!this.desktops.revokeAny(hostId)) return false;
    this.core.revokeDesktop(hostId);
    return true;
  }
  migrateDesktopAccount(fromId: string, toId: string) {
    return this.desktops.migrateAccount(fromId, toId);
  }
  private sockets() {
    return this.core.sockets();
  }
  private data(ws: WebSocket): RelaySession {
    return ws.deserializeAttachment() as RelaySession;
  }
  private schedule() {
    return scheduleAlarm(this.ctx.storage, () => {
      const deadlines = this.sockets()
        .map((ws) => this.data(ws))
        .filter((a) => a.kind === 'pending')
        .map((a) => a.deadline);
      return deadlines.length ? Math.min(...deadlines) : null;
    });
  }
  async fetch(request: Request) {
    const url = new URL(request.url);
    if (
      !this.origins.has(url.origin) ||
      url.pathname !== '/connect' ||
      url.search ||
      request.headers.get('Origin') !== url.origin
    )
      return new Response('Forbidden', { status: 403 });
    if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket')
      return new Response('Expected WebSocket', { status: 426 });
    if ((this.env.POCKET_RELAY_ENROLLMENT ?? '').length < 32)
      return new Response('Relay is not configured', { status: 503 });
    const ip = request.headers.get('CF-Connecting-IP');
    if (!ip) return new Response('Missing client address', { status: 400 });
    const now = Date.now(),
      sockets = this.sockets(),
      pending = sockets.filter((ws) => this.data(ws).kind === 'pending');
    // Keep quota windows through hibernation. Active pending IPs must retain their failure counts.
    for (const row of this.ctx.storage.sql.exec('SELECT ip FROM sources WHERE reset<=?', now)) {
      if (row.ip !== ip && !pending.some((ws) => this.data(ws).ip === row.ip))
        this.ctx.storage.sql.exec('DELETE FROM sources WHERE ip=?', row.ip);
    }
    const sql = this.ctx.storage.sql;
    let source = sql.exec('SELECT * FROM sources WHERE ip=?', ip).toArray()[0];
    if (!source) {
      if (Number(sql.exec('SELECT count(*) AS n FROM sources').one().n) >= relayLimits.trackedIps)
        return new Response('Too many sources', { status: 429 });
      sql.exec('INSERT INTO sources VALUES (?,1,0,?)', ip, now + 60_000);
      source = { attempts: 0, failures: 0, reset: now + 60_000 };
    } else if (Number(source.reset) <= now) {
      sql.exec('UPDATE sources SET attempts=1, failures=0, reset=? WHERE ip=?', now + 60_000, ip);
      source.attempts = source.failures = 0;
    } else {
      if (Number(source.attempts) >= relayLimits.attemptsPerMinute)
        return new Response('Rate limited', { status: 429 });
      sql.exec('UPDATE sources SET attempts=attempts+1 WHERE ip=?', ip);
    }
    if (
      Number(source.failures) >= relayLimits.failuresPerMinute ||
      sockets.length >= relayLimits.connections ||
      pending.length >= relayLimits.pending ||
      pending.filter((ws) => this.data(ws).ip === ip).length >= relayLimits.pendingPerIp
    )
      return new Response('Too many connections', { status: 429 });
    const pair = new WebSocketPair(),
      client = pair[0],
      server = pair[1];
    server.serializeAttachment(this.core.createSession(ip));
    this.ctx.acceptWebSocket(server);
    this.core.challenge(server);
    await this.schedule();
    return new Response(null, { status: 101, webSocket: client } as ResponseInit);
  }
  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer) {
    const pending = this.data(ws).kind === 'pending';
    try {
      await this.core.message(ws, typeof message === 'string' ? message : new Uint8Array(message));
    } finally {
      if (pending) await this.schedule();
    }
  }
  async webSocketClose(ws: WebSocket, code: number, reason: string) {
    // Hibernatable sockets need a reciprocal Close frame on peer-initiated shutdown.
    if (code !== 1006 && ws.readyState !== WebSocket.CLOSED) {
      if (code >= 1000 && code < 5000 && ![1004, 1005, 1015].includes(code)) ws.close(code, reason);
      else ws.close();
    }
    this.core.detach(ws);
    await this.schedule();
  }
  async webSocketError(ws: WebSocket) {
    this.core.close(ws, 1011, 'Transport error');
    await this.schedule();
  }
  async alarm() {
    this.core.expire();
    await this.schedule();
  }
}
