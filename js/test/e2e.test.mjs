import { expect, test } from "bun:test";
import { Client } from "../index.js";
import manifest from "../package.json";
import {
  echoRoundTrip,
  findPbMapperBinary,
  reserveListenAddress,
  startEchoServer,
  startRelay,
} from "./helpers/relay.mjs";

const READY_MS = 10_000;
const inCi = Boolean(process.env.CI || process.env.GITHUB_ACTIONS);
const hasRelay = Boolean(findPbMapperBinary());

test("CI builds the pb-mapper binary before N-API e2e", () => {
  if (inCi) {
    expect(findPbMapperBinary()).toBeTruthy();
  }
});

async function withRelay(run) {
  const relay = await startRelay();
  expect(relay).toBeTruthy();
  try {
    return await run(relay);
  } finally {
    await relay.stop();
  }
}

function clientFor(relay) {
  return new Client({
    server: relay.address,
    credential: relay.adminKey,
  });
}

test.skipIf(!hasRelay)(
  "napi tcp tunnel round-trips and appears in status",
  async () => {
    await withRelay(async (relay) => {
      const client = clientFor(relay);
      const echo = await startEchoServer();
      const registration = await client.register({
        key: "echo",
        localAddr: echo.address,
        transport: "tcp",
      });
      try {
        await registration.waitReady(READY_MS);
        expect(registration.status()).toBe("connected");
        const diagnostics = registration.diagnostics();
        expect(diagnostics.relayTransport).toBe("tcp");
        const relayDiagnostics = await client.relayDiagnostics();
        expect(relayDiagnostics.transport).toBe("tcp");
        expect(await client.relayQuicPort()).toBeNull();
        expect(relayDiagnostics.connectionsCreated).toBe(0);
        expect(relayDiagnostics.connections).toEqual([]);
        expect(diagnostics.sdkVersion).toBe(manifest.version);
        expect(diagnostics.attempts).toBeGreaterThan(0);
        expect(diagnostics.lastSuccessAgeMs).toBeGreaterThanOrEqual(0);
        expect(diagnostics.activeControlSetups).toBeLessThanOrEqual(8);
        expect(JSON.stringify(diagnostics)).not.toContain(relay.adminKey);
        client.notifyNetworkChange();
        const keys = await client.listKeys();
        expect(keys).toContain("echo");
        const conns = await client.serviceStatus("echo");
        expect(conns.some((conn) => conn.healthy)).toBe(true);
        await client.remoteId();

        const listenAddr = await reserveListenAddress();
        const connection = await client.connect({
          key: "echo",
          localAddr: listenAddr,
          transport: "tcp",
        });
        try {
          await connection.waitReady(READY_MS);
          const payload = Buffer.from("pb-mapper-napi-e2e");
          const echoed = await echoRoundTrip(listenAddr, payload);
          expect(echoed.equals(payload)).toBe(true);

          const admin = client.admin();
          const services = await admin.listServices();
          expect(services.some((svc) => svc.serviceName === "echo")).toBe(true);
          const connections = await admin.listConnections();
          expect(connections.some((conn) => conn.serviceName === "echo")).toBe(
            true,
          );
        } finally {
          await connection.stop();
        }
      } finally {
        await registration.stop();
        await echo.close();
      }
    });
  },
  30_000,
);

test.skipIf(!hasRelay)(
  "napi connects direct by default and relay-only opts out per connect",
  async () => {
    const relay = await startRelay({ direct: true });
    const echo = await startEchoServer();
    const client = clientFor(relay);
    // No `allowDirect`: publishers accept direct sessions by default.
    const registration = await client.register({
      key: "direct", localAddr: echo.address, transport: "tcp",
    });
    const connections = [];
    try {
      await registration.waitReady(READY_MS);
      for (const [path, lanTransport] of [[undefined, undefined], ["relay-only"], [undefined, "tcp"]]) {
        const localAddr = await reserveListenAddress();
        const connection = await client.connect({
          key: "direct", localAddr, transport: "tcp", path, lanTransport,
        });
        connections.push(connection);
        await connection.waitReady(READY_MS);
        const payload = Buffer.alloc(32_000, 0x37);
        expect((await echoRoundTrip(localAddr, payload)).equals(payload)).toBe(true);
        if (lanTransport === "tcp") {
          // Loopback stands in for the LAN, as the relay is on it.
          const diagnostics = connection.diagnostics();
          expect(diagnostics.lanTransport).toBe("tcp");
          expect(diagnostics.direct.lanTcpSessions).toBe(1);
        } else if (path === undefined) {
          const diagnostics = connection.diagnostics();
          expect(diagnostics.direct.directSessions).toBe(1);
          expect(diagnostics.lanTransport).toBe("quic");
          expect(diagnostics.direct.lanTcpSessions).toBe(0);
          expect(
            diagnostics.events.some((event) => event.kind === "direct_established"),
          ).toBe(true);
          const deadline = Date.now() + READY_MS;
          let observations;
          do {
            observations = JSON.parse(await client.sessionsJson());
            if (observations.length) break;
            await Bun.sleep(20);
          } while (Date.now() < deadline);
          expect(observations.some((s) => s.service === "direct")).toBe(true);
        } else {
          // Relay-only sessions count too, on the relay.
          const direct = connection.diagnostics().direct;
          expect([direct.relaySessions, direct.directSessions]).toEqual([1, 0]);
          const metrics = connection.subscribeMetrics(1000);
          expect((await metrics.next(READY_MS)).sessions.relay).toBe(1);
          metrics.close();
          expect(await metrics.next()).toBe(null);
        }
      }
    } finally {
      for (const connection of connections) await connection.stop();
      await registration.stop();
      await echo.close();
      await relay.stop();
    }
  },
  30_000,
);
